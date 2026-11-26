//! Port of `open-sse/providers/models/namePatterns.js` (ADR-020).
//!
//! Two exports: `NAME_PATTERNS` (an ordered pattern table) and
//! `deriveModelName(id)`. The only caller is `open-sse/providers/models/schema.js`
//! (`normalizeModel`), which uses the result as the `name` of a terse registry
//! entry.
//!
//! # No regex engine
//!
//! The eight patterns are ASCII-literal prefixes followed by `\d+(?:\.\d+)?`,
//! an optional ASCII suffix, or `(.+)`. They are matched by hand so no `regex`
//! dependency is added; each matcher reproduces the JS regex semantics that
//! matter here:
//!
//! * `$` without the `m` flag matches only at the very end of the string — **not**
//!   before a trailing newline. `"gpt-5\n"` therefore does not match.
//! * `.` excludes the four JS line terminators (`\n`, `\r`, `U+2028`, `U+2029`).
//! * `\d` is ASCII `[0-9]`.
//! * `/i` case folding is ASCII-only in effect: ECMAScript's non-`unicode`
//!   Canonicalize refuses to fold a character ≥ U+0080 whose uppercase form is
//!   ASCII, so no non-ASCII code point can equal an ASCII pattern character.
//!   Measured: `/s/i` does not match `ſ`, `/k/i` does not match `K` (Kelvin).
//!
//! # Non-string input
//!
//! `deriveModelName` returns a non-string `id` **verbatim**. The Rust API takes
//! a `serde_json::Value` and returns `Value` unchanged for anything but a
//! string, so `null`, `5`, `["gpt-5"]` and `true` round-trip. `undefined` is not
//! representable in `serde_json` and is folded into `Value::Null`, as in
//! ADR-013 — the source returns both unchanged, so the two are indistinguishable
//! at this boundary.
//!
//! # `titleCase`
//!
//! Splits on runs of `-`, `_` or JS whitespace, drops empty groups, uppercases
//! the first character of each remaining word unless it is an ASCII digit, and
//! joins with one space. Two JS details are reproduced:
//!
//! * `String.prototype.split(/\s+/)` uses the JS WhiteSpace + LineTerminator
//!   set, which **includes `U+FEFF` and excludes `U+0085`** — the opposite of
//!   Rust's `char::is_whitespace`. [`is_js_whitespace`] matches JS.
//! * `w.charAt(0)` is one **UTF-16 code unit**. For a word starting with an
//!   astral character that is a lone surrogate, whose `toUpperCase()` is
//!   itself, so the word is returned unchanged. A BMP first character is
//!   uppercased normally, including the expanding `ß` → `SS`.

use serde_json::Value;

/// One entry of `NAME_PATTERNS`: the regex source and flags the JS module
/// exports, in the source's order.
///
/// The JS table also carries a formatter per pattern. Formatters are behaviour,
/// not data, so they live in [`derive_model_name`]; this table preserves the
/// exported constant's observable content — order, source text, flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamePattern {
    pub source: &'static str,
    pub flags: &'static str,
}

/// `NAME_PATTERNS`, in the source's order. First match wins.
pub const NAME_PATTERNS: [NamePattern; 8] = [
    NamePattern {
        source: r"^kimi-k(\d+(?:\.\d+)?)(-thinking)?$",
        flags: "i",
    },
    NamePattern {
        source: r"^glm-(\d+(?:\.\d+)?)(v)?$",
        flags: "i",
    },
    NamePattern {
        source: r"^minimax-m(\d+(?:\.\d+)?)$",
        flags: "i",
    },
    NamePattern {
        source: r"^gpt-(.+)$",
        flags: "i",
    },
    NamePattern {
        source: r"^gemini-(.+)$",
        flags: "i",
    },
    NamePattern {
        source: r"^grok-(.+)$",
        flags: "i",
    },
    NamePattern {
        source: r"^deepseek-(.+)$",
        flags: "i",
    },
    NamePattern {
        source: r"^qwen([\d.]+.*)$",
        flags: "i",
    },
];

// ---------------------------------------------------------------------------
// JS string semantics
// ---------------------------------------------------------------------------

/// The JS `\s` character set: WhiteSpace + LineTerminator.
///
/// Includes `U+FEFF`; excludes `U+0085`, which Rust's `char::is_whitespace`
/// includes. This is the split set `String.prototype.split(/\s+/)` uses.
fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// One of the four JS line terminators, none of which `.` matches.
fn is_line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `startsWith(prefix)` under the `/i` flag, which for ASCII pattern text is
/// ASCII case-insensitive comparison (see the module docs).
///
/// Walked per character rather than by byte offset: `prefix.len()` is a byte
/// count, and slicing there can split a multi-byte character in the input.
fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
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

/// `\d+(?:\.\d+)?` at the start of `s`; returns the matched text and the rest.
///
/// The optional group has no alternative that could rescue a later failure —
/// leaving `".digits"` unconsumed leaves a leading `.` that matches neither `$`
/// nor the literal suffixes below — so a greedy parse without backtracking is
/// equivalent.
fn take_number(s: &str) -> Option<(String, &str)> {
    let d1_len = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if d1_len == 0 {
        return None;
    }
    let d1 = &s[..d1_len];
    let rest = &s[d1_len..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let d2_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if d2_len > 0 {
            return Some((
                format!("{d1}.{}", &after_dot[..d2_len]),
                &after_dot[d2_len..],
            ));
        }
    }
    Some((d1.to_string(), rest))
}

/// `(.+)` at the start of `s`: at least one character, none a line terminator.
fn take_dot_plus(s: &str) -> Option<&str> {
    if s.is_empty() || s.chars().any(is_line_terminator) {
        return None;
    }
    Some(s)
}

/// `titleCase(s)` — the source's private helper.
pub fn title_case(s: &str) -> String {
    s.split(|c| c == '-' || c == '_' || is_js_whitespace(c))
        .filter(|word| !word.is_empty())
        .map(title_word)
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_word(word: &str) -> String {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    // `/^\d/` is ASCII; a digit-leading token keeps its original spelling.
    if first.is_ascii_digit() {
        return word.to_string();
    }
    // `charAt(0)` is one UTF-16 code unit: an astral first character becomes a
    // lone surrogate, and `toUpperCase()` on that is a no-op.
    if first as u32 > 0xFFFF {
        return word.to_string();
    }
    let mut out: String = first.to_uppercase().collect();
    out.push_str(chars.as_str());
    out
}

// ---------------------------------------------------------------------------
// Ported exports
// ---------------------------------------------------------------------------

/// `deriveModelName(id)` — the display name for a terse model id.
///
/// A non-string `id` is returned unchanged. Matching walks [`NAME_PATTERNS`] in
/// order; the first pattern whose whole-string match succeeds supplies the
/// result. No match returns the id verbatim.
pub fn derive_model_name(id: &Value) -> Value {
    let Value::String(s) = id else {
        return id.clone();
    };
    match describe(s) {
        Some(name) => Value::String(name),
        None => Value::String(s.clone()),
    }
}

/// Run the pattern table over `s`, first match wins.
fn describe(s: &str) -> Option<String> {
    // 1. ^kimi-k(\d+(?:\.\d+)?)(-thinking)?$
    if let Some(rest) = strip_prefix_ci(s, "kimi-k") {
        if let Some((num, after)) = take_number(rest) {
            if after.is_empty() {
                return Some(format!("Kimi K{num}"));
            }
            if let Some(tail) = strip_prefix_ci(after, "-thinking") {
                if tail.is_empty() {
                    return Some(format!("Kimi K{num} Thinking"));
                }
            }
        }
    }

    // 2. ^glm-(\d+(?:\.\d+)?)(v)?$
    if let Some(rest) = strip_prefix_ci(s, "glm-") {
        if let Some((num, after)) = take_number(rest) {
            if after.is_empty() {
                return Some(format!("GLM {num}"));
            }
            if let Some(tail) = strip_prefix_ci(after, "v") {
                if tail.is_empty() {
                    return Some(format!("GLM {num}V (Vision)"));
                }
            }
        }
    }

    // 3. ^minimax-m(\d+(?:\.\d+)?)$
    if let Some(rest) = strip_prefix_ci(s, "minimax-m") {
        if let Some((num, after)) = take_number(rest) {
            if after.is_empty() {
                return Some(format!("MiniMax M{num}"));
            }
        }
    }

    // 4-7. ^<family>-(.+)$
    for (prefix, label) in [
        ("gpt-", "GPT"),
        ("gemini-", "Gemini"),
        ("grok-", "Grok"),
        ("deepseek-", "DeepSeek"),
    ] {
        if let Some(rest) = strip_prefix_ci(s, prefix) {
            if let Some(captured) = take_dot_plus(rest) {
                return Some(format!("{label} {}", title_case(captured)));
            }
        }
    }

    // 8. ^qwen([\d.]+.*)$ — the group spans the whole remainder, but the match
    // requires it to start with a digit or '.'.
    if let Some(rest) = strip_prefix_ci(s, "qwen") {
        let starts_numeric = rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || c == '.');
        if starts_numeric && !rest.chars().any(is_line_terminator) {
            return Some(format!("Qwen {}", title_case(rest)));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn name(id: &str) -> String {
        derive_model_name(&json!(id))
            .as_str()
            .expect("string input yields a string")
            .to_string()
    }

    #[test]
    fn families_and_first_match_order() {
        assert_eq!(name("kimi-k2.5"), "Kimi K2.5");
        assert_eq!(name("kimi-k2-thinking"), "Kimi K2 Thinking");
        assert_eq!(name("glm-4.6v"), "GLM 4.6V (Vision)");
        assert_eq!(name("glm-5"), "GLM 5");
        assert_eq!(name("minimax-m2.7"), "MiniMax M2.7");
        assert_eq!(name("gpt-5.4-mini"), "GPT 5.4 Mini");
        assert_eq!(name("deepseek-3-2"), "DeepSeek 3 2");
        assert_eq!(name("qwen3.5-max"), "Qwen 3.5 Max");
    }

    #[test]
    fn case_insensitive_and_anchored() {
        assert_eq!(name("GPT-5"), "GPT 5");
        assert_eq!(name("KIMI-K2.5"), "Kimi K2.5");
        assert_eq!(name("qWeN3"), "Qwen 3");
        // `$` does not match before a trailing newline.
        assert_eq!(name("gpt-5\n"), "gpt-5\n");
        assert_eq!(name("gpt-5\r"), "gpt-5\r");
    }

    #[test]
    fn no_match_returns_the_id_verbatim() {
        for id in [
            "",
            "gpt-",
            "-5",
            "qwen",
            "qwen-3",
            "some-unknown",
            "glm-4.6vv",
        ] {
            assert_eq!(name(id), id, "id {id:?}");
        }
    }

    #[test]
    fn non_strings_pass_through_unchanged() {
        assert_eq!(derive_model_name(&Value::Null), Value::Null);
        assert_eq!(derive_model_name(&json!(5)), json!(5));
        assert_eq!(derive_model_name(&json!(["gpt-5"])), json!(["gpt-5"]));
        assert_eq!(derive_model_name(&json!(true)), json!(true));
    }

    #[test]
    fn title_case_whitespace_and_digits() {
        assert_eq!(title_case("a_b"), "A B");
        assert_eq!(title_case("a--b"), "A B");
        assert_eq!(title_case("4o-mini"), "4o Mini");
        assert_eq!(title_case("a\u{feff}b"), "A B"); // U+FEFF is JS whitespace
        assert_eq!(title_case("a\u{85}b"), "A\u{85}b"); // U+0085 is not
        assert_eq!(title_case("\u{5f0}x"), "\u{5f0}x".to_string()); // astral: unchanged
        assert_eq!(title_case("ßx"), "SSx");
        assert_eq!(title_case("ﬁx"), "FIx");
    }

    #[test]
    fn line_terminators_break_the_generic_families() {
        for tail in ["\n", "\r", "\u{2028}", "\u{2029}"] {
            let id = format!("gpt-a{tail}b");
            assert_eq!(name(&id), id, "tail {tail:?}");
        }
    }

    #[test]
    fn pattern_table_matches_the_source_order() {
        let sources: Vec<&str> = NAME_PATTERNS.iter().map(|p| p.source).collect();
        assert_eq!(sources[0], r"^kimi-k(\d+(?:\.\d+)?)(-thinking)?$");
        assert_eq!(sources[7], r"^qwen([\d.]+.*)$");
        assert!(NAME_PATTERNS.iter().all(|p| p.flags == "i"));
    }
}
