//! Port of `open-sse/translator/response/openai-to-antigravity.js` (ADR-077).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToAntigravityResponse(chunk, state)` | [`openai_to_antigravity_response`] |
//!
//! The reverse of [`crate::antigravity_request`] on the stream side: OpenAI SSE
//! chunks become `{"response": {candidates, modelVersion, responseId, usageMetadata}}`.
//!
//! Tool calls arrive as incremental argument fragments, so they are accumulated
//! silently and emitted **once**, as complete `functionCall` parts, when a
//! `finish_reason` shows up. `state._usage` holds a usage block seen on a
//! chunk with no `choices` (the OpenAI `include_usage` tail).

use schema_translator::concerns::reasoning::extract_reasoning_text;
use schema_translator::finish_reasons::{
    GEMINI_FINISH_MAX_TOKENS, GEMINI_FINISH_SAFETY, GEMINI_FINISH_STOP,
    OPENAI_FINISH_CONTENT_FILTER, OPENAI_FINISH_LENGTH, OPENAI_FINISH_STOP,
    OPENAI_FINISH_TOOL_CALLS,
};
use schema_translator::roles::GEMINI_ROLE_MODEL;
use serde_json::{json, Map, Value};

/// One `tool_calls[index]` being accumulated across chunks.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ToolCallAccum {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// `state` for one OpenAI → Antigravity stream.
///
/// `_toolCallAccum` is a JS object keyed by a **stringified** index, so
/// `Object.keys` returns the keys in integer order; the vec keeps insertion
/// order, which `Object.keys` also does for array-index-like keys (ascending).
#[derive(Debug, Default, Clone)]
pub struct AntigravityResponseState {
    pub tool_call_accum: Vec<(u64, ToolCallAccum)>,
    pub response_id: Option<Value>,
    pub model_version: Option<Value>,
    pub usage: Option<Value>,
    /// `state.toolNameMap` — cloak-prefixed name → original.
    pub tool_name_map: Option<Vec<(String, String)>>,
}

impl AntigravityResponseState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `openaiToAntigravityResponse(chunk, state)`.
///
/// `now_ms` stands in for the `Date.now()` in `resp_${Date.now()}`.
pub fn openai_to_antigravity_response(
    chunk: Option<&Value>,
    state: &mut AntigravityResponseState,
    now_ms: i64,
) -> Option<Value> {
    let chunk = chunk.filter(|v| js_truthy(v))?;

    let choice = match chunk.get("choices").and_then(Value::as_array) {
        Some(choices) => choices.first(),
        None => None,
    };
    let Some(choice) = choice.filter(|v| js_truthy(v)) else {
        // A usage-only chunk caches its usage and emits nothing.
        if let Some(usage) = chunk.get("usage").filter(|v| js_truthy(v)) {
            state.usage = Some(usage.clone());
        }
        return None;
    };

    let delta = choice.get("delta").filter(|v| js_truthy(v));
    let finish_reason = choice.get("finish_reason").filter(|v| js_truthy(v));

    if state.response_id.is_none() {
        state.response_id = Some(
            chunk
                .get("id")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(format!("resp_{now_ms}"))),
        );
    }
    if state.model_version.is_none() {
        state.model_version = Some(
            chunk
                .get("model")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!("")),
        );
    }

    let mut parts: Vec<Value> = Vec::new();

    // `extractReasoningText(delta)` — `reasoning_content` plus the vendor aliases.
    if let Some(delta) = delta {
        let reasoning = extract_reasoning_text(delta);
        if !reasoning.is_empty() {
            parts.push(json!({"thought": true, "text": reasoning}));
        }
        if let Some(content) = delta.get("content").filter(|v| js_truthy(v)) {
            parts.push(json!({"text": content}));
        }
    }

    if let Some(delta) = delta {
        if let Some(calls) = delta.get("tool_calls").filter(|v| js_truthy(v)) {
            // A non-array `tool_calls` is iterated as characters in JS and
            // contributes nothing observable; every caller sends an array.
            if let Some(calls) = calls.as_array() {
                for call in calls {
                    let index = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .or_else(|| {
                            call.get("index")
                                .and_then(Value::as_f64)
                                .filter(|n| *n >= 0.0)
                                .map(|n| n as u64)
                        })
                        .unwrap_or(0);
                    let slot = match state.tool_call_accum.iter_mut().find(|(k, _)| *k == index) {
                        Some((_, accum)) => accum,
                        None => {
                            state
                                .tool_call_accum
                                .push((index, ToolCallAccum::default()));
                            &mut state.tool_call_accum.last_mut().expect("just pushed").1
                        }
                    };
                    if let Some(id) = call.get("id").filter(|v| js_truthy(v)) {
                        slot.id = js_number_core::js_string(id);
                    }
                    if let Some(name) = call
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .filter(|v| js_truthy(v))
                    {
                        slot.name.push_str(&js_number_core::js_string(name));
                    }
                    if let Some(args) = call
                        .get("function")
                        .and_then(|f| f.get("arguments"))
                        .filter(|v| js_truthy(v))
                    {
                        slot.arguments.push_str(&js_number_core::js_string(args));
                    }
                }
            }
            // Wait for `finish_reason` unless this chunk carried content.
            if parts.is_empty() && finish_reason.is_none() {
                return None;
            }
        }
    }

    // On finish, every accumulated call becomes a complete `functionCall` part.
    if finish_reason.is_some() {
        for (_, accum) in &state.tool_call_accum {
            // `JSON.parse(accum.arguments)` with `{}` on any failure — including
            // an empty accumulator, which `JSON.parse("")` rejects.
            let args =
                serde_json::from_str::<Value>(&accum.arguments).unwrap_or_else(|_| json!({}));
            // Restore the original name when cloaking had prefixed it.
            let name = state
                .tool_name_map
                .as_ref()
                .and_then(|map| map.iter().find(|(k, _)| *k == accum.name))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| accum.name.clone());
            parts.push(json!({"functionCall": {"name": name, "args": args}}));
        }
    }

    if parts.is_empty() && finish_reason.is_none() {
        return None;
    }
    if parts.is_empty() && finish_reason.is_some() {
        parts.push(json!({"text": ""}));
    }

    let mut candidate = Map::new();
    candidate.insert(
        "content".into(),
        json!({"role": GEMINI_ROLE_MODEL, "parts": parts}),
    );
    if let Some(finish_reason) = finish_reason {
        let mapped = match finish_reason.as_str() {
            Some(OPENAI_FINISH_STOP) => GEMINI_FINISH_STOP,
            Some(OPENAI_FINISH_LENGTH) => GEMINI_FINISH_MAX_TOKENS,
            Some(OPENAI_FINISH_TOOL_CALLS) => GEMINI_FINISH_STOP,
            Some(OPENAI_FINISH_CONTENT_FILTER) => GEMINI_FINISH_SAFETY,
            // `reasonMap[finishReason] || GEMINI_FINISH.STOP`
            _ => GEMINI_FINISH_STOP,
        };
        candidate.insert("finishReason".into(), json!(mapped));
    }

    let mut response = Map::new();
    response.insert(
        "candidates".into(),
        Value::Array(vec![Value::Object(candidate)]),
    );
    response.insert(
        "modelVersion".into(),
        state.model_version.clone().unwrap_or(Value::Null),
    );
    response.insert(
        "responseId".into(),
        state.response_id.clone().unwrap_or(Value::Null),
    );

    let usage = chunk
        .get("usage")
        .filter(|v| js_truthy(v))
        .or_else(|| state.usage.as_ref().filter(|v| js_truthy(v)));
    if let Some(usage) = usage {
        let mut metadata = Map::new();
        // `|| 0` — a falsy count is written as 0.
        metadata.insert(
            "promptTokenCount".into(),
            js_or_zero(usage.get("prompt_tokens")),
        );
        metadata.insert(
            "candidatesTokenCount".into(),
            js_or_zero(usage.get("completion_tokens")),
        );
        metadata.insert(
            "totalTokenCount".into(),
            js_or_zero(usage.get("total_tokens")),
        );
        if let Some(reasoning_tokens) = usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .filter(|v| js_truthy(v))
        {
            metadata.insert("thoughtsTokenCount".into(), reasoning_tokens.clone());
        }
        if let Some(cached) = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .filter(|v| js_truthy(v))
        {
            metadata.insert("cachedContentTokenCount".into(), cached.clone());
        }
        response.insert("usageMetadata".into(), Value::Object(metadata));
    }

    Some(json!({"response": Value::Object(response)}))
}

/// `v || 0`.
fn js_or_zero(value: Option<&Value>) -> Value {
    match value.filter(|v| js_truthy(v)) {
        Some(value) => value.clone(),
        None => json!(0),
    }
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

    fn step(state: &mut AntigravityResponseState, chunk: Value) -> Option<Value> {
        openai_to_antigravity_response(Some(&chunk), state, NOW)
    }

    #[test]
    fn a_null_chunk_emits_nothing() {
        let mut state = AntigravityResponseState::new();
        assert_eq!(openai_to_antigravity_response(None, &mut state, NOW), None);
        assert_eq!(step(&mut state, Value::Null), None);
    }

    #[test]
    fn fallback_ids_use_the_injected_clock_and_empty_model() {
        let mut state = AntigravityResponseState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": null}]}),
        )
        .expect("chunk");
        assert_eq!(out["response"]["responseId"], json!(format!("resp_{NOW}")));
        assert_eq!(out["response"]["modelVersion"], json!(""));
    }

    #[test]
    fn reasoning_aliases_become_thought_parts() {
        let mut state = AntigravityResponseState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"reasoning": "alias"}, "finish_reason": null}]}),
        )
        .expect("chunk");
        assert_eq!(
            out["response"]["candidates"][0]["content"]["parts"],
            json!([{"thought": true, "text": "alias"}])
        );
    }

    #[test]
    fn an_empty_non_finish_chunk_is_swallowed() {
        let mut state = AntigravityResponseState::new();
        assert_eq!(
            step(
                &mut state,
                json!({"choices": [{"delta": {}, "finish_reason": null}]})
            ),
            None
        );
        // A usage-only chunk caches its usage but emits nothing.
        assert_eq!(
            step(
                &mut state,
                json!({"choices": [], "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}})
            ),
            None
        );
        // The next finish-only chunk reports the cached usage.
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        )
        .expect("chunk");
        assert_eq!(
            out["response"]["usageMetadata"],
            json!({"promptTokenCount": 1, "candidatesTokenCount": 2, "totalTokenCount": 3})
        );
        assert_eq!(
            out["response"]["candidates"][0]["content"]["parts"],
            json!([{"text": ""}])
        );
    }

    #[test]
    fn tool_arguments_accumulate_and_emit_once_at_finish() {
        let mut state = AntigravityResponseState::new();
        assert_eq!(
            step(
                &mut state,
                json!({"choices": [{"delta": {"tool_calls": [
                    {"index": 0, "id": "t1", "function": {"name": "re", "arguments": "{\"a\":"}},
                ]}, "finish_reason": null}]})
            ),
            None
        );
        assert_eq!(
            step(
                &mut state,
                json!({"choices": [{"delta": {"tool_calls": [
                    {"index": 0, "function": {"name": "ad", "arguments": "1}"}},
                ]}, "finish_reason": null}]})
            ),
            None
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        )
        .expect("chunk");
        let candidate = &out["response"]["candidates"][0];
        assert_eq!(
            candidate["content"]["parts"],
            json!([{"functionCall": {"name": "read", "args": {"a": 1}}}])
        );
        assert_eq!(candidate["finishReason"], json!("STOP"));
    }

    #[test]
    fn unparsable_arguments_become_an_empty_object() {
        let mut state = AntigravityResponseState::new();
        step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "t", "function": {"name": "f", "arguments": "nope"}},
            ]}, "finish_reason": null}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        )
        .expect("chunk");
        assert_eq!(
            out["response"]["candidates"][0]["content"]["parts"][0]["functionCall"]["args"],
            json!({})
        );
    }

    #[test]
    fn tool_names_are_restored_from_the_cloak_map() {
        let mut state = AntigravityResponseState::new();
        state.tool_name_map = Some(vec![("read_ide".into(), "read".into())]);
        step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "t", "function": {"name": "read_ide"}},
            ]}, "finish_reason": null}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        )
        .expect("chunk");
        assert_eq!(
            out["response"]["candidates"][0]["content"]["parts"][0]["functionCall"]["name"],
            json!("read")
        );
    }

    #[test]
    fn finish_reasons_map_and_unknown_values_fall_back_to_stop() {
        for (openai, gemini) in [
            ("stop", "STOP"),
            ("length", "MAX_TOKENS"),
            ("tool_calls", "STOP"),
            ("content_filter", "SAFETY"),
            ("something-else", "STOP"),
        ] {
            let mut state = AntigravityResponseState::new();
            let out = step(
                &mut state,
                json!({"choices": [{"delta": {"content": "x"}, "finish_reason": openai}]}),
            )
            .expect("chunk");
            assert_eq!(
                out["response"]["candidates"][0]["finishReason"],
                json!(gemini),
                "finish_reason {openai}"
            );
        }
    }

    #[test]
    fn usage_details_are_conditional_and_counts_default_to_zero() {
        let mut state = AntigravityResponseState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2,
                    "completion_tokens_details": {"reasoning_tokens": 7},
                    "prompt_tokens_details": {"cached_tokens": 4}}}),
        )
        .expect("chunk");
        assert_eq!(
            out["response"]["usageMetadata"],
            json!({
                "promptTokenCount": 1,
                "candidatesTokenCount": 2,
                "totalTokenCount": 0,
                "thoughtsTokenCount": 7,
                "cachedContentTokenCount": 4,
            })
        );

        // Zero-valued detail counts are omitted (`if (…reasoning_tokens)`).
        let mut bare_state = AntigravityResponseState::new();
        let bare = step(
            &mut bare_state,
            json!({"choices": [{"delta": {"content": "x"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3,
                    "completion_tokens_details": {"reasoning_tokens": 0},
                    "prompt_tokens_details": {"cached_tokens": 0}}}),
        )
        .expect("chunk");
        assert_eq!(
            bare["response"]["usageMetadata"],
            json!({"promptTokenCount": 1, "candidatesTokenCount": 2, "totalTokenCount": 3})
        );
    }

    #[test]
    fn state_ids_are_set_once_from_the_first_chunk() {
        let mut state = AntigravityResponseState::new();
        step(
            &mut state,
            json!({"id": "first", "model": "m1",
                "choices": [{"delta": {"content": "a"}, "finish_reason": null}]}),
        );
        let out = step(
            &mut state,
            json!({"id": "second", "model": "m2",
                "choices": [{"delta": {"content": "b"}, "finish_reason": null}]}),
        )
        .expect("chunk");
        assert_eq!(out["response"]["responseId"], json!("first"));
        assert_eq!(out["response"]["modelVersion"], json!("m1"));
    }
}
