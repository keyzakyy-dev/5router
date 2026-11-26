//! Port of `open-sse/translator/response/kiro-to-claude.js` (ADR-083).
//!
//! | JS | Rust |
//! |---|---|
//! | `kiroToClaudeResponse(chunk, state)` | [`kiro_to_claude_response`] |
//! | `kiroToClaudeNonStreaming(data)` | [`kiro_to_claude_non_streaming`] |
//!
//! The direct `kiro:claude` route: `KiroExecutor` already emits OpenAI-shaped
//! `chat.completion.chunk` objects, so this is OpenAI chunk → Claude SSE events
//! with no lossy OpenAI pivot in between.
//!
//! # State
//!
//! Four things cross chunks: `thinkingBlockIndex`/`textBlockIndex` (with their
//! started/closed flags), `toolCalls` (index → id/name/blockIndex),
//! `toolArgBuffers` (index → accumulated JSON text), and `usage`. Tool-call
//! arguments arrive as fragments, so they are buffered and flushed **once** at
//! finish as a single `input_json_delta`.
//!
//! Both maps are keyed by the OpenAI `tool_calls[i].index`, and the source
//! iterates `state.toolCalls` in **insertion order** at finish — so the entries
//! are a `Vec` here, not a tree.
//!
//! # `state.usage` changes shape
//!
//! The streaming path stores Claude-shaped usage (`input_tokens`/`output_tokens`)
//! even though it reads OpenAI-shaped fields off the chunk, because that value
//! is emitted verbatim in `message_delta.usage`.

use js_number_core::js_string;
use serde_json::{json, Map, Value};

/// `state.toolCalls` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct KiroToolCall {
    pub id: Value,
    pub name: String,
    pub block_index: i64,
}

/// `state` for one Kiro → Claude stream.
#[derive(Debug, Default, Clone)]
pub struct KiroToClaudeState {
    pub message_start_sent: bool,
    pub message_id: Option<Value>,
    pub model: Option<Value>,
    pub next_block_index: i64,

    pub thinking_block_started: bool,
    pub thinking_block_index: i64,
    pub text_block_started: bool,
    pub text_block_closed: bool,
    pub text_block_index: i64,

    /// `state.toolCalls` — insertion-ordered by the OpenAI `index`.
    pub tool_calls: Vec<(String, KiroToolCall)>,
    /// `state.toolArgBuffers` — same key, accumulated argument text.
    pub tool_arg_buffers: Vec<(String, String)>,

    /// Claude-shaped `{input_tokens, output_tokens, …cache}`.
    pub usage: Option<Value>,
    pub finish_reason: Option<Value>,

    /// `state.toolNameMap` / `state._toolNameMap` — sanitized → client name.
    pub tool_name_map: Option<Vec<(String, String)>>,
}

impl KiroToClaudeState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `restoreToolName(state, name)`.
fn restore_tool_name(state: &KiroToClaudeState, name: Option<&Value>) -> String {
    let raw = match name {
        // `name || ""` — a falsy name is the empty string.
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
    };
    state
        .tool_name_map
        .as_ref()
        .and_then(|map| map.iter().find(|(k, _)| *k == raw).map(|(_, v)| v.clone()))
        .unwrap_or(raw)
}

/// `stopThinkingBlock(state, results)`.
fn stop_thinking_block(state: &mut KiroToClaudeState, results: &mut Vec<Value>) {
    if !state.thinking_block_started {
        return;
    }
    results.push(json!({
        "type": "content_block_stop",
        "index": state.thinking_block_index,
    }));
    state.thinking_block_started = false;
}

/// `stopTextBlock(state, results)` — note the `textBlockClosed` guard, so a
/// text block is closed at most once per open.
fn stop_text_block(state: &mut KiroToClaudeState, results: &mut Vec<Value>) {
    if !state.text_block_started || state.text_block_closed {
        return;
    }
    state.text_block_closed = true;
    results.push(json!({
        "type": "content_block_stop",
        "index": state.text_block_index,
    }));
    state.text_block_started = false;
}

/// `convertFinishReason(reason)`.
fn convert_finish_reason(reason: Option<&Value>) -> &'static str {
    match reason.and_then(Value::as_str) {
        Some("stop") => "end_turn",
        Some("length") => "max_tokens",
        Some("tool_calls") => "tool_use",
        _ => "end_turn",
    }
}

/// `kiroToClaudeResponse(chunk, state)` — `None` is the source's `null`.
///
/// `now_ms` stands in for the `Date.now()` in the `msg_${Date.now()}` fallback.
pub fn kiro_to_claude_response(
    chunk: Option<&Value>,
    state: &mut KiroToClaudeState,
    now_ms: i64,
) -> Option<Vec<Value>> {
    // A string chunk is parsed defensively; the direct path is always objects.
    let data: Value = match chunk {
        None => return None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed == "[DONE]" {
                return None;
            }
            let payload = trimmed
                .strip_prefix("data:")
                .map(str::trim)
                .unwrap_or(trimmed);
            match serde_json::from_str::<Value>(payload) {
                Ok(parsed) => parsed,
                Err(_) => return None,
            }
        }
        Some(other) => other.clone(),
    };

    let choice = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .filter(|v| js_truthy(v))?;

    let empty = Map::new();
    let delta = choice
        .get("delta")
        .and_then(Value::as_object)
        .unwrap_or(&empty);

    let mut results: Vec<Value> = Vec::new();

    // Usage is tracked before `message_start`, and in Claude's shape.
    if let Some(Value::Object(usage)) = data.get("usage").filter(|v| v.is_object()) {
        // `typeof … === "number" ? value : 0` — the value is copied **as-is**,
        // so an integer stays an integer (`1`, never `1.0`).
        let number_or_zero = |key: &str| match usage.get(key) {
            Some(Value::Number(n)) => Value::Number(n.clone()),
            _ => json!(0),
        };
        let mut claude_usage = Map::new();
        claude_usage.insert("input_tokens".into(), number_or_zero("prompt_tokens"));
        claude_usage.insert("output_tokens".into(), number_or_zero("completion_tokens"));

        let details = usage.get("prompt_tokens_details");
        let cache_read = match usage
            .get("cache_read_input_tokens")
            .filter(|v| !v.is_null())
        {
            Some(value) => Some(value.clone()),
            None => details
                .and_then(|d| d.get("cached_tokens"))
                .filter(|v| !v.is_null())
                .cloned(),
        };
        let cache_creation = match usage
            .get("cache_creation_input_tokens")
            .filter(|v| !v.is_null())
        {
            Some(value) => Some(value.clone()),
            None => details
                .and_then(|d| d.get("cache_creation_tokens"))
                .filter(|v| !v.is_null())
                .cloned(),
        };
        if let Some(value) = cache_read.filter(|v| v.is_number()) {
            claude_usage.insert("cache_read_input_tokens".into(), value);
        }
        if let Some(value) = cache_creation.filter(|v| v.is_number()) {
            claude_usage.insert("cache_creation_input_tokens".into(), value);
        }
        state.usage = Some(Value::Object(claude_usage));
    }

    if !state.message_start_sent {
        state.message_start_sent = true;
        // `(typeof data.id === "string" && data.id.replace("chatcmpl-", "")) ||
        // msg_${Date.now()}` — `.replace` rewrites only the first occurrence and
        // an empty result falls through to the fallback.
        let stripped = data
            .get("id")
            .and_then(Value::as_str)
            .map(|id| id.replacen("chatcmpl-", "", 1))
            .filter(|id| !id.is_empty());
        state.message_id = Some(match stripped {
            Some(id) => Value::String(id),
            None => json!(format!("msg_{now_ms}")),
        });
        state.model = Some(
            data.get("model")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!("kiro")),
        );
        state.next_block_index = 0;
        results.push(json!({
            "type": "message_start",
            "message": {
                "id": state.message_id.clone().unwrap_or(Value::Null),
                "type": "message",
                "role": "assistant",
                "model": state.model.clone().unwrap_or(Value::Null),
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0},
            },
        }));
    }

    // `delta.reasoning_content || delta.reasoning`
    let reasoning = delta
        .get("reasoning_content")
        .filter(|v| js_truthy(v))
        .or_else(|| delta.get("reasoning").filter(|v| js_truthy(v)));
    if let Some(reasoning) = reasoning {
        stop_text_block(state, &mut results);
        if !state.thinking_block_started {
            state.thinking_block_index = state.next_block_index;
            state.next_block_index += 1;
            state.thinking_block_started = true;
            results.push(json!({
                "type": "content_block_start",
                "index": state.thinking_block_index,
                "content_block": {"type": "thinking", "thinking": ""},
            }));
        }
        results.push(json!({
            "type": "content_block_delta",
            "index": state.thinking_block_index,
            "delta": {"type": "thinking_delta", "thinking": reasoning},
        }));
    }

    if let Some(content) = delta.get("content").filter(|v| js_truthy(v)) {
        stop_thinking_block(state, &mut results);
        if !state.text_block_started {
            state.text_block_index = state.next_block_index;
            state.next_block_index += 1;
            state.text_block_started = true;
            state.text_block_closed = false;
            results.push(json!({
                "type": "content_block_start",
                "index": state.text_block_index,
                "content_block": {"type": "text", "text": ""},
            }));
        }
        results.push(json!({
            "type": "content_block_delta",
            "index": state.text_block_index,
            "delta": {"type": "text_delta", "text": content},
        }));
    }

    if let Some(tool_calls) = delta.get("tool_calls").filter(|v| js_truthy(v)) {
        // A non-array `tool_calls` iterates as characters in JS and contributes
        // nothing observable; every caller sends an array.
        if let Some(tool_calls) = tool_calls.as_array() {
            for call in tool_calls {
                let index = call.get("index").cloned().unwrap_or_else(|| json!(0));
                let key = js_string(&index);

                if let Some(id) = call.get("id").filter(|v| js_truthy(v)) {
                    stop_thinking_block(state, &mut results);
                    stop_text_block(state, &mut results);
                    let block_index = state.next_block_index;
                    state.next_block_index += 1;
                    let name =
                        restore_tool_name(state, call.get("function").and_then(|f| f.get("name")));
                    let entry = KiroToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        block_index,
                    };
                    match state.tool_calls.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = entry,
                        None => state.tool_calls.push((key.clone(), entry)),
                    }
                    results.push(json!({
                        "type": "content_block_start",
                        "index": block_index,
                        "content_block": {
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": {},
                        },
                    }));
                }

                if let Some(arguments) = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .filter(|v| js_truthy(v))
                {
                    // Only buffered when a start for this index already exists.
                    if state.tool_calls.iter().any(|(k, _)| *k == key) {
                        let fragment = js_string(arguments);
                        match state.tool_arg_buffers.iter_mut().find(|(k, _)| *k == key) {
                            Some(slot) => slot.1.push_str(&fragment),
                            None => state.tool_arg_buffers.push((key.clone(), fragment)),
                        }
                    }
                }
            }
        }
    }

    if let Some(finish_reason) = choice.get("finish_reason").filter(|v| js_truthy(v)) {
        stop_thinking_block(state, &mut results);
        stop_text_block(state, &mut results);

        for (key, tool_info) in &state.tool_calls {
            let buffered = state
                .tool_arg_buffers
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty());
            if let Some(buffered) = buffered {
                results.push(json!({
                    "type": "content_block_delta",
                    "index": tool_info.block_index,
                    "delta": {"type": "input_json_delta", "partial_json": buffered},
                }));
            }
            results.push(json!({
                "type": "content_block_stop",
                "index": tool_info.block_index,
            }));
        }

        state.finish_reason = Some(finish_reason.clone());
        let final_usage = state
            .usage
            .clone()
            .unwrap_or_else(|| json!({"input_tokens": 0, "output_tokens": 0}));
        results.push(json!({
            "type": "message_delta",
            "delta": {"stop_reason": convert_finish_reason(Some(finish_reason))},
            "usage": final_usage,
        }));
        results.push(json!({"type": "message_stop"}));
    }

    (!results.is_empty()).then_some(results)
}

/// `kiroToClaudeNonStreaming(data)` — for an aggregated OpenAI completion.
///
/// `now_ms` stands in for both `Date.now()` uses.
pub fn kiro_to_claude_non_streaming(data: &Value, now_ms: i64) -> Value {
    let mut content: Vec<Value> = Vec::new();
    let choice = data
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first());
    let empty = Map::new();
    let message = choice
        .and_then(|c| c.get("message"))
        .and_then(Value::as_object)
        .unwrap_or(&empty);

    if let Some(text) = message.get("content").filter(|v| js_truthy(v)) {
        content.push(json!({"type": "text", "text": text}));
    }

    if let Some(Value::Array(calls)) = message.get("tool_calls") {
        for call in calls {
            // `typeof arguments === "string" ? JSON.parse : arguments || {}`,
            // and a parse error is `{}`.
            let arguments = call.get("function").and_then(|f| f.get("arguments"));
            let input = match arguments {
                Some(Value::String(text)) => {
                    serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({}))
                }
                Some(other) if js_truthy(other) => other.clone(),
                _ => json!({}),
            };
            let id = match call.get("id").filter(|v| js_truthy(v)) {
                Some(id) => id.clone(),
                None => json!(format!("toolu_{now_ms}")),
            };
            content.push(json!({
                "type": "tool_use",
                "id": id,
                "name": restore_tool_name_from_data(data, call.get("function").and_then(|f| f.get("name"))),
                "input": input,
            }));
        }
    }

    let usage = data.get("usage").filter(|v| js_truthy(v));

    let mut usage_out = Map::new();
    usage_out.insert(
        "input_tokens".into(),
        js_or_zero(usage.and_then(|u| u.get("prompt_tokens"))),
    );
    usage_out.insert(
        "output_tokens".into(),
        js_or_zero(usage.and_then(|u| u.get("completion_tokens"))),
    );
    let details = usage.and_then(|u| u.get("prompt_tokens_details"));
    let cache_read = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .filter(|v| !v.is_null())
        .or_else(|| {
            details
                .and_then(|d| d.get("cached_tokens"))
                .filter(|v| !v.is_null())
        });
    if let Some(value) = cache_read.filter(|v| v.is_number()) {
        usage_out.insert("cache_read_input_tokens".into(), value.clone());
    }
    let cache_creation = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .filter(|v| !v.is_null())
        .or_else(|| {
            details
                .and_then(|d| d.get("cache_creation_tokens"))
                .filter(|v| !v.is_null())
        });
    if let Some(value) = cache_creation.filter(|v| v.is_number()) {
        usage_out.insert("cache_creation_input_tokens".into(), value.clone());
    }

    json!({
        "id": format!("msg_{now_ms}"),
        "type": "message",
        "role": "assistant",
        "content": content,
        "model": match data.get("model").filter(|v| js_truthy(v)) {
            Some(model) => model.clone(),
            None => json!("kiro"),
        },
        "stop_reason": convert_finish_reason(
            choice.and_then(|c| c.get("finish_reason")).filter(|v| js_truthy(v)).or(Some(&json!("stop"))),
        ),
        "usage": Value::Object(usage_out),
    })
}

/// `restoreToolName(data, name)` for the non-streaming helper, which reads the
/// map off `data` (`toolNameMap` then `_toolNameMap`).
fn restore_tool_name_from_data(data: &Value, name: Option<&Value>) -> String {
    let raw = match name {
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
    };
    let map = data
        .get("toolNameMap")
        .filter(|v| js_truthy(v))
        .or_else(|| data.get("_toolNameMap").filter(|v| js_truthy(v)));
    // The source requires a `Map` (`typeof map.get === "function"`); a plain
    // object or array has no `get`, so the raw name passes through.
    if let Some(Value::Object(entries)) = map {
        if let Some(Value::String(mapped)) = entries.get(&raw) {
            return mapped.clone();
        }
    }
    raw
}

/// `usage.prompt_tokens || 0` and friends.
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

    fn step(state: &mut KiroToClaudeState, chunk: Value) -> Option<Vec<Value>> {
        kiro_to_claude_response(Some(&chunk), state, NOW)
    }

    #[test]
    fn the_first_chunk_opens_with_message_start_and_strips_chatcmpl() {
        let mut state = KiroToClaudeState::new();
        let out = step(
            &mut state,
            json!({"id": "chatcmpl-abc", "model": "kiro-x",
                "choices": [{"delta": {"content": "x"}}]}),
        )
        .expect("events");
        assert_eq!(out[0]["type"], json!("message_start"));
        assert_eq!(out[0]["message"]["id"], json!("abc"));
        assert_eq!(out[0]["message"]["model"], json!("kiro-x"));
        assert_eq!(
            out[0]["message"]["usage"],
            json!({"input_tokens": 0, "output_tokens": 0})
        );

        // A second chunk does not repeat it.
        let second = step(
            &mut state,
            json!({"choices": [{"delta": {"content": "y"}}]}),
        )
        .expect("events");
        assert!(second.iter().all(|e| e["type"] != json!("message_start")));
    }

    #[test]
    fn a_bare_chatcmpl_prefix_falls_back_to_the_clock() {
        let mut state = KiroToClaudeState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-", "choices": [{"delta": {"content": "x"}}]}),
        );
        // `.replace` leaves "" which is falsy, so the fallback id wins.
        assert_eq!(state.message_id, Some(json!(format!("msg_{NOW}"))));
    }

    #[test]
    fn a_chunk_with_no_choices_or_no_data_emits_nothing() {
        let mut state = KiroToClaudeState::new();
        assert_eq!(kiro_to_claude_response(None, &mut state, NOW), None);
        assert_eq!(step(&mut state, json!({"choices": []})), None);
        assert_eq!(step(&mut state, json!({})), None);
        // The state was never initialised.
        assert!(!state.message_start_sent);
    }

    #[test]
    fn a_string_chunk_is_parsed_including_the_data_prefix() {
        let mut state = KiroToClaudeState::new();
        let out = step(
            &mut state,
            json!("data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"),
        )
        .expect("events");
        assert!(out.iter().any(|e| e["delta"]["text"] == json!("hi")));

        for skipped in [json!("  "), json!("[DONE]"), json!("not json")] {
            assert_eq!(step(&mut state, skipped), None);
        }
    }

    #[test]
    fn usage_is_stored_in_claude_shape_with_both_cache_spellings() {
        let mut state = KiroToClaudeState::new();
        step(
            &mut state,
            json!({"choices": [{"delta": {"content": "x"}}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 2,
                    "prompt_tokens_details": {"cached_tokens": 3, "cache_creation_tokens": 1}}}),
        );
        assert_eq!(
            state.usage,
            Some(json!({"input_tokens": 5, "output_tokens": 2,
                "cache_read_input_tokens": 3, "cache_creation_input_tokens": 1}))
        );

        // The flat spelling wins over the nested one.
        let mut flat = KiroToClaudeState::new();
        step(
            &mut flat,
            json!({"choices": [{"delta": {"content": "x"}}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1,
                    "cache_read_input_tokens": 7,
                    "prompt_tokens_details": {"cached_tokens": 9}}}),
        );
        assert_eq!(
            flat.usage.as_ref().unwrap()["cache_read_input_tokens"],
            json!(7)
        );

        // A zero cache value is still written (the guard is `typeof number`).
        assert_eq!(flat.usage.as_ref().unwrap()["input_tokens"], json!(1));
    }

    #[test]
    fn non_numeric_usage_fields_become_zero() {
        let mut state = KiroToClaudeState::new();
        step(
            &mut state,
            json!({"choices": [{"delta": {"content": "x"}}],
                "usage": {"prompt_tokens": "5", "completion_tokens": null,
                    "cache_read_input_tokens": "3"}}),
        );
        // `typeof … === "number"` — a string is not kept as a cache value.
        assert_eq!(
            state.usage,
            Some(json!({"input_tokens": 0, "output_tokens": 0}))
        );
    }

    #[test]
    fn thinking_then_text_close_each_other_in_order() {
        let mut state = KiroToClaudeState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"reasoning_content": "hm", "content": "answer"}}]}),
        )
        .expect("events");
        let types: Vec<&str> = out.iter().map(|e| e["type"].as_str().unwrap()).collect();
        // message_start, thinking start, thinking delta, text start (which
        // stops the thinking block first), text delta.
        assert_eq!(
            types,
            [
                "message_start",
                "content_block_start",
                "content_block_delta",
                "content_block_stop",
                "content_block_start",
                "content_block_delta"
            ]
        );
        assert_eq!(out[1]["content_block"]["type"], json!("thinking"));
        assert_eq!(out[3]["index"], json!(0));
        assert_eq!(out[4]["content_block"]["type"], json!("text"));
        assert_eq!(out[4]["index"], json!(1));
    }

    #[test]
    fn a_repeated_text_chunk_reuses_one_block() {
        let mut state = KiroToClaudeState::new();
        step(
            &mut state,
            json!({"choices": [{"delta": {"content": "a"}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"content": "b"}}]}),
        )
        .expect("events");
        // No second `content_block_start`.
        assert!(out
            .iter()
            .all(|e| e["type"] != json!("content_block_start")));
        assert_eq!(out[0]["index"], json!(0));
    }

    #[test]
    fn a_tool_call_opens_a_block_and_buffers_its_arguments_until_finish() {
        let mut state = KiroToClaudeState::new();
        let opened = step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "t1", "function": {"name": "read", "arguments": "{\"p\":"}},
            ]}}]}),
        )
        .expect("events");
        let start = opened
            .iter()
            .find(|e| e["type"] == json!("content_block_start"))
            .expect("start");
        assert_eq!(start["content_block"]["type"], json!("tool_use"));
        assert_eq!(start["content_block"]["input"], json!({}));
        // Arguments are buffered, not emitted yet.
        assert!(!opened
            .iter()
            .any(|e| e["type"] == json!("content_block_delta")));

        step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"arguments": "1}"}},
            ]}}]}),
        );
        let final_events = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        )
        .expect("events");
        let delta_event = final_events
            .iter()
            .find(|e| e["delta"]["type"] == json!("input_json_delta"))
            .expect("input delta");
        assert_eq!(delta_event["delta"]["partial_json"], json!("{\"p\":1}"));
        assert_eq!(delta_event["index"], start["index"]);
    }

    #[test]
    fn arguments_with_no_open_call_are_dropped() {
        let mut state = KiroToClaudeState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 2, "function": {"arguments": "no id"}},
            ]}}]}),
        )
        .expect("events");
        // Only the message_start: no block was opened, so nothing was buffered.
        assert_eq!(out.len(), 1);
        assert!(state.tool_arg_buffers.is_empty());
    }

    #[test]
    fn finish_closes_every_tool_block_in_insertion_order() {
        let mut state = KiroToClaudeState::new();
        step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 1, "id": "b", "function": {"name": "two", "arguments": "{}"}},
                {"index": 0, "id": "a", "function": {"name": "one", "arguments": ""}},
            ]}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
        )
        .expect("events");
        let stops: Vec<i64> = out
            .iter()
            .filter(|e| e["type"] == json!("content_block_stop"))
            .map(|e| e["index"].as_i64().unwrap())
            .collect();
        // Block indices follow arrival order (b opened block 0, a block 1), and
        // stops follow the map's insertion order.
        assert_eq!(stops, [0, 1]);
    }

    #[test]
    fn the_finish_maps_reason_and_carries_usage() {
        let mut state = KiroToClaudeState::new();
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {}, "finish_reason": "length"}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2}}),
        )
        .expect("events");
        let delta = out
            .iter()
            .find(|e| e["type"] == json!("message_delta"))
            .expect("message_delta");
        assert_eq!(delta["delta"]["stop_reason"], json!("max_tokens"));
        assert_eq!(
            delta["usage"],
            json!({"input_tokens": 1, "output_tokens": 2})
        );
        assert_eq!(out.last().unwrap()["type"], json!("message_stop"));
    }

    #[test]
    fn an_unknown_finish_reason_is_end_turn() {
        for reason in ["weird", "content_filter"] {
            let mut state = KiroToClaudeState::new();
            let out = step(
                &mut state,
                json!({"choices": [{"delta": {}, "finish_reason": reason}]}),
            )
            .expect("events");
            let delta = out
                .iter()
                .find(|e| e["type"] == json!("message_delta"))
                .expect("message_delta");
            assert_eq!(delta["delta"]["stop_reason"], json!("end_turn"), "{reason}");
        }
        assert_eq!(convert_finish_reason(None), "end_turn");
    }

    #[test]
    fn cloaked_tool_names_are_restored_on_start() {
        let mut state = KiroToClaudeState::new();
        state.tool_name_map = Some(vec![("read_ide".into(), "read".into())]);
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "id": "t1", "function": {"name": "read_ide"}},
            ]}}]}),
        )
        .expect("events");
        let start = out
            .iter()
            .find(|e| e["type"] == json!("content_block_start"))
            .expect("start");
        assert_eq!(start["content_block"]["name"], json!("read"));
    }

    #[test]
    fn non_streaming_wraps_content_tools_and_usage() {
        let out = kiro_to_claude_non_streaming(
            &json!({"model": "kiro-x", "choices": [{"message": {
                "content": "text",
                "tool_calls": [
                    {"id": "t1", "function": {"name": "read", "arguments": "{\"p\":1}"}},
                    {"function": {"name": "two", "arguments": "not json"}},
                    {"id": "t3", "function": {"name": "three"}},
                ]},
            "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 2}}}),
            NOW,
        );
        assert_eq!(out["id"], json!(format!("msg_{NOW}")));
        assert_eq!(out["model"], json!("kiro-x"));
        assert_eq!(out["stop_reason"], json!("tool_use"));
        assert_eq!(out["content"][0], json!({"type": "text", "text": "text"}));
        assert_eq!(out["content"][1]["input"], json!({"p": 1}));
        // A parse error becomes `{}`.
        assert_eq!(out["content"][2]["input"], json!({}));
        // A missing id falls back to the clock.
        assert_eq!(out["content"][2]["id"], json!(format!("toolu_{NOW}")));
        // A missing arguments key is `{}`.
        assert_eq!(out["content"][3]["input"], json!({}));
        assert_eq!(out["usage"]["cache_read_input_tokens"], json!(2));
    }

    #[test]
    fn non_streaming_with_no_choices_is_still_a_message() {
        let out = kiro_to_claude_non_streaming(&json!({}), NOW);
        assert_eq!(out["content"], json!([]));
        assert_eq!(out["model"], json!("kiro"));
        assert_eq!(out["stop_reason"], json!("end_turn"));
        assert_eq!(out["usage"], json!({"input_tokens": 0, "output_tokens": 0}));
    }
}
