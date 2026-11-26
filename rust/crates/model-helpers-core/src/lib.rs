//! Pure subset of `open-sse/providers/models/helpers.js` (ADR-022).
//!
//! Ported: `CODEX_REVIEW_SUFFIX`, `isMuseSparkModel`, `isDeepSeekModel`,
//! `isOpencodeFreeTierModel`.
//!
//! **Not ported, deliberately:**
//! * `withCodexReviewModels` — clones entries and **throws** on a model without
//!   a string `id`; whether that throw is part of the contract is undecided.
//! * `opencodeFamilyFormats` — returns a shared table entry whose `match` is a
//!   live `RegExp`, so the return value has identity and carries a regex object.
//!
//! # One transform, three predicates
//!
//! All three predicates run the same two steps and then match:
//!
//! ```js
//! const clean = modelId.replace(/\([^()]+\)\s*$/, "").trim();
//! const base = clean.includes("/") ? clean.split("/").pop() : clean;
//! ```
//!
//! [`base_model_of`] reproduces that exactly. Note the order: the trailing
//! `(suffix)` is removed **before** the slash split, and `trim()` runs after
//! the replace. A trailing whitespace therefore disappears even when there was
//! no parenthesised suffix, which is why `isOpencodeFreeTierModel("mimo-free\n")`
//! is **true** — the newline is gone before `/-free$/i` runs.
//!
//! # Whitespace
//!
//! `\s` in the strip regex and `String.prototype.trim` are both the JS set:
//! `U+FEFF` is included and `U+0085` is not. Rust's `char::is_whitespace` has
//! the opposite rule for those two, so it is never used; [`is_js_whitespace`]
//! matches JS.
//!
//! # Case folding
//!
//! `/i` cannot fold a non-ASCII character onto an ASCII pattern character
//! (ECMAScript's non-`unicode` Canonicalize refuses). All matching here is
//! therefore `eq_ignore_ascii_case`, as in ADR-020.

use serde_json::Value;

/// `CODEX_REVIEW_SUFFIX`.
pub const CODEX_REVIEW_SUFFIX: &str = "-review";

/// JS WhiteSpace + LineTerminator (`\s`, and what `trim()` strips).
fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `String.prototype.trim()` (same set as [`is_js_whitespace`]).
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

/// `modelId.replace(/\([^()]+\)\s*$/, "")` — drop a trailing `(suffix)` plus
/// any whitespace after it.
///
/// Hand-rolled right-to-left scan: the pattern is anchored at the end, so it
/// only ever removes one tail, and `[^()]+` cannot contain a paren (which is
/// why `"a((b))"` is left alone: the character before the final `)` is `(`).
fn strip_trailing_paren(s: &str) -> &str {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    let mut end = chars.len();
    // `\s*$` — trailing JS whitespace belongs to the match.
    while end > 0 && is_js_whitespace(chars[end - 1].1) {
        end -= 1;
    }
    if end == 0 || chars[end - 1].1 != ')' {
        return s;
    }
    let close = end - 1;
    let mut open = close;
    // `[^()]+` — one or more characters that are neither paren.
    while open > 0 && chars[open - 1].1 != '(' && chars[open - 1].1 != ')' {
        open -= 1;
    }
    if open == 0 || chars[open - 1].1 != '(' {
        return s;
    }
    let open = open - 1;
    if close - open < 2 {
        return s; // `[^()]+` needs at least one character between the parens
    }
    &s[..chars[open].0]
}

/// `baseModelId` as the three predicates spell it: strip, trim, last slash
/// segment.
fn base_model_of(model_id: &str) -> &str {
    let clean = js_trim(strip_trailing_paren(model_id));
    match clean.rfind('/') {
        Some(i) => &clean[i + 1..],
        None => clean,
    }
}

/// `isMuseSparkModel(modelId)` — `/^muse[-_]?spark(?:$|[-_:.\s])/i` on the base.
///
/// The `$` alternative allows a bare `muse-spark`; otherwise one separating
/// character from `-`, `_`, `:`, `.` or JS whitespace must follow. `_` and
/// `-` are each optional **once**, so `muse--spark` does not match.
pub fn is_muse_spark_model(model_id: &Value) -> bool {
    let Value::String(s) = model_id else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    let base = base_model_of(s);
    let Some(rest) = strip_prefix_ascii_ci(base, "muse") else {
        return false;
    };
    let rest = match rest.strip_prefix('-').or_else(|| rest.strip_prefix('_')) {
        Some(r) => r,
        None => rest,
    };
    let Some(rest) = strip_prefix_ascii_ci(rest, "spark") else {
        return false;
    };
    match rest.chars().next() {
        None => true, // `$`
        Some(c) => matches!(c, '-' | '_' | ':' | '.') || is_js_whitespace(c),
    }
}

/// `isDeepSeekModel(modelId)` — `/^deepseek-/i` on the base.
pub fn is_deepseek_model(model_id: &Value) -> bool {
    let Value::String(s) = model_id else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    strip_prefix_ascii_ci(base_model_of(s), "deepseek-").is_some()
}

/// `isOpencodeFreeTierModel(modelId)` — `/-free$/i` on the base.
///
/// `$` without the `m` flag matches only at the very end of the string, and the
/// trailing whitespace was already trimmed by [`base_model_of`] — so
/// `"mimo-free\n"` is **true** (verified against the source, not assumed).
pub fn is_opencode_free_tier_model(model_id: &Value) -> bool {
    let Value::String(s) = model_id else {
        return false;
    };
    if s.is_empty() {
        return false;
    }
    let base = base_model_of(s);
    base.len() >= 5 && base[base.len() - 5..].eq_ignore_ascii_case("-free")
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = s;
    for want in prefix.chars() {
        let mut chars = rest.chars();
        let got = chars.next()?;
        if !got.eq_ignore_ascii_case(&want) {
            return None;
        }
        rest = chars.as_str();
    }
    Some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn muse(s: &str) -> bool {
        is_muse_spark_model(&json!(s))
    }
    fn ds(s: &str) -> bool {
        is_deepseek_model(&json!(s))
    }
    fn free(s: &str) -> bool {
        is_opencode_free_tier_model(&json!(s))
    }

    #[test]
    fn suffix_constant() {
        assert_eq!(CODEX_REVIEW_SUFFIX, "-review");
    }

    #[test]
    fn muse_spark_boundaries() {
        for yes in [
            "muse-spark",
            "muse_spark",
            "musespark",
            "muse-spark-1.3",
            "muse-spark_free",
            "muse-spark:beta",
            "muse-spark.1",
            "MUSE-SPARK",
            "x/y/muse-spark",
        ] {
            assert!(muse(yes), "{yes:?} should match");
        }
        for no in [
            "muse-spar",
            "muse--spark",
            "muse__spark",
            "muse-sparks",
            "xmuse-spark",
            "",
        ] {
            assert!(!muse(no), "{no:?} should not match");
        }
    }

    #[test]
    fn muse_spark_whitespace_class_is_js() {
        assert!(muse("muse-spark\u{feff}x"));
        assert!(!muse("muse-spark\u{85}x"));
        assert!(muse("muse-spark\u{3000}x"));
    }

    #[test]
    fn deepseek_prefix() {
        assert!(ds("deepseek-r1"));
        assert!(ds("DeepSeek-V4"));
        assert!(ds("x/y/deepseek-r1"));
        assert!(!ds("deepseek"), "needs the hyphen");
        assert!(ds("deepseek-pro"), "the hyphen is the only requirement");
        assert!(!ds("deepseek.x"));
    }

    #[test]
    fn trailing_paren_then_trim_then_slash() {
        assert_eq!(base_model_of("a(b)"), "a");
        assert_eq!(base_model_of("a(b) "), "a");
        assert_eq!(base_model_of("a(b)(c)"), "a(b)");
        assert_eq!(base_model_of("a()"), "a()");
        assert_eq!(base_model_of("a( )"), "a");
        assert_eq!(base_model_of("a((b))"), "a((b))");
        assert_eq!(base_model_of("a(b) tail"), "a(b) tail");
        assert_eq!(base_model_of("/muse-spark"), "muse-spark");
        assert_eq!(base_model_of("a//muse-spark"), "muse-spark");
    }

    #[test]
    fn free_tier_needs_the_end_of_the_base() {
        assert!(free("mimo-free"));
        assert!(free("x/mimo-free"));
        assert!(free("mimo-FREE"));
        assert!(free("-free"));
        assert!(!free("mimo-free-1"));
        assert!(!free("mimo-free/"));
        // Trailing JS whitespace is trimmed before the match, so these pass.
        assert!(free("mimo-free\n"));
        assert!(free("mimo-free\r\n"));
        assert!(free("mimo-free\u{a0}"));
        // U+0085 is not JS whitespace, so it survives and blocks `$`.
        assert!(!free("mimo-free\u{85}"));
    }

    #[test]
    fn non_strings_are_false() {
        for v in [
            Value::Null,
            json!(5),
            json!(true),
            json!(["muse-spark"]),
            json!({}),
        ] {
            assert!(!is_muse_spark_model(&v));
            assert!(!is_deepseek_model(&v));
            assert!(!is_opencode_free_tier_model(&v));
        }
    }
}
