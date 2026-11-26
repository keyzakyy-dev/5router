//! Port of `open-sse/translator/concerns/json.js`.
//!
//! One function: `safeParseJSON`. Its contract is the two-branch shape, not
//! "parse JSON":
//!
//! - a non-string input is returned **as-is** (`typeof str !== "string"`), so a
//!   caller that passes an already-parsed object gets it back unchanged;
//! - a string is parsed, and a parse error yields the caller's `fallback`.

use serde_json::Value;

/// `safeParseJSON(str, fallback)`.
///
/// `input` is JSON, not necessarily text: when it is not a string it is cloned
/// back out, exactly like the JS `typeof` guard.
pub fn safe_parse_json(input: &Value, fallback: &Value) -> Value {
    // `typeof str !== "string"` → return it untouched.
    match input.as_str() {
        None => input.clone(),
        Some(text) => serde_json::from_str(text).unwrap_or_else(|_| fallback.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn non_string_passes_through_unchanged() {
        for input in [json!(null), json!(1.5), json!({"a": 1}), json!([1, 2])] {
            assert_eq!(safe_parse_json(&input, &json!("fb")), input);
        }
    }

    #[test]
    fn parses_a_json_string() {
        assert_eq!(
            safe_parse_json(&json!(r#"{"a":1,"b":[2,3]}"#), &json!("fb")),
            json!({"a": 1, "b": [2, 3]})
        );
        assert_eq!(safe_parse_json(&json!("null"), &json!("fb")), Value::Null);
        assert_eq!(safe_parse_json(&json!("\"x\""), &json!("fb")), json!("x"));
    }

    #[test]
    fn a_parse_error_yields_the_callers_fallback() {
        // The fallback is the caller's value, not always null: the JS callers
        // pass `null` in one place and `{}` in another.
        assert_eq!(safe_parse_json(&json!("{bad"), &json!("fb")), json!("fb"));
        assert_eq!(safe_parse_json(&json!("{bad"), &Value::Null), Value::Null);
        assert_eq!(safe_parse_json(&json!("{bad"), &json!({})), json!({}));
    }

    #[test]
    fn empty_string_is_a_parse_error_not_a_passthrough() {
        // `""` is a string, so it goes through `JSON.parse` and throws.
        assert_eq!(safe_parse_json(&json!(""), &json!("fb")), json!("fb"));
    }
}
