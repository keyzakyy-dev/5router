//! Port of `open-sse/translator/concerns/finishReason.js` (ADR-024).
//!
//! Two mappings between OpenAI `finish_reason` and each provider's stop reason.
//! Every constant comes from `schema-translator`; this crate defines none of
//! its own.
//!
//! # Return type
//!
//! Both functions return `Option<Value>`:
//!
//! * `None` is JavaScript `undefined`.
//! * `Some(Value::Null)` is JavaScript `null`.
//! * Anything else is the value itself, which the source's `default` branches
//!   pass through **unchanged** — `toOpenAIFinish({a:1}, "openai")` returns the
//!   object, and `fromOpenAIFinish(0, "openai")` returns `0`.
//!
//! A `String` return would fabricate a narrowing the source does not have.
//!
//! # Truthiness, not type checks
//!
//! `reason || OPENAI_FINISH_STOP` returns the fallback for every falsy reason —
//! `undefined`, `null`, `""`, `0`, `false`, `NaN` — and carries anything truthy
//! through untouched. That is reproduced with [`js_truthy`], not with
//! `as_str()`.
//!
//! # Gemini folds case on a *stringified* reason
//!
//! The source is `switch (String(reason).toUpperCase())`. `String(null)` is
//! `"NULL"` and `String(["SAFETY"])` is `"SAFETY"`, so an array can match a
//! constant that a bare string cannot. [`js_to_string`] reproduces `String()`.

use schema_translator::{
    CLAUDE_STOP_END_TURN, CLAUDE_STOP_MAX_TOKENS, CLAUDE_STOP_REFUSAL, CLAUDE_STOP_TOOL_USE,
    GEMINI_FINISH_BLOCKLIST, GEMINI_FINISH_MAX_TOKENS, GEMINI_FINISH_PROHIBITED_CONTENT,
    GEMINI_FINISH_RECITATION, GEMINI_FINISH_SAFETY, OPENAI_FINISH_CONTENT_FILTER,
    OPENAI_FINISH_LENGTH, OPENAI_FINISH_STOP, OPENAI_FINISH_TOOL_CALLS,
};
use serde_json::Value;

/// JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` — only the gemini branch needs it.
///
/// `None` is `undefined`, and `String(undefined)` is `"undefined"`, which
/// matches no constant and falls through to `stop`.
fn js_to_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(v) => js_to_string_value(v),
    }
}

fn js_to_string_value(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_to_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `reason || OPENAI_FINISH_STOP`.
///
/// `None` (JS `undefined`) is falsy, so it takes the fallback — the source's
/// `undefined || "stop"` is `"stop"`.
fn reason_or_stop(reason: Option<&Value>) -> Value {
    match reason {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::String(OPENAI_FINISH_STOP.to_string()),
    }
}

/// The reason as a string, when it is one — the only shape the constant
/// switches can match. `undefined` and `null` are both non-strings.
fn reason_str(reason: Option<&Value>) -> Option<&str> {
    reason?.as_str()
}

/// `toOpenAIFinish(reason, format)` — upstream stop reason → OpenAI
/// `finish_reason`.
///
/// `format` is matched with `===`, so it is **not** case-folded: `"Claude"`
/// takes the default branch.
pub fn to_openai_finish(reason: Option<&Value>, format: &Value) -> Option<Value> {
    match format.as_str() {
        Some("claude") => Some(match reason_str(reason) {
            Some(CLAUDE_STOP_MAX_TOKENS) => str_value(OPENAI_FINISH_LENGTH),
            Some(CLAUDE_STOP_TOOL_USE) => str_value(OPENAI_FINISH_TOOL_CALLS),
            Some(CLAUDE_STOP_REFUSAL) => str_value(OPENAI_FINISH_CONTENT_FILTER),
            // END_TURN, STOP_SEQUENCE and every unknown value → stop.
            _ => str_value(OPENAI_FINISH_STOP),
        }),
        Some("commandcode") => Some(match reason_str(reason) {
            Some("stop") => str_value(OPENAI_FINISH_STOP),
            Some("length") => str_value(OPENAI_FINISH_LENGTH),
            Some("tool-calls") | Some("tool_use") => str_value(OPENAI_FINISH_TOOL_CALLS),
            Some("content-filter") => str_value(OPENAI_FINISH_CONTENT_FILTER),
            Some("error") => str_value(OPENAI_FINISH_STOP),
            // `default: return reason || STOP` — the raw value.
            _ => reason_or_stop(reason),
        }),
        Some("gemini") => {
            // `String(reason).toUpperCase()` — `String(undefined)` is
            // "undefined", which matches no constant and falls to `stop`.
            let folded = js_to_upper(&js_to_string(reason));
            Some(match folded.as_str() {
                GEMINI_FINISH_MAX_TOKENS => str_value(OPENAI_FINISH_LENGTH),
                GEMINI_FINISH_SAFETY
                | GEMINI_FINISH_RECITATION
                | GEMINI_FINISH_BLOCKLIST
                | GEMINI_FINISH_PROHIBITED_CONTENT => str_value(OPENAI_FINISH_CONTENT_FILTER),
                // STOP and everything else → stop.
                _ => str_value(OPENAI_FINISH_STOP),
            })
        }
        Some("kiro") | Some("ollama") => Some(match reason_str(reason) {
            Some("tool_calls") | Some("tool_use") => str_value(OPENAI_FINISH_TOOL_CALLS),
            Some("length") | Some("max_tokens") => str_value(OPENAI_FINISH_LENGTH),
            _ => str_value(OPENAI_FINISH_STOP),
        }),
        // `default: return reason || STOP` — the raw value.
        _ => Some(reason_or_stop(reason)),
    }
}

/// `fromOpenAIFinish(reason, format)` — OpenAI `finish_reason` → upstream stop
/// reason. Only `claude` is special; every other format passes `reason`
/// through untouched.
pub fn from_openai_finish(reason: Option<&Value>, format: &Value) -> Option<Value> {
    match format.as_str() {
        Some("claude") => Some(match reason_str(reason) {
            Some(OPENAI_FINISH_LENGTH) => str_value(CLAUDE_STOP_MAX_TOKENS),
            Some(OPENAI_FINISH_TOOL_CALLS) => str_value(CLAUDE_STOP_TOOL_USE),
            Some(OPENAI_FINISH_CONTENT_FILTER) => str_value(CLAUDE_STOP_REFUSAL),
            // STOP and every unknown value → end_turn.
            _ => str_value(CLAUDE_STOP_END_TURN),
        }),
        // `default: return reason` — raw, including undefined and null.
        _ => reason.cloned(),
    }
}

fn str_value(s: &str) -> Value {
    Value::String(s.to_string())
}

/// `String.prototype.toUpperCase()` for the purpose of this switch.
///
/// The constants are ASCII, and ECMAScript's non-`unicode` canonicalisation
/// refuses to fold a non-ASCII character onto one, so an ASCII-only fold picks
/// the same branch. Expanding folds (`ß` → `SS`) are covered by
/// [`js_to_upper`] applying `char::to_uppercase`, which matches JS on BMP.
fn js_to_upper(s: &str) -> String {
    s.chars().flat_map(char::to_uppercase).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn to(reason: Value, format: &str) -> Value {
        to_openai_finish(Some(&reason), &json!(format))
            .expect("toOpenAIFinish never returns undefined")
    }

    fn from(reason: Value, format: &str) -> Value {
        from_openai_finish(Some(&reason), &json!(format))
            .expect("fromOpenAIFinish's claude branch never returns undefined")
    }

    fn from_undef(format: &str) -> Option<Value> {
        from_openai_finish(None, &json!(format))
    }

    #[test]
    fn gemini_constants_and_case_fold() {
        assert_eq!(to(json!("SAFETY"), "gemini"), json!("content_filter"));
        assert_eq!(to(json!("safety"), "gemini"), json!("content_filter"));
        assert_eq!(to(json!("RECITATION"), "gemini"), json!("content_filter"));
        assert_eq!(to(json!("MAX_TOKENS"), "gemini"), json!("length"));
        assert_eq!(to(json!("OTHER"), "gemini"), json!("stop"));
        assert_eq!(to(json!("UNKNOWN_XYZ"), "gemini"), json!("stop"));
    }

    #[test]
    fn claude_refusal_is_content_filter() {
        assert_eq!(to(json!("refusal"), "claude"), json!("content_filter"));
        assert_eq!(to(json!("END_TURN"), "claude"), json!("stop"));
        assert_eq!(to(json!("stop_sequence"), "claude"), json!("stop"));
    }

    #[test]
    fn commandcode_passes_unknown_through() {
        assert_eq!(to(json!("tool-calls"), "commandcode"), json!("tool_calls"));
        assert_eq!(to(json!("xyz"), "commandcode"), json!("xyz"));
        assert_eq!(to(json!(""), "commandcode"), json!("stop"));
    }

    #[test]
    fn falsy_reasons_become_stop_but_truthy_non_strings_pass() {
        assert_eq!(to(Value::Null, "openai"), json!("stop"));
        assert_eq!(to(json!(0), "openai"), json!("stop"));
        assert_eq!(to(json!(false), "openai"), json!("stop"));
        assert_eq!(to(json!(5), "openai"), json!(5));
        assert_eq!(to(json!({"a": 1}), "openai"), json!({"a": 1}));
        assert_eq!(to(json!([]), "openai"), json!([]));
    }

    #[test]
    fn format_is_not_case_folded() {
        assert_eq!(to(json!("refusal"), "Claude"), json!("refusal"));
        assert_eq!(to(json!("refusal"), "CLAUDE"), json!("refusal"));
    }

    #[test]
    fn gemini_stringifies_before_folding() {
        assert_eq!(to(json!(["SAFETY"]), "gemini"), json!("content_filter"));
        assert_eq!(to(json!({"a": 1}), "gemini"), json!("stop"));
    }

    #[test]
    fn from_openai_finish_claude_only() {
        assert_eq!(from(json!("tool_calls"), "claude"), json!("tool_use"));
        assert_eq!(from(json!("content_filter"), "claude"), json!("refusal"));
        assert_eq!(from(json!("length"), "claude"), json!("max_tokens"));
        assert_eq!(from(json!("stop"), "claude"), json!("end_turn"));
        assert_eq!(from(json!("weird"), "claude"), json!("end_turn"));
    }

    #[test]
    fn from_openai_finish_default_passes_raw_values() {
        assert_eq!(from(json!(5), "openai"), json!(5));
        assert_eq!(from(json!(0), "openai"), json!(0));
        assert_eq!(from(json!({"a": 1}), "openai"), json!({"a": 1}));
        assert_eq!(from(Value::Null, "openai"), Value::Null);
        assert_eq!(from(Value::Null, "claude"), json!("end_turn"));
    }

    #[test]
    fn undefined_input_is_distinguished_from_null() {
        // `fromOpenAIFinish(undefined, "openai")` returns undefined; `null` returns null.
        assert_eq!(from_undef("openai"), None);
        assert_eq!(from_undef("claude"), Some(json!("end_turn")));
        // `undefined || "stop"` is "stop".
        assert_eq!(
            to_openai_finish(None, &json!("openai")),
            Some(json!("stop"))
        );
        // String(undefined) is "undefined" → no gemini constant → stop.
        assert_eq!(
            to_openai_finish(None, &json!("gemini")),
            Some(json!("stop"))
        );
    }

    #[test]
    fn constants_come_from_schema_translator() {
        // If the crate redefined a constant, these would still pass; the point of
        // the assertion is that the imported values are the JS literals.
        assert_eq!(OPENAI_FINISH_CONTENT_FILTER, "content_filter");
        assert_eq!(CLAUDE_STOP_REFUSAL, "refusal");
        assert_eq!(GEMINI_FINISH_PROHIBITED_CONTENT, "PROHIBITED_CONTENT");
    }
}
