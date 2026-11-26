//! Port of `src/lib/db/helpers/jsonCol.js`, `src/lib/db/helpers/nullBytes.js`
//! and `src/lib/db/schema.js`.
//!
//! `schema` adds the declarative table list; see its module docs for why the
//! tables are a slice rather than a map.
//!
//! Both are pure: no imports in the source, no filesystem, no clock, no state.
//!
//! # Representing JS `null` vs `undefined`
//!
//! Measured against the live module, the two are indistinguishable here:
//!
//! ```text
//! parseJson(null)        -> null      parseJson(undefined)        -> null
//! parseJson(null, FB)    -> FB        parseJson(undefined, FB)    -> FB
//! stringifyJson(null)    -> "null"    stringifyJson(undefined)    -> "null"
//! ```
//!
//! `parseJson` uses `str == null` (loose), which matches both, and
//! `stringifyJson` coerces with `value ?? null`. So no wrapper type is needed
//! and none is introduced: `None` covers `null`, `undefined` and a missing
//! argument, and the crosscheck proves the three agree. Introducing a
//! `JsValue::Undefined` variant would suggest a distinction the contract does
//! not have.
//!
//! The one thing `Option` cannot express is a *nested* `undefined`: JS drops an
//! object key whose value is `undefined` and writes `null` for an array slot.
//! That divergence cannot arise from a typed Rust caller, so it is untested by
//! design — see ADR-013.

use serde_json::Value;

pub mod data_dir;
pub mod paths;
pub mod schema;

/// `parseJson(str, fallback = null)`.
///
/// * `None` (JS `null`/`undefined`, no argument) → `fallback`.
/// * A non-string input is returned untouched by the source; typed Rust callers
///   never reach that branch, so it is not a parameter here.
/// * A valid JSON text wins over the fallback, even when it parses to `null`
///   (`"null"`) or `0` (`"0"`). Only an invalid text or an empty string falls back.
pub fn parse_json(text: Option<&str>, fallback: Option<&Value>) -> Option<Value> {
    // `str == null` in the source: null and undefined both take this branch.
    let Some(text) = text else {
        return fallback.cloned();
    };
    match serde_json::from_str::<Value>(text) {
        Ok(v) => Some(v),
        Err(_) => fallback.cloned(),
    }
}

/// `parseJson(str, fallback)` where the fallback is always `{}` or `[]` in
/// practice (`index.js` uses `parseJson(r.data, {})`, `parseJson(r.models, [])`).
/// Kept as a separate entry point so callers do not clone a `Value` to pass it.
pub fn parse_json_or(text: Option<&str>, fallback: Value) -> Value {
    match text {
        None => fallback,
        Some(t) => serde_json::from_str::<Value>(t).unwrap_or(fallback),
    }
}

/// `stringifyJson(value)` — `JSON.stringify(value ?? null)`.
///
/// `None` (JS `null`/`undefined`) becomes the string `"null"`, not `undefined`.
pub fn stringify_json(value: Option<&Value>) -> String {
    match value {
        None => "null".to_string(),
        // `serde_json::to_string` is the same serialisation `JSON.stringify`
        // produces for the values this column holds (no `NaN`, see ADR-013).
        Some(v) => serde_json::to_string(v).expect("a Value always serialises"),
    }
}

/// `stripNullBytes(value)`.
///
/// Every NUL byte is removed from a string; any other value is returned
/// unchanged. **Not recursive**: an array or object keeps the NULs inside it,
/// exactly as the source does. `driver.js` does the per-parameter `map`; that is
/// outside this unit (ADR-013).
/// Returns `None` when the string had no NUL (the caller keeps its value), or
/// `Some(cleaned)` when it did.
pub fn strip_null_bytes_text(value: &str) -> Option<String> {
    if !value.contains('\0') {
        return None;
    }
    Some(value.replace('\0', ""))
}

/// Convenience wrapper matching the JS signature for string inputs.
pub fn strip_null_bytes(value: &str) -> String {
    match strip_null_bytes_text(value) {
        Some(clean) => clean,
        None => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn null_and_missing_use_fallback() {
        assert_eq!(parse_json(None, None), None);
        assert_eq!(parse_json(None, Some(&json!({}))), Some(json!({})));
        assert_eq!(parse_json(None, Some(&json!([]))), Some(json!([])));
    }

    #[test]
    fn valid_json_beats_fallback() {
        // "null" and "0" are valid JSON, not parse failures.
        assert_eq!(
            parse_json(Some("null"), Some(&json!("FB"))),
            Some(json!(null))
        );
        assert_eq!(parse_json(Some("0"), Some(&json!("FB"))), Some(json!(0)));
        assert_eq!(
            parse_json(Some(r#"{"a":1}"#), Some(&json!("FB"))),
            Some(json!({"a": 1}))
        );
    }

    #[test]
    fn invalid_or_empty_uses_fallback() {
        assert_eq!(
            parse_json(Some("{nope"), Some(&json!("FB"))),
            Some(json!("FB"))
        );
        assert_eq!(parse_json(Some(""), Some(&json!("FB"))), Some(json!("FB")));
        assert_eq!(parse_json(Some(""), None), None);
    }

    #[test]
    fn key_order_is_preserved() {
        let v = parse_json(Some(r#"{"z":1,"a":2}"#), None).unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), r#"{"z":1,"a":2}"#);
    }

    #[test]
    fn stringify_null_and_missing_become_literal_null() {
        assert_eq!(stringify_json(None), "null");
        assert_eq!(stringify_json(Some(&json!(null))), "null");
    }

    #[test]
    fn stringify_shapes() {
        assert_eq!(stringify_json(Some(&json!(0))), "0");
        assert_eq!(stringify_json(Some(&json!(false))), "false");
        assert_eq!(stringify_json(Some(&json!("x"))), "\"x\"");
        assert_eq!(stringify_json(Some(&json!({"a": 1}))), r#"{"a":1}"#);
    }

    #[test]
    fn stringify_preserves_key_order() {
        assert_eq!(
            stringify_json(Some(&json!({"z": 1, "a": 2, "m": 3}))),
            r#"{"z":1,"a":2,"m":3}"#
        );
    }

    #[test]
    fn null_bytes_are_removed() {
        assert_eq!(strip_null_bytes("abc"), "abc");
        assert_eq!(strip_null_bytes("a\u{0}b\u{0}"), "ab");
        assert_eq!(strip_null_bytes("\u{0}x"), "x");
        assert_eq!(strip_null_bytes("\u{0}\u{0}"), "");
        assert_eq!(strip_null_bytes(""), "");
    }

    #[test]
    fn no_nul_means_no_allocation() {
        assert_eq!(strip_null_bytes_text("abc"), None);
        assert_eq!(strip_null_bytes_text("a\u{0}b"), Some("ab".to_string()));
    }

    #[test]
    fn json_columns_never_carry_a_literal_nul() {
        // ADR-013: JSON.stringify escapes control characters, so a serialised
        // payload has no literal NUL and stripNullBytes is a no-op on it.
        let text = stringify_json(Some(&json!({"k": "a\u{0}b"})));
        assert!(!text.contains('\u{0}'), "{text}");
        assert_eq!(strip_null_bytes_text(&text), None);
    }
}
