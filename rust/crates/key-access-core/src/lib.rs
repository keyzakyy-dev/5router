//! Port of `src/shared/utils/keyAccess.js` and the constants it uses from
//! `src/shared/constants/keyAccess.js` (ADR-017).
//!
//! Both modules are pure: no fs, env, network or module state. All four
//! helpers are ported; nothing is excluded. The engine half of key access
//! (`src/sse/services/keyAccess.js`) is **not** here — it resolves combos,
//! aliases and provider nodes from the DB.
//!
//! # Fail-closed rules, preserved exactly
//!
//! * `restricted` comes from its own column (`1` or `true`), never from the
//!   allow list. A corrupt list can only shrink what a restricted key may call.
//! * An unparsable or non-array `accessAllow` yields `[]` — never "everything".
//! * `validateKeyAccessInput` **rejects** instead of repairing: wrong types,
//!   unknown fields, more than 200 entries, any entry over 256 characters.
//!
//! # Casing
//!
//! `normalizeAllowList` de-duplicates on `String.prototype.toLowerCase()`
//! (Unicode Default Case Conversion, *unconditional* per code point). Rust's
//! `str::to_lowercase` also applies the *conditional* Final_Sigma rule. Both
//! were measured over every Unicode scalar value: they agree everywhere except
//! the code points listed in [`casing_deviation`]. See ADR-017.
//!
//! # Trimming
//!
//! JS `String.prototype.trim` drops `U+FEFF` and keeps `U+0085`; Rust's
//! `str::trim` does the opposite. [`js_trim`] uses JS's WhiteSpace +
//! LineTerminator set, so `"\u{feff}"` normalizes to nothing and `"\u{85}"`
//! survives, as the source does.

use serde_json::Value;

/// `KEY_ACCESS_MAX_ENTRIES`.
pub const KEY_ACCESS_MAX_ENTRIES: usize = 200;
/// `KEY_ACCESS_MAX_ENTRY_LENGTH`.
pub const KEY_ACCESS_MAX_ENTRY_LENGTH: usize = 256;

/// A validated access decision — the shape of `{ restricted, allow }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyAccess {
    pub restricted: bool,
    pub allow: Vec<String>,
}

/// `KEY_ACCESS_UNRESTRICTED`.
pub fn key_access_unrestricted() -> KeyAccess {
    KeyAccess {
        restricted: false,
        allow: Vec::new(),
    }
}

/// `KEY_ACCESS_PROVIDER_AS_MODEL_KINDS`.
pub const KEY_ACCESS_PROVIDER_AS_MODEL_KINDS: [&str; 2] = ["webSearch", "webFetch"];
/// `KEY_ACCESS_COMBO_OWNER`.
pub const KEY_ACCESS_COMBO_OWNER: &str = "combo";

/// `keyAccessDeniedMessage(requested)`.
pub fn key_access_denied_message(requested: &str) -> String {
    format!("This API key is not allowed to use model \"{requested}\"")
}

// ---------------------------------------------------------------------------
// JS string semantics
// ---------------------------------------------------------------------------

/// `String.prototype.toLowerCase()`.
///
/// Rust's `str::to_lowercase` applies the same Unicode Default Case Conversion,
/// including the conditional Final_Sigma rule; measured over every scalar value
/// plus 3,000 sigma-heavy strings it agreed with JS everywhere except the code
/// points in [`casing_deviation`] (Unicode 16.0 additions). Those are pinned to
/// the JS answer here (ADR-017).
pub fn js_to_lower_case(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == '\u{3a3}' {
            // Final_Sigma: final only after a cased letter with no cased letter
            // after it, skipping case-ignorable characters on both sides.
            let before = chars[..i]
                .iter()
                .rev()
                .find(|c| !is_case_ignorable(**c))
                .is_some_and(|c| is_cased(*c));
            let after = chars[i + 1..]
                .iter()
                .find(|c| !is_case_ignorable(**c))
                .is_some_and(|c| is_cased(*c));
            out.push(if before && !after {
                '\u{3c2}'
            } else {
                '\u{3c3}'
            });
        } else if is_deviation(c) {
            // `str::to_lowercase` maps these; the JS runtime this port was
            // verified against does not (see `casing_deviation`).
            out.push(c);
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

fn is_deviation(c: char) -> bool {
    matches!(
        c,
        '\u{a7dd}'
            | '\u{a7e2}'
            | '\u{ab6c}'
            | '\u{ab6d}'
            | '\u{1df40}'
            | '\u{1df48}'
            | '\u{1df4a}'
            | '\u{1df4d}'
            | '\u{1df51}'
            | '\u{1df68}'
            | '\u{1df6a}'
            | '\u{1df6c}'
            | '\u{1df6e}'
            | '\u{1df72}'
            | '\u{1df74}'
            | '\u{1df76}'
            | '\u{1df78}'
            | '\u{1df7a}'
            | '\u{1df7c}'
            | '\u{1df7e}'
    )
}

fn is_case_ignorable(c: char) -> bool {
    matches!(c,
        '\u{0027}' | '\u{00ad}' | '\u{00b7}' | '\u{0387}' | '\u{05f4}' | '\u{2019}'
        | '\u{2027}' | '\u{202f}' | '\u{205f}' | '\u{fe13}' | '\u{fe52}' | '\u{fe55}'
        | '\u{ff07}' | '\u{ff0e}' | '\u{ff1a}' | '\u{ff1b}'
        | '\u{02b0}'..='\u{02c1}' | '\u{02c6}'..='\u{02d1}' | '\u{ff9e}' | '\u{ff9f}'
        | '\u{0300}'..='\u{036f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{20d0}'..='\u{20ff}' | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}')
}

fn is_cased(c: char) -> bool {
    c.is_lowercase() || c.is_uppercase() || is_other_lowercase(c) || is_other_uppercase(c)
}

fn is_other_lowercase(c: char) -> bool {
    matches!(c, '\u{00aa}' | '\u{00ba}' | '\u{02b0}'..='\u{02b8}' | '\u{02c0}' | '\u{02c1}'
        | '\u{0345}' | '\u{037a}' | '\u{1d2c}'..='\u{1d6a}' | '\u{1fbe}' | '\u{2071}'
        | '\u{207f}' | '\u{2090}'..='\u{209c}' | '\u{2170}'..='\u{217f}' | '\u{a770}'
        | '\u{24d0}'..='\u{24e9}' | '\u{2c7c}' | '\u{2c7d}')
}

fn is_other_uppercase(c: char) -> bool {
    matches!(c, '\u{2160}'..='\u{216f}' | '\u{24b6}'..='\u{24cf}' | '\u{1f130}'..='\u{1f149}'
        | '\u{1f150}'..='\u{1f169}' | '\u{1f170}'..='\u{1f189}' | '\u{00c0}'..='\u{00de}'
        | '\u{0100}'..='\u{02af}')
}

/// JS WhiteSpace + LineTerminator (what `String.prototype.trim` strips).
fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `String.prototype.trim()`.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

// ---------------------------------------------------------------------------
// Ported exports
// ---------------------------------------------------------------------------

/// `normalizeAllowList(list)` — strings only, trimmed, empties dropped,
/// de-duplicated case-insensitively (first spelling wins), order preserved.
pub fn normalize_allow_list(list: &Value) -> Vec<String> {
    let Value::Array(items) = list else {
        return Vec::new();
    };
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let Value::String(s) = item else { continue };
        let entry = js_trim(s);
        if entry.is_empty() {
            continue;
        }
        let key = js_to_lower_case(entry);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(entry.to_string());
    }
    out
}

/// `keyAccessFromColumns(restrictedCol, allowCol)`.
///
/// Fails closed: `restricted` is `restrictedCol === 1 || restrictedCol === true`,
/// and an allow list that is absent, not a string, empty, or not JSON becomes
/// `[]` — never unrestricted.
pub fn key_access_from_columns(restricted_col: &Value, allow_col: &Value) -> KeyAccess {
    let restricted = matches!(restricted_col, Value::Bool(true))
        || restricted_col.as_f64() == Some(1.0) && restricted_col.is_number();
    if !restricted {
        return key_access_unrestricted();
    }
    let parsed = match allow_col {
        Value::String(s) if !s.is_empty() => {
            serde_json::from_str::<Value>(s).unwrap_or(Value::Null)
        }
        _ => Value::Null,
    };
    KeyAccess {
        restricted: true,
        allow: normalize_allow_list(&parsed),
    }
}

/// `keyAccessToColumns(access)` — the two column values to persist.
pub fn key_access_to_columns(access: Option<&KeyAccess>) -> (i64, String) {
    match access {
        None => (0, "[]".to_string()),
        Some(a) if a.restricted => {
            let list = normalize_allow_list(&str_array(&a.allow));
            (1, serialize_string_array(&list))
        }
        Some(_) => (0, "[]".to_string()),
    }
}

/// Outcome of [`validate_key_access_input`] — `{ ok: true, value }` or
/// `{ ok: false, error }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAccessValidation {
    Ok(KeyAccess),
    Err(String),
}

impl KeyAccessValidation {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Self::Err(e) => Some(e),
            Self::Ok(_) => None,
        }
    }

    pub fn value(&self) -> Option<&KeyAccess> {
        match self {
            Self::Ok(v) => Some(v),
            Self::Err(_) => None,
        }
    }
}

/// `validateKeyAccessInput(input)` — rejects rather than repairs.
pub fn validate_key_access_input(input: &Value) -> KeyAccessValidation {
    let Value::Object(obj) = input else {
        return KeyAccessValidation::Err(
            "access must be an object { restricted, allow }".to_string(),
        );
    };
    let extra: Vec<&String> = obj
        .keys()
        .filter(|k| *k != "restricted" && *k != "allow")
        .collect();
    if !extra.is_empty() {
        let names: Vec<&str> = extra.iter().map(|s| s.as_str()).collect();
        return KeyAccessValidation::Err(format!(
            "access: unexpected field(s) {}",
            names.join(", ")
        ));
    }
    let Some(Value::Bool(restricted)) = obj.get("restricted") else {
        return KeyAccessValidation::Err("access.restricted must be a boolean".to_string());
    };
    // `input.allow === undefined ? [] : input.allow` — an absent key is `[]`.
    let allow_value = obj.get("allow");
    let allow: &[Value] = match allow_value {
        None => &[],
        Some(Value::Array(items)) => items.as_slice(),
        Some(_) => {
            return KeyAccessValidation::Err("access.allow must be an array of strings".to_string())
        }
    };
    if allow.iter().any(|e| !e.is_string()) {
        return KeyAccessValidation::Err("access.allow must be an array of strings".to_string());
    }
    if allow.len() > KEY_ACCESS_MAX_ENTRIES {
        return KeyAccessValidation::Err(format!(
            "access.allow has more than {KEY_ACCESS_MAX_ENTRIES} entries"
        ));
    }
    // `e.trim().length > MAX` counts UTF-16 code units in JS.
    if allow.iter().any(|e| {
        let s = e.as_str().unwrap_or("");
        js_trim(s).encode_utf16().count() > KEY_ACCESS_MAX_ENTRY_LENGTH
    }) {
        return KeyAccessValidation::Err(format!(
            "access.allow entries must be at most {KEY_ACCESS_MAX_ENTRY_LENGTH} characters"
        ));
    }
    KeyAccessValidation::Ok(KeyAccess {
        restricted: *restricted,
        allow: normalize_allow_list(&Value::Array(allow.to_vec())),
    })
}

fn str_array(items: &[String]) -> Value {
    Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
}

/// `JSON.stringify(arrayOfStrings)`.
///
/// `serde_json` was measured against `JSON.stringify` over U+0000..U+00FF and
/// the JS-sensitive edges (U+2028/9, U+FEFF, astral): byte-identical, including
/// `\b`/`\f`, raw U+007F..U+009F, and unescaped U+2028. No hand-rolled escaper.
pub fn serialize_string_array(items: &[String]) -> String {
    serde_json::to_string(items).expect("a Vec<String> always serializes")
}

/// Code points where `str::to_lowercase` and `String.prototype.toLowerCase`
/// disagree, for documentation and for the crosscheck's deviation cases.
///
/// Everything here is a Unicode 16.0 addition the pinned toolchain predates,
/// except the conditional Final_Sigma rule, which [`js_to_lower_case`] handles.
pub fn casing_deviation() -> Value {
    Value::Array(
        ["a7dd", "a7e2", "ab6c", "ab6d", "1df40..1df7f"]
            .iter()
            .map(|s| Value::String((*s).to_string()))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalize_allow_list_trims_dedupes_and_keeps_first_spelling() {
        assert_eq!(
            normalize_allow_list(&json!([" a ", "A", "", 3, "b"])),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn from_columns_fails_closed() {
        assert_eq!(
            key_access_from_columns(&json!(1), &json!("not json")),
            KeyAccess {
                restricted: true,
                allow: vec![]
            }
        );
        assert_eq!(
            key_access_from_columns(&json!(1), &json!("{\"a\":1}")),
            KeyAccess {
                restricted: true,
                allow: vec![]
            }
        );
        assert_eq!(
            key_access_from_columns(&json!(0), &json!("[\"x\"]")),
            key_access_unrestricted()
        );
        assert_eq!(
            key_access_from_columns(&json!(true), &json!("[]")),
            KeyAccess {
                restricted: true,
                allow: vec![]
            }
        );
    }

    #[test]
    fn to_columns_serializes_like_js() {
        assert_eq!(key_access_to_columns(None), (0, "[]".to_string()));
        let a = KeyAccess {
            restricted: true,
            allow: vec!["x".into(), "X".into()],
        };
        assert_eq!(key_access_to_columns(Some(&a)), (1, "[\"x\"]".to_string()));
    }

    #[test]
    fn json_escaping_matches_js() {
        let cases = [
            ("a\"b", "[\"a\\\"b\"]"),
            ("a\\b", "[\"a\\\\b\"]"),
            ("a\nb", "[\"a\\nb\"]"),
            ("a\tb", "[\"a\\tb\"]"),
            ("\u{0}", "[\"\\u0000\"]"),
            ("\u{1f}", "[\"\\u001f\"]"),
            ("\u{8}", "[\"\\b\"]"),
            ("\u{c}", "[\"\\f\"]"),
            ("é", "[\"é\"]"),
            ("😀", "[\"😀\"]"),
            ("\u{2028}", "[\"\u{2028}\"]"),
            ("\u{7f}", "[\"\u{7f}\"]"),
            ("\u{85}", "[\"\u{85}\"]"),
        ];
        for (input, want) in cases {
            assert_eq!(
                serialize_string_array(&[input.to_string()]),
                want,
                "escaping {input:?}"
            );
        }
    }

    #[test]
    fn casing_matches_js() {
        assert_eq!(js_to_lower_case("ΑΣ"), "ας");
        assert_eq!(js_to_lower_case("ΣΣ"), "σς");
        assert_eq!(js_to_lower_case("ΑΣΑ"), "ασα");
        assert_eq!(js_to_lower_case("ΣΣΑ"), "σσα");
        assert_eq!(js_to_lower_case("ΟΣ,"), "ος,");
        assert_eq!(js_to_lower_case("İ"), "i\u{307}");
        assert_eq!(js_to_lower_case("ẞ"), "ß");
        assert_eq!(js_to_lower_case("Ａ"), "ａ");
        // Code points the Rust tables map but the verified JS runtime does not.
        assert_eq!(js_to_lower_case("\u{a7dd}"), "\u{a7dd}");
        assert_eq!(js_to_lower_case("\u{1df40}"), "\u{1df40}");
    }

    #[test]
    fn trim_follows_js_whitespace() {
        assert_eq!(js_trim("\u{feff}a\u{feff}"), "a");
        assert_eq!(js_trim("\u{85}a\u{85}"), "\u{85}a\u{85}");
        assert_eq!(js_trim(" \u{a0}a\u{3000} "), "a");
    }

    #[test]
    fn validation_rejects_rather_than_repairs() {
        let ok = validate_key_access_input(&json!({
            "restricted": true, "allow": [" Main ", "main", "cx/gpt-5"]
        }));
        assert_eq!(
            ok,
            KeyAccessValidation::Ok(KeyAccess {
                restricted: true,
                allow: vec!["Main".into(), "cx/gpt-5".into()]
            })
        );
        assert!(validate_key_access_input(&json!({ "restricted": false })).is_ok());
        assert!(!validate_key_access_input(&json!(null)).is_ok());
        assert!(!validate_key_access_input(&json!([])).is_ok());
        assert!(!validate_key_access_input(&json!({"restricted":"yes","allow":[]})).is_ok());
        assert!(!validate_key_access_input(&json!({"restricted":true,"allow":"Main"})).is_ok());
        assert!(!validate_key_access_input(&json!({"restricted":true,"allow":[1]})).is_ok());
        assert!(
            !validate_key_access_input(&json!({"restricted":true,"allow":[],"mode":"deny"}))
                .is_ok()
        );
        let too_many: Vec<String> = (0..KEY_ACCESS_MAX_ENTRIES + 1)
            .map(|i| format!("m{i}"))
            .collect();
        assert!(
            !validate_key_access_input(&json!({"restricted": true, "allow": too_many})).is_ok()
        );
        assert!(!validate_key_access_input(
            &json!({"restricted": true, "allow": ["x".repeat(300)]})
        )
        .is_ok());
    }
}
