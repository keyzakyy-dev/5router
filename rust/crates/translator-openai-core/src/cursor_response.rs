//! Port of `open-sse/translator/response/cursor-to-openai.js` (ADR-078).
//!
//! | JS | Rust |
//! |---|---|
//! | `cursorToOpenAIResponse(chunk, state)` | [`cursor_to_openai_response`] |
//!
//! A passthrough, and deliberately not simplified into "return the chunk":
//! `CursorExecutor` already emits OpenAI chunks, and the source's three branches
//! all return `chunk` unchanged, so the **only** behaviour is the falsy guard.
//! Measured against the live module:
//!
//! | input | JS output |
//! |---|---|
//! | `null`, `undefined`, `0`, `""`, `false` | `null` |
//! | `{}` | `{}` |
//! | any object, with or without `object`/`choices` | the same object |
//!
//! `state` is untouched by the source.

use serde_json::Value;

/// `cursorToOpenAIResponse(chunk, state)` — `None` is the source's `null`.
pub fn cursor_to_openai_response(chunk: Option<&Value>) -> Option<Value> {
    let chunk = chunk.filter(|v| js_truthy(v))?;
    Some(chunk.clone())
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Expected values measured from the live module.
    #[test]
    fn falsy_chunks_emit_nothing_and_an_object_passes_through() {
        for falsy in [Value::Null, json!(0), json!(""), json!(false)] {
            assert_eq!(cursor_to_openai_response(Some(&falsy)), None);
        }
        assert_eq!(cursor_to_openai_response(None), None);

        // `{}` is truthy in JS, so it survives.
        assert_eq!(cursor_to_openai_response(Some(&json!({}))), Some(json!({})));

        for chunk in [
            json!({"object": "chat.completion.chunk", "choices": [1]}),
            json!({"object": "chat.completion", "choices": [1]}),
            json!({"object": "other", "choices": [1]}),
            json!({"choices": [1]}),
        ] {
            assert_eq!(cursor_to_openai_response(Some(&chunk)), Some(chunk.clone()));
        }
    }

    #[test]
    fn key_order_is_preserved_exactly() {
        let chunk = json!({"z": 1, "object": "chat.completion.chunk", "a": [1, 2]});
        let out = cursor_to_openai_response(Some(&chunk)).expect("passthrough");
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["z", "object", "a"]);
    }
}
