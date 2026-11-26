//! Port of three pure capability helpers:
//!
//! * `matchPattern` — `open-sse/providers/pricing.js`
//! * `isGemini4Model` — `open-sse/providers/capabilities.js`
//! * `capabilitiesFromServiceKind` — `open-sse/providers/capabilities.js`
//!
//! The capability **tables**, `refine`, `getCapabilitiesForModel`, the catalog
//! source slot and `getThinkingLevels` are deliberately absent (ADR-032); they
//! need the 114-entry pattern table and the provider registry.
//!
//! # Why no `regex` crate
//!
//! `matchPattern` builds `^<escaped, * → .*>$` with the `i` flag. A regex engine
//! would be a new dependency for a 51-line function, so the matcher is written by
//! hand — but a hand-written matcher is only acceptable if it provably agrees
//! with the JS **regex**, not with a guess about what that regex does. Three
//! measured surprises drive the implementation:
//!
//! 1. **`.` does not match a line terminator by default.** `matchPattern("*",
//!    "a\nb")` is `false`. ECMAScript's terminator set is four characters —
//!    LF (U+000A), CR (U+000D), LS (U+2028), PS (U+2029) — and measured:
//!    VT, FF, TAB and NUL all still match, so it is *not* "any control char".
//! 2. **`^` and `$` are text anchors** here (no `m` flag), so a model that
//!    contains any of those four can never match.
//! 3. **Case folding without the `u` flag is not `to_uppercase()`.** `ſ` (U+017F)
//!    does *not* match `s`, though `"ſ".toUpperCase() == "S"`. ECMAScript's
//!    `Canonicalize` uses the *simple* uppercase mapping and then keeps the
//!    original character when the mapping leaves ASCII:
//!
//!    ```text
//!    ^ſ$ /i  vs "s"   -> false     (uppercase is "S", non-ASCII → ASCII)
//!    ^Σ$ /i  vs "ς"   -> true      (uppercase is "Σ", non-ASCII → non-ASCII)
//!    ^Å$ /i  vs "å"   -> true
//!    ^ß$ /i  vs "SS"  -> false     (length-changing mapping is not used)
//!    ```
//!
//!    [`js_canonicalize`] reproduces that rule; the crosscheck validates it
//!    against the live `RegExp` over every pair of a 21-character probe set
//!    (441 pairs, 0 mismatches when this was written) as well as over the real
//!    capability patterns.

/// `matchPattern(pattern, model)` — glob `*`, case-insensitive, whole string.
///
/// `*` matches zero or more characters **other than `\n`**, matching the `i`
/// flag's default `.` behaviour in the source. Every other character is literal.
pub fn match_pattern(pattern: &str, model: &str) -> bool {
    // A line terminator anywhere means no match: `.` never crosses one and
    // `^`/`$` anchor the whole text, so even a pattern of nothing but `*` fails.
    // ECMAScript's terminator set is exactly these four.
    if model
        .chars()
        .any(|c| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}'))
    {
        return false;
    }
    let pat: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = model.chars().collect();
    glob_match(&pat, &text)
}

/// Wildcard match over `char` slices, so multi-byte (and non-ASCII) input is
/// handled without byte offsets.
fn glob_match(pat: &[char], text: &[char]) -> bool {
    let mut p = 0usize;
    let mut t = 0usize;
    // Backtracking point: the last `*` seen and how much text it is consuming.
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;

    while t < text.len() {
        if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            p += 1;
            star_text = t;
        } else if p < pat.len() && pat[p] != '*' && chars_eq_folded(pat[p], text[t]) {
            p += 1;
            t += 1;
        } else if let Some(sp) = star {
            // Let the `*` eat one more character and retry from after it.
            p = sp + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    // Trailing `*`s may consume nothing.
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

fn chars_eq_folded(a: char, b: char) -> bool {
    a == b || js_canonicalize(a) == js_canonicalize(b)
}

/// ECMAScript `Canonicalize` for a non-`u`, case-insensitive `RegExp`.
///
/// `to_uppercase()` is ECMAScript's *simple* mapping (it returns one `char` or
/// the original when the mapping would expand). The extra rule is the spec's
/// Unicode-only check: if the character is non-ASCII and its uppercase form is
/// ASCII, the original is kept, which is what makes `ſ` ≠ `s` while `Σ` = `ς`.
fn js_canonicalize(c: char) -> char {
    let upper: String = c.to_uppercase().collect();
    let mut it = upper.chars();
    match (it.next(), it.next()) {
        // `to_uppercase` expands (ß → SS): the source's regex never folds it.
        (Some(_), Some(_)) | (None, _) => c,
        (Some(u), None) => {
            if !c.is_ascii() && u.is_ascii() {
                c
            } else {
                u
            }
        }
    }
}

/// `isGemini4Model(model)` — `/(?:^|\/)gemini-4(?:$|[-.])/i`.
///
/// A non-string (and `null`) is `false`, because the source stringifies with
/// `String(model || "")`. Matching is on the lowercased name and needs either
/// the start of the string or a `/` before `gemini-4`, and `-`, `.` or the end
/// of the string after it — so `gemini-40`, `gemini-4x` and `gemini-4_` are not
/// false positives.
pub fn is_gemini_4_model(model: Option<&str>) -> bool {
    let Some(model) = model else {
        return false;
    };
    // ASCII-only folding, which is exactly what the `i` flag does for an ASCII
    // needle: ECMAScript's `Canonicalize` never folds a non-ASCII character into
    // an ASCII one (that is why `ſ` does not match `s`), so `to_lowercase()` —
    // which can expand (`İ` → two chars) — would be wrong here.
    let bytes = model.as_bytes();
    const NEEDLE: &[u8] = b"Gemini-4";
    let mut from = 0usize;
    while from + NEEDLE.len() <= bytes.len() {
        let at = from;
        let hit = bytes[at..at + NEEDLE.len()]
            .iter()
            .zip(NEEDLE)
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if hit {
            let before_ok = at == 0 || bytes[at - 1] == b'/';
            let after = at + NEEDLE.len();
            let after_ok = matches!(bytes.get(after), None | Some(&b'-') | Some(&b'.'));
            if before_ok && after_ok {
                return true;
            }
        }
        from += 1;
    }
    false
}

/// Command Code CLI's `isKnownTextOnlyModel` denylist: 23 ids that take no image
/// input. Every other model defaults to vision.
pub const COMMANDCODE_TEXT_ONLY: [&str; 23] = [
    "deepseek/deepseek-v4-pro",
    "deepseek/deepseek-v4-flash",
    "deepseek/deepseek-v4-flash-fast",
    "zai-org/glm-5.3",
    "zai-org/glm-5.2",
    "zai-org/glm-5.2-fast",
    "zai-org/glm-5.1",
    "zai-org/glm-5",
    "minimaxai/minimax-m2.7",
    "minimax/minimax-m2.7-free",
    "minimaxai/minimax-m2.5",
    "xiaomi/mimo-v2.5-pro",
    "qwen/qwen3.6-max-preview",
    "qwen/qwen3.7-max",
    "meituan/longcat-2.0:free",
    "stepfun/step-3.5-flash",
    "tencent/hy4-preview",
    "tencent/hy3",
    "tencent/hy3-paid",
    "nvidia/nemotron-3-ultra-550b-a55b",
    "poolside/laguna-s-2.1-free",
    "inclusionai/ling-3.0-flash-free",
    "inclusionai/ling-3.0-flash-sante:free",
];

/// `isCommandCodeTextOnly(model)`.
///
/// Three ways to match, all on the lowercased id:
///
/// 1. the whole id is one of the 23;
/// 2. it equals the last path segment of one (`"glm-5"` for `"zai-org/glm-5"`);
/// 3. it ends with `"/" + <that segment>` (`"vendor/glm-5"`).
///
/// Rule 3 is a **suffix on a segment boundary**, not a substring test:
/// `"xhy3"` and `"hy3x"` are not text-only, `"x/hy3"` is. Confirmed against the
/// live module for every id and the negatives in the crosscheck.
///
/// `None` is the source's `model || ""`, which never matches.
pub fn is_command_code_text_only(model: Option<&str>) -> bool {
    let Some(model) = model else {
        return false;
    };
    let key = model.to_lowercase();
    if COMMANDCODE_TEXT_ONLY.contains(&key.as_str()) {
        return true;
    }
    for id in COMMANDCODE_TEXT_ONLY {
        let base = match id.rfind('/') {
            Some(i) => &id[i + 1..],
            None => id,
        };
        if key == base || key.ends_with(&format!("/{base}")) {
            return true;
        }
    }
    false
}

/// `capabilitiesFromServiceKind(kind)` — a **partial** capability delta.
///
/// The five known kinds map to a one-line delta; anything else is `None` (the
/// source's `null`).
///
/// # Recorded deviation (ADR-030 precedent)
///
/// `SERVICE_KIND_CAPABILITIES[kind]` walks the prototype chain, so `"toString"`,
/// `"valueOf"`, `"hasOwnProperty"` and `"constructor"` return native functions
/// and `"__proto__"` returns `{}` in JS. Rust returns `None` for all of them. No
/// caller passes anything but the five kinds, and a function is not a capability
/// delta, so the branch is unreachable in practice — recorded, not replicated.
pub fn capabilities_from_service_kind(kind: &str) -> Option<&'static [(&'static str, bool)]> {
    Some(match kind {
        "imageToText" => &[("vision", true)],
        "image" => &[("imageOutput", true)],
        "stt" => &[("audioInput", true)],
        "tts" => &[("audioOutput", true)],
        "embedding" => &[("tools", false)],
        _ => return None,
    })
}

/// Every `capabilitiesFromServiceKind` key, in source order.
pub const SERVICE_KINDS: [&str; 5] = ["imageToText", "image", "stt", "tts", "embedding"];

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;

    // Expected values measured from the live modules.

    #[test]
    fn glob_wildcards_and_empty_patterns() {
        assert!(match_pattern("", ""));
        assert!(!match_pattern("", "x"));
        assert!(match_pattern("*", ""));
        assert!(match_pattern("*", "x"));
        assert!(match_pattern("**", ""));
        assert!(match_pattern("**", "x"));
        assert!(match_pattern("***", "zzz"));
        assert!(match_pattern("*", "*"));
        assert!(match_pattern("*a*b*", "xxayybzz"));
        assert!(match_pattern("a**b", "ab"));
        assert!(!match_pattern("abc", "abcd"));
        assert!(!match_pattern("abc", "xabc"));
    }

    #[test]
    fn regex_metacharacters_are_literal() {
        assert!(match_pattern("a.b", "a.b"));
        assert!(!match_pattern("a.b", "axb"));
        for ch in ['.', '(', '[', '?', '+', '^', '$', '|', '{', '}', '-', ']'] {
            let pat = format!("*{ch}*");
            let model = format!("a{ch}b");
            assert!(match_pattern(&pat, &model), "{ch}");
        }
        assert!(match_pattern(r"*\\*", r"a\\b"));
    }

    #[test]
    fn line_terminators_never_match() {
        // ECMAScript's four terminators, measured against the live regex.
        for ch in ['\n', '\r', '\u{2028}', '\u{2029}'] {
            let model = format!("a{ch}b");
            assert!(!match_pattern("*", &model), "{ch:?}");
            assert!(!match_pattern("*b", &model), "{ch:?}");
            assert!(!match_pattern("a*b", &model), "{ch:?}");
            assert!(!match_pattern("*", &ch.to_string()), "{ch:?}");
        }
        // Not terminators: these all still match.
        for ch in ['\t', '\u{000b}', '\u{000c}', '\u{0000}', '\u{0085}'] {
            let model = format!("a{ch}b");
            assert!(match_pattern("*", &model), "{ch:?}");
        }
    }

    #[test]
    fn case_folding_matches_ecmascript_canonicalize() {
        assert!(match_pattern("A", "a"));
        assert!(match_pattern("Ä", "ä"));
        assert!(match_pattern("Å", "å"));
        assert!(match_pattern("I", "i"));
        assert!(match_pattern("Σ", "σ"));
        // Medial sigma also uppercases to Σ.
        assert!(match_pattern("Σ", "ς"));
        assert!(match_pattern("ǅ", "ǆ"));
        // ſ uppercases to ASCII S, so ECMAScript keeps the original: no match.
        assert!(!match_pattern("ſ", "s"));
        assert!(!match_pattern("s", "ſ"));
        // A length-changing uppercase is not folded at all.
        assert!(!match_pattern("ß", "SS"));
        assert!(match_pattern("ß", "ß"));
    }

    #[test]
    fn unicode_model_strings() {
        assert!(match_pattern("*😀*", "x😀y"));
        assert!(match_pattern("*minimax*", "MiniMax-M3"));
        assert!(match_pattern("*glm-5.3*", "zai-org/glm-5.3"));
    }

    #[test]
    fn gemini_4_boundaries() {
        for m in [
            "gemini-4",
            "gemini-4-hydrogen",
            "gemini-4.1",
            "gemini-4-neon",
            "google/gemini-4",
            "GEMINI-4",
        ] {
            assert!(is_gemini_4_model(Some(m)), "{m}");
        }
        for m in [
            "gemini-40",
            "gemini-4x",
            "gemini-4_",
            "xgemini-4",
            "gemini-3",
            "",
        ] {
            assert!(!is_gemini_4_model(Some(m)), "{m}");
        }
        assert!(!is_gemini_4_model(None));
    }

    #[test]
    fn commandcode_text_only_exact_and_suffix() {
        // Every id, verbatim.
        for id in COMMANDCODE_TEXT_ONLY {
            assert!(is_command_code_text_only(Some(id)), "{id}");
        }
        // Last segment alone, and behind a vendor prefix.
        assert!(is_command_code_text_only(Some("glm-5")));
        assert!(is_command_code_text_only(Some("vendor/glm-5")));
        assert!(is_command_code_text_only(Some("deepseek-v4-pro")));
        assert!(is_command_code_text_only(Some("x/y/deepseek-v4-pro")));
        // Case-insensitive.
        assert!(is_command_code_text_only(Some("ZAI-ORG/GLM-5.3")));
        assert!(is_command_code_text_only(Some("DEEPSEEK/DEEPSEEK-V4-PRO")));
    }

    #[test]
    fn commandcode_text_only_boundaries() {
        // Suffix must sit on a `/` boundary, not inside a word.
        assert!(!is_command_code_text_only(Some("hy3x")));
        assert!(!is_command_code_text_only(Some("xhy3")));
        // The bare last segment matches too (it is `zai-org/glm-5.3`'s segment),
        // measured: `commandcode`/`glm-5.3` -> vision false.
        assert!(is_command_code_text_only(Some("glm-5.3")));
        assert!(is_command_code_text_only(Some("zai-org/glm-5.3")));
        // A different id sharing a prefix is not a match.
        assert!(!is_command_code_text_only(Some("glm-5.3x")));
        assert!(is_command_code_text_only(Some("minimax/minimax-m2.7-free")));
        // Unknown ids default to vision (helper says "not text-only").
        assert!(!is_command_code_text_only(Some("qwen3-vl-plus")));
        assert!(!is_command_code_text_only(None));
        assert!(!is_command_code_text_only(Some("")));
    }

    #[test]
    fn service_kind_deltas() {
        assert_eq!(
            capabilities_from_service_kind("imageToText"),
            Some(&[("vision", true)][..])
        );
        assert_eq!(
            capabilities_from_service_kind("embedding"),
            Some(&[("tools", false)][..])
        );
        assert_eq!(capabilities_from_service_kind("nope"), None);
        assert_eq!(capabilities_from_service_kind(""), None);
        for proto in [
            "toString",
            "constructor",
            "valueOf",
            "hasOwnProperty",
            "__proto__",
        ] {
            assert_eq!(capabilities_from_service_kind(proto), None, "{proto}");
        }
    }
}
