//! Port of `open-sse/translator/response/gemini-to-openai.js` (ADR-079).
//!
//! | JS | Rust |
//! |---|---|
//! | `geminiToOpenAIResponse(chunk, state)` | [`gemini_to_openai_response`] |
//!
//! One translator serves four source formats (`gemini`, `gemini-cli`,
//! `antigravity`, `vertex`) — all four register it, and the body never branches
//! on the format, so there is one function here.
//!
//! # State
//!
//! `messageId`/`model` are initialised **once**, on the first chunk that has a
//! candidate, and that chunk also emits the `role: "assistant"` opener.
//! `geminiToolCallCount` is Gemini-only bookkeeping: it upgrades a `stop` finish
//! to `tool_calls`, and is deliberately **not** the shared `state.toolCalls`
//! map, which the Claude translator owns.
//!
//! `pendingThoughtSignature` carries a signature part that arrived on its own
//! across to the next `functionCall`, which stores it in the injected signature
//! store.

use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::image::encode_data_uri;
use schema_translator::concerns::reasoning::reasoning_delta;
use schema_translator::defaults::DEFAULT_IMAGE_MIME;
use schema_translator::finish_reasons::OPENAI_FINISH_STOP;
use schema_translator::roles::ROLE_ASSISTANT;
use serde_json::{json, Value};
use utils_core::MemorySignatures;

const OPENAI_BLOCK_FUNCTION: &str = "function";
const OPENAI_BLOCK_IMAGE_URL: &str = "image_url";

/// `state` for one Gemini → OpenAI stream.
#[derive(Debug, Default, Clone)]
pub struct GeminiResponseState {
    pub message_id: Option<Value>,
    pub model: Option<Value>,
    pub function_index: i64,
    /// `state.geminiToolCallCount` — only ever incremented by this translator.
    pub gemini_tool_call_count: i64,
    pub pending_thought_signature: Option<Value>,
    pub usage: Option<Value>,
    pub finish_reason: Option<Value>,
    /// `state.toolNameMap` — AG-cloaked tool name → original.
    pub tool_name_map: Option<Vec<(String, String)>>,
    /// `state.sessionId`, forwarded to the signature store.
    pub session_id: Option<Value>,
}

impl GeminiResponseState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `geminiToOpenAIResponse(chunk, state)`.
///
/// `now_ms` stands in for every `Date.now()` in the source (`chunkMeta`'s
/// `created`, the `msg_${Date.now()}` fallback id, and the call-id fallback).
pub fn gemini_to_openai_response(
    chunk: Option<&Value>,
    state: &mut GeminiResponseState,
    signatures: &mut MemorySignatures,
    now_ms: i64,
) -> Option<Vec<Value>> {
    let chunk = chunk.filter(|v| js_truthy(v))?;

    // The Antigravity wrapper: `chunk.response || chunk`.
    let response = match chunk.get("response").filter(|v| js_truthy(v)) {
        Some(response) => response,
        None => chunk,
    };
    let candidate = response
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .filter(|v| js_truthy(v))?;

    let mut results: Vec<Value> = Vec::new();

    if state.message_id.is_none() {
        state.message_id = Some(
            response
                .get("responseId")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(format!("msg_{now_ms}"))),
        );
        state.model = Some(
            response
                .get("modelVersion")
                .filter(|v| js_truthy(v))
                .cloned()
                .or_else(|| state.model.clone().filter(js_truthy))
                .unwrap_or_else(|| json!("gemini")),
        );
        state.function_index = 0;
        state.gemini_tool_call_count = 0;
        results.push(make_chunk(
            state,
            &json!({"role": ROLE_ASSISTANT}),
            None,
            now_ms,
        ));
    }

    let content = candidate.get("content");
    if let Some(parts) = content
        .and_then(|c| c.get("parts"))
        .filter(|v| js_truthy(v))
        .and_then(Value::as_array)
    {
        for part in parts {
            // Either spelling counts; only a string is kept as pending.
            let signature = part
                .get("thoughtSignature")
                .filter(|v| js_truthy(v))
                .or_else(|| part.get("thought_signature").filter(|v| js_truthy(v)));
            let has_thought_sig = signature.is_some();
            let signed_text = signature.filter(|v| v.is_string()).cloned();
            if let Some(signed_text) = signed_text {
                state.pending_thought_signature = Some(signed_text);
            }
            let is_thought = part.get("thought") == Some(&Value::Bool(true));

            if has_thought_sig {
                // `part.text !== undefined && part.text !== ""`
                let text = part.get("text").filter(|v| **v != json!(""));
                let function_call = part.get("functionCall").filter(|v| js_truthy(v));

                // A standalone signature part waits for the next functionCall.
                if text.is_none() && function_call.is_none() {
                    continue;
                }
                if let Some(text) = text {
                    results.push(make_chunk(
                        state,
                        &text_delta(text, is_thought),
                        None,
                        now_ms,
                    ));
                }
                if let Some(function_call) = function_call {
                    results.push(emit_function_call(
                        function_call,
                        state,
                        signatures,
                        part.get("thoughtSignature")
                            .filter(|v| js_truthy(v))
                            .or_else(|| part.get("thought_signature").filter(|v| js_truthy(v))),
                        now_ms,
                    ));
                    state.pending_thought_signature = None;
                }
                continue;
            }

            if let Some(text) = part.get("text").filter(|v| **v != json!("")) {
                results.push(make_chunk(
                    state,
                    &text_delta(text, is_thought),
                    None,
                    now_ms,
                ));
            }

            if let Some(function_call) = part.get("functionCall").filter(|v| js_truthy(v)) {
                let pending = state.pending_thought_signature.clone().filter(js_truthy);
                results.push(emit_function_call(
                    function_call,
                    state,
                    signatures,
                    pending.as_ref(),
                    now_ms,
                ));
                state.pending_thought_signature = None;
            }

            // `part.inlineData || part.inline_data`
            let inline = part
                .get("inlineData")
                .filter(|v| js_truthy(v))
                .or_else(|| part.get("inline_data").filter(|v| js_truthy(v)));
            if let Some(data) = inline.and_then(|d| d.get("data")).filter(|v| js_truthy(v)) {
                let inline = inline.expect("checked above");
                let mime = inline
                    .get("mimeType")
                    .filter(|v| js_truthy(v))
                    .or_else(|| inline.get("mime_type").filter(|v| js_truthy(v)))
                    .cloned()
                    .unwrap_or_else(|| json!(DEFAULT_IMAGE_MIME));
                results.push(make_chunk(
                    state,
                    &json!({
                        "images": [{
                            "type": OPENAI_BLOCK_IMAGE_URL,
                            "image_url": {
                                "url": encode_data_uri(
                                    &js_number_core::js_string(&mime),
                                    &js_number_core::js_string(data),
                                ),
                            },
                        }],
                    }),
                    None,
                    now_ms,
                ));
            }
        }
    }

    // Usage is read before the finish reason so the final chunk can carry it.
    let usage_meta = response
        .get("usageMetadata")
        .filter(|v| js_truthy(v))
        .or_else(|| chunk.get("usageMetadata").filter(|v| js_truthy(v)));
    if let Some(usage) = usage_core::to_openai_usage(usage_meta.unwrap_or(&Value::Null), "gemini") {
        state.usage = Some(usage);
    }

    if let Some(finish) = candidate.get("finishReason").filter(|v| js_truthy(v)) {
        let mut finish_reason =
            finish_reason_core::to_openai_finish(Some(finish), &json!("gemini"));
        if finish_reason.as_ref().and_then(Value::as_str) == Some(OPENAI_FINISH_STOP)
            && state.gemini_tool_call_count > 0
        {
            finish_reason = Some(json!("tool_calls"));
        }

        let mut final_chunk = make_chunk(state, &json!({}), finish_reason.as_ref(), now_ms);
        if let Some(usage) = &state.usage {
            final_chunk
                .as_object_mut()
                .expect("chunk is an object")
                .insert("usage".into(), usage.clone());
        }
        results.push(final_chunk);
        state.finish_reason = finish_reason;
    }

    (!results.is_empty()).then_some(results)
}

/// `chunkMeta(state)` — `{ id: chatcmpl-<messageId>, created, model }`.
///
/// The source reads `Date.now()` per chunk, so `now_ms` is threaded through
/// rather than hoisted.
fn make_chunk(
    state: &GeminiResponseState,
    delta: &Value,
    finish_reason: Option<&Value>,
    now_ms: i64,
) -> Value {
    let id = Value::String(format!(
        "chatcmpl-{}",
        state
            .message_id
            .as_ref()
            .map(js_number_core::js_string)
            .unwrap_or_default()
    ));
    let created = Value::from(now_ms.div_euclid(1000));
    build_chunk(
        ChunkMeta {
            id: &id,
            created: &created,
            model: state.model.as_ref().unwrap_or(&Value::Null),
        },
        delta,
        finish_reason,
    )
}

/// The delta for a text part: reasoning for a thought, plain content otherwise.
fn text_delta(text: &Value, is_thought: bool) -> Value {
    if is_thought {
        reasoning_delta(&js_number_core::js_string(text), None)
    } else {
        json!({"content": text})
    }
}

/// `emitFunctionCall(functionCall, state, signature)`.
fn emit_function_call(
    function_call: &Value,
    state: &mut GeminiResponseState,
    signatures: &mut MemorySignatures,
    signature: Option<&Value>,
    now_ms: i64,
) -> Value {
    let raw_name = function_call.get("name");
    // Restore the original name when AG cloaking prefixed it.
    let name = raw_name
        .map(js_number_core::js_string)
        .map(|name| {
            state
                .tool_name_map
                .as_ref()
                .and_then(|map| map.iter().find(|(k, _)| *k == name))
                .map(|(_, original)| original.clone())
                .unwrap_or(name)
        })
        .unwrap_or_else(|| "undefined".to_string());

    let args = function_call
        .get("args")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));

    let tool_call_index = state.function_index;
    state.function_index += 1;

    let call_id = function_call
        .get("id")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!(format!("{name}-{now_ms}-{tool_call_index}")));

    if let Some(signature) = signature.filter(|v| js_truthy(v)) {
        let key = js_number_core::js_string(&call_id);
        let family = state
            .model
            .as_ref()
            .map(utils_core::signature_family)
            .unwrap_or(None);
        signatures.set(
            &key,
            &js_number_core::js_string(signature),
            family.as_deref(),
            now_ms,
        );
    }

    let tool_call = json!({
        "id": call_id,
        "index": tool_call_index,
        "type": OPENAI_BLOCK_FUNCTION,
        "function": {
            "name": name,
            "arguments": js_number_core::js_json_stringify(&args),
        },
    });

    // Gemini-only bookkeeping; the shared `state.toolCalls` map belongs to the
    // OpenAI → Claude translator and must not be touched from here.
    state.gemini_tool_call_count += 1;

    make_chunk(state, &json!({"tool_calls": [tool_call]}), None, now_ms)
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

    const NOW: i64 = 1_700_000_000_000;

    fn step(
        state: &mut GeminiResponseState,
        signatures: &mut MemorySignatures,
        chunk: Value,
    ) -> Option<Vec<Value>> {
        gemini_to_openai_response(Some(&chunk), state, signatures, NOW)
    }

    #[test]
    fn a_null_or_candidateless_chunk_emits_nothing() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        assert_eq!(
            gemini_to_openai_response(None, &mut state, &mut signatures, NOW),
            None
        );
        for chunk in [
            json!({}),
            json!({"candidates": []}),
            json!({"response": {"candidates": []}}),
        ] {
            assert_eq!(step(&mut state, &mut signatures, chunk), None);
        }
        // The state was never initialised by a failed chunk.
        assert!(state.message_id.is_none());
    }

    #[test]
    fn the_first_candidate_opens_an_assistant_chunk_with_fallback_ids() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"text": "x"}]}}]}),
        )
        .expect("chunk");
        assert_eq!(out[0]["choices"][0]["delta"], json!({"role": "assistant"}));
        assert_eq!(out[0]["object"], json!("chat.completion.chunk"));
        assert_eq!(out[0]["id"], json!(format!("chatcmpl-msg_{NOW}")));
        assert_eq!(out[0]["model"], json!("gemini"));
        assert_eq!(out[1]["choices"][0]["delta"], json!({"content": "x"}));
    }

    #[test]
    fn ids_are_initialised_once_and_never_overwritten() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        step(
            &mut state,
            &mut signatures,
            json!({"response": {"candidates": [{"content": {"parts": [{"text": "a"}]}}],
                "responseId": "r1", "modelVersion": "m1"}}),
        );
        let out = step(
            &mut state,
            &mut signatures,
            json!({"response": {"candidates": [{"content": {"parts": [{"text": "b"}]}}],
                "responseId": "r2", "modelVersion": "m2"}}),
        )
        .expect("chunk");
        // No second assistant opener, and the ids keep the first chunk's values.
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], json!("chatcmpl-r1"));
        assert_eq!(out[0]["model"], json!("m1"));
    }

    #[test]
    fn a_thought_part_becomes_a_reasoning_delta() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"thought": true, "text": "hm"}]}}]}),
        )
        .expect("chunk");
        assert!(out[1]["choices"][0]["delta"]
            .get("reasoning_content")
            .is_some());
    }

    #[test]
    fn a_standalone_signature_is_held_and_used_by_the_next_call() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        // The signature-only part emits nothing on its own.
        let first = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"thoughtSignature": "sig-pending"}]}}]}),
        )
        .expect("chunk");
        assert_eq!(first.len(), 1); // only the assistant opener
        assert_eq!(state.pending_thought_signature, Some(json!("sig-pending")));

        let second = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "f", "args": {}}}]}}]}),
        )
        .expect("chunk");
        let tool_call = &second[0]["choices"][0]["delta"]["tool_calls"][0];
        assert_eq!(tool_call["function"]["name"], json!("f"));
        // The pending signature was consumed and stored against the call id.
        assert_eq!(state.pending_thought_signature, None);
        assert_eq!(signatures.len(), 1);
    }

    #[test]
    fn a_signature_is_stored_against_the_call_id() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"thoughtSignature": "sig-a", "text": "t"}]}}]}),
        );
        step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [
                {"functionCall": {"id": "call-1", "name": "f", "args": {}}},
            ]}}]}),
        );
        assert_eq!(
            signatures.get_sync(&json!("call-1"), None, None, NOW),
            Some("sig-a".to_string())
        );
    }

    #[test]
    fn parallel_calls_get_ascending_indices_and_the_name_map_wins() {
        let mut state = GeminiResponseState::new();
        state.tool_name_map = Some(vec![("read_ide".into(), "read".into())]);
        let mut signatures = MemorySignatures::new();
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [
                {"functionCall": {"name": "read_ide", "args": {"p": 1}}},
                {"functionCall": {"id": "given", "name": "other"}},
            ]}}]}),
        )
        .expect("chunk");
        let calls: Vec<&Value> = out[1..]
            .iter()
            .map(|c| &c["choices"][0]["delta"]["tool_calls"][0])
            .collect();
        assert_eq!(calls[0]["index"], json!(0));
        assert_eq!(calls[0]["function"]["name"], json!("read"));
        assert_eq!(calls[0]["function"]["arguments"], json!("{\"p\":1}"));
        assert_eq!(calls[1]["index"], json!(1));
        assert_eq!(calls[1]["id"], json!("given"));
        assert_eq!(state.gemini_tool_call_count, 2);
    }

    #[test]
    fn a_stop_finish_upgrades_to_tool_calls_when_a_call_was_seen() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"functionCall": {"name": "f"}}]}}]}),
        );
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"finishReason": "STOP"}],
                "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2}}),
        )
        .expect("chunk");
        let final_chunk = out.last().expect("final");
        assert_eq!(
            final_chunk["choices"][0]["finish_reason"],
            json!("tool_calls")
        );
        assert_eq!(
            final_chunk["usage"],
            json!({"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2})
        );
        assert_eq!(state.finish_reason, Some(json!("tool_calls")));
    }

    #[test]
    fn a_stop_finish_without_calls_stays_stop() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [{"text": "x"}]}, "finishReason": "STOP"}]}),
        )
        .expect("chunk");
        assert_eq!(
            out.last().unwrap()["choices"][0]["finish_reason"],
            json!("stop")
        );
        // No usage metadata, so the final chunk has no `usage` key.
        assert!(out.last().unwrap().get("usage").is_none());
    }

    #[test]
    fn inline_data_encodes_and_defaults_the_mime() {
        let mut state = GeminiResponseState::new();
        let mut signatures = MemorySignatures::new();
        let out = step(
            &mut state,
            &mut signatures,
            json!({"candidates": [{"content": {"parts": [
                {"inlineData": {"mimeType": "image/png", "data": "QUJD"}},
                {"inline_data": {"data": "X"}},
                {"inlineData": {}},
            ]}}]}),
        )
        .expect("chunk");
        let images: Vec<&Value> = out[1..]
            .iter()
            .map(|c| &c["choices"][0]["delta"]["images"][0]["image_url"]["url"])
            .collect();
        assert_eq!(images[0], &json!("data:image/png;base64,QUJD"));
        assert_eq!(images[1], &json!("data:image/png;base64,X"));
        assert_eq!(images.len(), 2);
    }
}
