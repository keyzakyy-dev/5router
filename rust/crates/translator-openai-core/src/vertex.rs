//! Port of `open-sse/translator/request/openai-to-vertex.js` (ADR-072).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToVertexRequest(model, body, stream, credentials)` | [`openai_to_vertex_request`] |
//!
//! One pass over the Gemini body: every synthetic `thoughtSignature` becomes
//! Vertex's native one, and `functionCall`/`functionResponse` lose their `id`
//! (Vertex rejects both).
//!
//! `stream` and `credentials` are accepted by the source and never read — the
//! Gemini converter behind it takes the same four arguments and ignores them
//! too — so they are absent here.

use config_core::instructions::DEFAULT_THINKING_VERTEX_SIGNATURE;
use serde_json::Value;

use crate::gemini::{openai_to_gemini_request, GeminiRequestContext};

/// `openaiToVertexRequest(model, body, stream, credentials)`.
pub fn openai_to_vertex_request(
    model: &Value,
    body: &Value,
    context: &mut GeminiRequestContext<'_>,
) -> Value {
    let gemini = openai_to_gemini_request(model, body, context);
    post_process_for_vertex(gemini)
}

/// `postProcessForVertex(body)`.
fn post_process_for_vertex(mut body: Value) -> Value {
    // `if (!body?.contents) return body` — `[]` is truthy, so only a missing or
    // otherwise falsy `contents` short-circuits.
    let Some(contents) = body.get("contents").filter(|v| js_truthy(v)) else {
        return body;
    };
    // A non-array `contents` is iterated as a single value by `for…of`? No — a
    // string iterates per character and an object throws. Every caller builds an
    // array; anything else is left untouched rather than guessed at.
    let Value::Array(turns) = contents else {
        return body;
    };

    let updated: Vec<Value> = turns
        .iter()
        .map(|turn| {
            let Some(Value::Array(parts)) = turn.get("parts") else {
                return turn.clone();
            };
            let parts: Vec<Value> = parts
                .iter()
                .map(|part| {
                    let mut part = part.clone();
                    let Some(obj) = part.as_object_mut() else {
                        // A non-object part has no `thoughtSignature` or
                        // `functionCall` to touch.
                        return part;
                    };
                    // `part.thoughtSignature !== undefined` — key presence, so an
                    // explicit `null` is replaced too.
                    if obj.contains_key("thoughtSignature") {
                        obj.insert(
                            "thoughtSignature".into(),
                            Value::String(DEFAULT_THINKING_VERTEX_SIGNATURE.to_string()),
                        );
                    }
                    for key in ["functionCall", "functionResponse"] {
                        if let Some(Value::Object(call)) = obj.get_mut(key) {
                            // `"id" in obj` is presence; `shift_remove` keeps the
                            // remaining key order, which `delete` does too.
                            call.shift_remove("id");
                        }
                    }
                    part
                })
                .collect();
            let mut turn = turn.clone();
            if let Some(obj) = turn.as_object_mut() {
                obj.insert("parts".into(), Value::Array(parts));
            }
            turn
        })
        .collect();

    if let Some(obj) = body.as_object_mut() {
        obj.insert("contents".into(), Value::Array(updated));
    }
    body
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
    use utils_core::MemorySignatures;

    fn vertex(body: Value) -> Value {
        let mut signatures = MemorySignatures::default();
        let mut context = GeminiRequestContext {
            session_id: None,
            signatures: &mut signatures,
            now_ms: 1_700_000_000_000,
        };
        openai_to_vertex_request(&json!("gemini-x"), &body, &mut context)
    }

    #[test]
    fn thought_signature_is_replaced_but_only_when_the_key_exists() {
        let body = json!({"contents": [
            {"role": "model", "parts": [
                {"thoughtSignature": "synthetic", "text": "a"},
                {"thoughtSignature": null, "text": "b"},
                {"text": "c"},
            ]},
        ]});
        let out = post_process_for_vertex(body);
        assert_eq!(
            out["contents"][0]["parts"][0]["thoughtSignature"],
            json!(DEFAULT_THINKING_VERTEX_SIGNATURE)
        );
        assert_eq!(
            out["contents"][0]["parts"][1]["thoughtSignature"],
            json!(DEFAULT_THINKING_VERTEX_SIGNATURE)
        );
        assert!(out["contents"][0]["parts"][2]
            .get("thoughtSignature")
            .is_none());
    }

    #[test]
    fn function_ids_are_stripped_and_key_order_kept() {
        let body = json!({"contents": [{"role": "model", "parts": [
            {"functionCall": {"name": "f", "id": "c1", "args": {}}},
            {"functionResponse": {"id": "c1", "name": "f", "response": {}}},
            {"functionCall": {"name": "g", "args": {}}},
        ]}]});
        let out = post_process_for_vertex(body);
        assert_eq!(
            out["contents"][0]["parts"][0]["functionCall"],
            json!({"name": "f", "args": {}})
        );
        assert_eq!(
            out["contents"][0]["parts"][1]["functionResponse"],
            json!({"name": "f", "response": {}})
        );
        assert_eq!(
            out["contents"][0]["parts"][2]["functionCall"],
            json!({"name": "g", "args": {}})
        );
    }

    #[test]
    fn non_array_contents_and_absent_parts_pass_through() {
        let untouched = json!({"contents": null, "system": "s"});
        assert_eq!(post_process_for_vertex(untouched.clone()), untouched);

        let no_parts = json!({"contents": [{"role": "user"}], "tools": []});
        assert_eq!(post_process_for_vertex(no_parts.clone()), no_parts);

        let string_body = json!({"contents": "nope"});
        assert_eq!(post_process_for_vertex(string_body.clone()), string_body);
    }

    #[test]
    fn the_full_path_replaces_the_synthetic_signature_from_the_converter() {
        // The Gemini converter stamps its own synthetic signature on the first
        // tool-call part; Vertex must see its native one instead.
        let out = vertex(json!({
            "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "c1", "function": {"name": "f", "arguments": "{}"}},
                ]},
            ],
        }));
        let parts = out["contents"].as_array().expect("contents");
        let call = parts
            .iter()
            .flat_map(|t| t["parts"].as_array().cloned().unwrap_or_default())
            .find(|p| p.get("functionCall").is_some())
            .expect("functionCall part");
        assert_eq!(
            call["thoughtSignature"],
            json!(DEFAULT_THINKING_VERTEX_SIGNATURE)
        );
        assert!(call["functionCall"].get("id").is_none());
    }
}
