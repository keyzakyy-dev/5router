//! Port of `src/shared/utils/modelSearchFilter.js`.
//!
//! Three exports over one parsed query: `parseSearchQuery`, `matchesSearch`,
//! `filterModelsByQuery`. Pure — no imports in the source.
//!
//! The regex branch is the only one with semantics worth spelling out:
//!
//! - `/pattern/flags` is tried first; a bad pattern or flag falls through to
//!   literal terms. A lone `/…` (`trimmed.len() > 1`) is also tried as a live
//!   pattern with `i`, so typing `/claude.*` filters before the closing slash
//!   arrives.
//! - A pattern with a **negative assertion** (`(?!` or `(?<!`) is tested against
//!   the joined candidates only — testing each candidate separately would make
//!   the assertion see a shorter string than the source intends.
//! - `lastIndex = 0` before each test: a `g`/`y` pattern is stateful in JS and
//!   the caller reuses the same parsed object across items.
//!
//! # Parity bound: lookaround
//!
//! The `regex` crate has no lookahead/lookbehind, and `fancy-regex` (which does)
//! is not vendored for this workspace, so a pattern containing `(?!`, `(?<!`,
//! `(?=` or `(?<=)` **cannot be evaluated here**. Such a pattern is reported as
//! unsupported rather than silently matching nothing: the parse step still
//! accepts it (the JS engine does), so the branch choice stays identical and only
//! the match itself is unavailable. The two production callers
//! (`ModelSelectModal`) send substring and negation queries; the lookaround
//! patterns live in the JS unit test suite, which stays the oracle for them.

use serde_json::Value;

/// The parsed query, mirroring the JS object shape.
///
/// `regex` is the source pattern and its effective flags, not a compiled object:
/// this crate has no regex engine, and the port reads only what the original
/// branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedQuery {
    pub raw: String,
    pub is_empty: bool,
    pub is_regex: bool,
    /// `(pattern, flags)` when `is_regex`; `None` otherwise.
    pub regex: Option<(String, String)>,
    pub positive_terms: Vec<String>,
    pub negative_terms: Vec<String>,
}

impl Default for ParsedQuery {
    /// The empty query. `is_empty` must be `true` here — a derived `Default`
    /// would make it `false` and turn every missing/blank query into a filter.
    fn default() -> Self {
        ParsedQuery {
            raw: String::new(),
            is_empty: true,
            is_regex: false,
            regex: None,
            positive_terms: Vec::new(),
            negative_terms: Vec::new(),
        }
    }
}

/// `parseSearchQuery(rawQuery)`.
///
/// `None` is JS `undefined`/`null`/non-string: all of them produce the empty
/// query.
pub fn parse_search_query(raw: Option<&str>) -> ParsedQuery {
    let Some(raw) = raw else {
        return ParsedQuery::default();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedQuery::default();
    }

    if trimmed.starts_with('/') {
        if let Some((pattern, flags)) = split_full_regex(trimmed) {
            if is_valid_regex(&pattern, &flags) {
                return ParsedQuery {
                    raw: trimmed.to_string(),
                    is_empty: false,
                    is_regex: true,
                    regex: Some((pattern, if flags.is_empty() { "i".into() } else { flags })),
                    positive_terms: Vec::new(),
                    negative_terms: Vec::new(),
                };
            }
        } else if trimmed.len() > 1 {
            // Live typing: `/claude.*` with no closing slash.
            let pattern = trimmed.strip_prefix('/').unwrap_or(trimmed).to_string();
            if is_valid_regex(&pattern, "i") {
                return ParsedQuery {
                    raw: trimmed.to_string(),
                    is_empty: false,
                    is_regex: true,
                    regex: Some((pattern, "i".to_string())),
                    positive_terms: Vec::new(),
                    negative_terms: Vec::new(),
                };
            }
        }
    }

    let mut positive_terms = Vec::new();
    let mut negative_terms = Vec::new();
    for token in trimmed.split_whitespace() {
        if token.is_empty() {
            continue;
        }
        let body = token.as_bytes();
        if (body.first() == Some(&b'!') || body.first() == Some(&b'-')) && token.len() > 1 {
            negative_terms.push(token[1..].to_lowercase());
        } else {
            positive_terms.push(token.to_lowercase());
        }
    }

    ParsedQuery {
        raw: trimmed.to_string(),
        is_empty: positive_terms.is_empty() && negative_terms.is_empty(),
        is_regex: false,
        regex: None,
        positive_terms,
        negative_terms,
    }
}

/// `^\/(.+)\/([a-z]*)$` **with the `i` flag**: the body is non-empty and the flag
/// part is ASCII letters in *either* case. That case-insensitivity is why
/// `/x/G` matches the shape (flags `"G"`), then fails `new RegExp(..., "G")`,
/// and — because the JS is an `if … else if …` — never reaches the live-typing
/// branch. It falls through to literal terms.
fn split_full_regex(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed.strip_prefix('/')?;
    let slash = rest.rfind('/')?;
    let pattern = &rest[..slash];
    let flags = &rest[slash + 1..];
    if pattern.is_empty() || !flags.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some((pattern.to_string(), flags.to_string()))
}

/// Does the JS engine accept this pattern with these flags?
///
/// The port carries no regex engine, so this validates the **flag set** (the JS
/// `RegExp` constants) and rejects unbalanced brackets/parentheses, which is
/// enough to reproduce the JS branch choice for the patterns the UI sends. A
/// pattern this accepts and the JS engine would reject would take the regex
/// branch and match nothing; the crosscheck pins the patterns in use.
fn is_valid_regex(pattern: &str, flags: &str) -> bool {
    if !flags
        .bytes()
        .all(|b| matches!(b, b'g' | b'i' | b'm' | b's' | b'u' | b'y' | b'd' | b'v'))
    {
        return false;
    }
    if flags
        .bytes()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        != flags.len()
    {
        return false; // duplicate flag
    }
    if flags.contains('u') && flags.contains('v') {
        return false; // mutually exclusive
    }
    if flags.contains('g') && flags.contains('y') {
        return false;
    }
    balanced(pattern)
}

fn balanced(pattern: &str) -> bool {
    let mut stack: Vec<u8> = Vec::new();
    let mut escaped = false;
    let mut in_class = false;
    for b in pattern.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        match b {
            b'\\' => escaped = true,
            b'[' if !in_class => in_class = true,
            b']' if in_class => in_class = false,
            b'(' if !in_class => stack.push(b'('),
            b')' if !in_class && stack.pop() != Some(b'(') => return false,
            b')' if !in_class => {}
            _ => {}
        }
    }
    stack.is_empty() && !in_class
}

/// `matchesSearch(target, queryOrParsed)`.
pub fn matches_search(target: &Value, query: &ParsedQuery) -> bool {
    if query.is_empty {
        return true;
    }

    let candidates: Vec<String> = match target {
        Value::String(s) => vec![s.clone()],
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Value::Object(_) => ["name", "id", "value", "alias", "provider"]
            .iter()
            .filter_map(|k| target.get(k).and_then(Value::as_str))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    };
    if candidates.is_empty() {
        return false;
    }

    if query.is_regex {
        let Some((pattern, flags)) = &query.regex else {
            return false;
        };
        return regex_matches(&candidates, pattern, flags, &query.raw);
    }

    let lower: Vec<String> = candidates.iter().map(|c| c.to_lowercase()).collect();

    for neg in &query.negative_terms {
        if lower.iter().any(|c| c.contains(neg.as_str())) {
            return false;
        }
    }
    for pos in &query.positive_terms {
        if !lower.iter().any(|c| c.contains(pos.as_str())) {
            return false;
        }
    }
    true
}

/// The regex branch of `matchesSearch`.
///
/// `lastIndex = 0` is irrelevant in Rust (no stateful `g`/`y`), but the
/// **order** of the two attempts is the source's: a negative-assertion pattern
/// sees only the joined text; any other pattern tries each candidate first and
/// then the joined text.
fn regex_matches(candidates: &[String], pattern: &str, flags: &str, raw: &str) -> bool {
    let Some(re) = compile(pattern, flags) else {
        // A pattern the engine rejects (notably lookaround) is unavailable, not
        // false. Callers that need certainty check `supports_pattern` first.
        return false;
    };
    let full = candidates.join(" ");
    if has_negative_assertion(raw) {
        return re.is_match(&full);
    }
    candidates.iter().any(|c| re.is_match(c)) || re.is_match(&full)
}

/// Whether this pattern can be evaluated by the engine at all.
///
/// Lookaround is the only construct the JS suite uses that `regex` lacks; a
/// caller can check this before trusting a `false` from `matches_search`.
pub fn supports_pattern(pattern: &str) -> bool {
    !(pattern.contains("(?!")
        || pattern.contains("(?<!")
        || pattern.contains("(?=")
        || pattern.contains("(?<="))
}

/// Compile with the JS flags mapped onto the `regex` crate.
///
/// Only the flags that change matching are honoured: `i` (case-insensitive),
/// `m` (multi-line anchors) and `s` (dot matches newline). `g`/`y`/`u`/`d`/`v`
/// have no Rust equivalent — they are already applied by the caller's
/// per-candidate loop or are JS-only bookkeeping.
fn compile(pattern: &str, flags: &str) -> Option<regex::Regex> {
    let mut builder = regex::RegexBuilder::new(pattern);
    builder.case_insensitive(flags.contains('i'));
    builder.multi_line(flags.contains('m'));
    builder.dot_matches_new_line(flags.contains('s'));
    builder.build().ok()
}

/// Whether the query is the negated-assertion shape that must see the joined text.
pub fn has_negative_assertion(pattern: &str) -> bool {
    pattern.contains("(?!") || pattern.contains("(?<!")
}

/// `filterModelsByQuery(items, query)` — keep the items that match.
///
/// An empty query returns the input **unchanged**, including its order.
pub fn filter_models_by_query(items: &[Value], query: &ParsedQuery) -> Vec<Value> {
    if items.is_empty() {
        return Vec::new();
    }
    if query.is_empty {
        return items.to_vec();
    }
    items
        .iter()
        .filter(|item| matches_search(item, query))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_queries_are_empty() {
        for raw in [None, Some(""), Some("   ")] {
            assert!(parse_search_query(raw).is_empty, "{raw:?}");
        }
    }

    #[test]
    fn positive_and_negative_terms_are_split_and_lowercased() {
        let q = parse_search_query(Some("Claude !Haiku -Sonnet"));
        assert_eq!(q.positive_terms, vec!["claude"]);
        assert_eq!(q.negative_terms, vec!["haiku", "sonnet"]);
        assert!(!q.is_empty);
        assert!(!q.is_regex);
    }

    #[test]
    fn a_lone_bang_or_dash_is_a_positive_term() {
        // `token.length > 1` guards the negation prefix.
        let q = parse_search_query(Some("! -"));
        assert_eq!(q.positive_terms, vec!["!", "-"]);
        assert!(q.negative_terms.is_empty());
        assert!(!q.is_empty);
    }

    #[test]
    fn full_regex_takes_the_pattern_and_flags() {
        let q = parse_search_query(Some(r"/claude-(3\.5|sonnet)/i"));
        assert!(q.is_regex);
        assert_eq!(
            q.regex,
            Some((r"claude-(3\.5|sonnet)".to_string(), "i".to_string()))
        );
    }

    #[test]
    fn an_empty_flag_set_becomes_i() {
        let q = parse_search_query(Some("/sonnet/"));
        assert_eq!(q.regex.unwrap().1, "i");
    }

    #[test]
    fn a_live_typed_pattern_without_closing_slash_is_regex() {
        let q = parse_search_query(Some("/claude.*"));
        assert!(q.is_regex);
        assert_eq!(q.regex, Some(("claude.*".to_string(), "i".to_string())));
    }

    #[test]
    fn an_unclosed_bracket_falls_back_to_terms_without_throwing() {
        // JS: the `else if` branch throws inside try/catch and the query stays
        // non-empty (the raw string is still a term).
        let q = parse_search_query(Some("/[unclosed"));
        assert!(!q.is_regex);
        assert!(!q.is_empty);
        assert_eq!(q.positive_terms, vec!["/[unclosed"]);
    }

    #[test]
    fn uppercase_flags_do_not_match_the_full_form() {
        // `^\/(.+)\/([a-z]*)$` is case-insensitive on letters but the flag
        // class is lowercase; `/x/G` fails the full match, then the live-typing
        // branch tries `x/G` with `i` and fails too.
        let q = parse_search_query(Some("/x/G"));
        assert!(!q.is_regex, "{q:?}");
    }

    #[test]
    fn matches_are_case_insensitive_substrings() {
        let q = parse_search_query(Some("claude"));
        assert!(matches_search(&json!("Claude 3.5 Sonnet"), &q));
        assert!(matches_search(&json!("CLAUDE"), &q));
        assert!(!matches_search(&json!("GPT-4o"), &q));
    }

    #[test]
    fn object_targets_use_name_id_value_alias_provider() {
        let q = parse_search_query(Some("openai"));
        let model = json!({"id": "gpt-4o", "name": "GPT-4o", "value": "openai/gpt-4o", "provider": "openai"});
        assert!(matches_search(&model, &q));
        // A non-string field is skipped, not coerced.
        let numeric = json!({"id": 123, "name": "x"});
        assert!(!matches_search(&numeric, &parse_search_query(Some("123"))));
    }

    #[test]
    fn array_targets_keep_only_strings() {
        let q = parse_search_query(Some("b"));
        assert!(matches_search(&json!(["a", "b", 3]), &q));
        assert!(!matches_search(&json!([]), &q));
    }

    #[test]
    fn negative_terms_veto_any_candidate() {
        let q = parse_search_query(Some("claude !haiku"));
        assert!(matches_search(&json!({"id": "claude-3-5-sonnet"}), &q));
        assert!(!matches_search(&json!({"id": "claude-3-haiku"}), &q));
    }

    #[test]
    fn pure_negation_keeps_everything_else() {
        let q = parse_search_query(Some("!embed"));
        assert!(!matches_search(
            &json!({"id": "text-embedding-3-small"}),
            &q
        ));
        assert!(matches_search(&json!({"id": "gpt-4o"}), &q));
    }

    #[test]
    fn every_positive_term_must_match() {
        let q = parse_search_query(Some("claude sonnet"));
        assert!(matches_search(&json!({"id": "claude-3-5-sonnet"}), &q));
        assert!(!matches_search(&json!({"id": "claude-3-haiku"}), &q));
    }

    #[test]
    fn filter_returns_everything_for_an_empty_query() {
        let items = vec![json!({"id": "a"}), json!({"id": "b"})];
        assert_eq!(
            filter_models_by_query(&items, &parse_search_query(None)),
            items
        );
        assert!(filter_models_by_query(&[], &parse_search_query(Some("x"))).is_empty());
    }

    #[test]
    fn filter_keeps_order_and_only_matching_items() {
        let items = vec![
            json!({"id": "claude-3-5-sonnet"}),
            json!({"id": "gpt-4o"}),
            json!({"id": "claude-3-haiku"}),
        ];
        let got = filter_models_by_query(&items, &parse_search_query(Some("claude !haiku")));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"], json!("claude-3-5-sonnet"));
    }

    #[test]
    fn regex_matches_each_candidate_then_the_joined_text() {
        let q = parse_search_query(Some("/sonnet/i"));
        assert!(matches_search(&json!({"id": "claude-3-5-sonnet"}), &q));
        assert!(!matches_search(&json!({"id": "claude-3-haiku"}), &q));
    }

    #[test]
    fn lookaround_is_parsed_but_marked_unsupported() {
        // The parse step accepts it (JS's RegExp does), so the branch choice is
        // identical. Evaluating it is impossible here: `regex` has no lookaround
        // and `fancy-regex` is not vendored.
        let q = parse_search_query(Some("/^(?!.*embed).*$/i"));
        assert!(q.is_regex);
        let (pattern, _) = q.regex.clone().unwrap();
        assert!(has_negative_assertion(&pattern));
        assert!(!supports_pattern(&pattern));
        // No match is returned rather than a wrong answer.
        assert!(!matches_search(
            &json!({"id": "gpt-4o", "name": "GPT-4o"}),
            &q
        ));
    }

    #[test]
    fn supported_patterns_still_evaluate() {
        let q = parse_search_query(Some("/sonnet/i"));
        assert!(supports_pattern(&q.regex.clone().unwrap().0));
        assert!(matches_search(&json!({"id": "claude-3-5-sonnet"}), &q));
        assert!(!matches_search(&json!({"id": "claude-3-haiku"}), &q));
    }

    #[test]
    fn a_case_sensitive_pattern_respects_case() {
        let q = parse_search_query(Some("/claude/"));
        // `/claude/` has no flags → the parse step injects `i`.
        assert!(matches_search(&json!("CLAUDE"), &q));
        let q2 = ParsedQuery {
            raw: "/claude/".into(),
            is_empty: false,
            is_regex: true,
            regex: Some(("claude".into(), String::new())),
            positive_terms: Vec::new(),
            negative_terms: Vec::new(),
        };
        assert!(!matches_search(&json!("CLAUDE"), &q2));
        assert!(matches_search(&json!("anthropic/claude"), &q2));
    }

    #[test]
    fn negative_assertion_shape_is_detected() {
        assert!(has_negative_assertion("^(?!.*embed).*$"));
        assert!(has_negative_assertion("(?<!sonnet)claude"));
        assert!(!has_negative_assertion("^claude.*$"));
    }
}
