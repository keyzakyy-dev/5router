//! Port of `open-sse/translator/response/openai-to-claude.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToClaudeResponse(chunk, state)` | [`openai_to_claude_response`] |
//!
//! Stateful in the source only through `Date.now()` (the `msg_…` fallback id)
//! and the per-stream bookkeeping object. Both are injected here: `now_ms` for
//! the clock, [`ClaudeStreamState`] for the maps.
//!
//! # Differences that are deliberate
//!
//! * Tool args are **buffered**, not streamed: the source accumulates every
//!   `function.arguments` fragment and emits one sanitized `input_json_delta` at
//!   finish. Reproduced because the sanitizer rewrites `Read`'s `limit`/`offset`
//!   and a partial JSON string would be unparseable.
//! * `state.toolCalls` keeps JS `Map` insertion order, so the finish-time block
//!   stops come out in the order the blocks were opened.
//! * An id-less `tool_calls` entry still buffers args for its index, but only
//!   when a block was already opened for that index (source: `if (toolInfo)`).

use finish_reason_core::from_openai_finish;
use js_number_core::{js_json_stringify, js_string};
use schema_translator::concerns::gemini_format::extract_text_content;
use schema_translator::concerns::reasoning::extract_reasoning_text;
use schema_translator::{CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_THINKING, CLAUDE_BLOCK_TOOL_USE};
use schema_translator::{MODEL_FALLBACK, ROLE_ASSISTANT};
use serde_json::{json, Map, Value};

/// Legacy OAuth tool-name prefix the response side strips defensively.
const CLAUDE_OAUTH_TOOL_PREFIX: &str = "proxy_";

/// One tool-use block being accumulated.
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeToolCall {
    pub id: Value,
    pub name: String,
    pub block_index: i64,
}

/// `state` for one OpenAI → Claude response stream.
#[derive(Debug, Default, Clone)]
pub struct ClaudeStreamState {
    pub message_start_sent: bool,
    pub message_id: Option<Value>,
    pub model: Option<Value>,
    pub next_block_index: i64,
    pub usage: Option<Map<String, Value>>,
    pub thinking_block_started: bool,
    pub thinking_block_index: i64,
    pub text_block_started: bool,
    pub text_block_index: i64,
    /// Set by `stopTextBlock` so a second stop for the same block is a no-op.
    pub text_block_closed: bool,
    /// `state.toolCalls`, keyed by the OpenAI `tool_calls[i].index`.
    pub tool_calls: Vec<(i64, ClaudeToolCall)>,
    /// `state.toolArgBuffers`, same key.
    pub tool_arg_buffers: Vec<(i64, String)>,
    pub finish_reason: Option<Value>,
}

impl ClaudeStreamState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `openaiToClaudeResponse(chunk, state)`.
pub fn openai_to_claude_response(
    chunk: &Value,
    state: &mut ClaudeStreamState,
    now_ms: i64,
) -> Option<Vec<Value>> {
    if !js_truthy(chunk) {
        return None;
    }
    let choice = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .filter(|v| js_truthy(v))?;

    let mut results: Vec<Value> = Vec::new();
    let delta = choice.get("delta");

    track_usage(chunk.get("usage"), state);

    if !state.message_start_sent {
        state.message_start_sent = true;
        state.message_id = Some(message_id(chunk, now_ms));
        state.model = Some(
            chunk
                .get("model")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(MODEL_FALLBACK)),
        );
        state.next_block_index = 0;
        results.push(json!({
            "type": "message_start",
            "message": {
                "id": state.message_id.clone().unwrap_or(Value::Null),
                "type": "message",
                "role": ROLE_ASSISTANT,
                "model": state.model.clone().unwrap_or(Value::Null),
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": { "input_tokens": 0, "output_tokens": 0 },
            },
        }));
    }

    // Reasoning across vendor shapes — GLM/DeepSeek/Qwen/MiniMax/etc.
    let reasoning = extract_reasoning_text(delta.unwrap_or(&Value::Null));
    if !reasoning.is_empty() {
        stop_text_block(state, &mut results);

        if !state.thinking_block_started {
            state.thinking_block_index = state.next_block_index;
            state.next_block_index += 1;
            state.thinking_block_started = true;
            results.push(json!({
                "type": "content_block_start",
                "index": state.thinking_block_index,
                "content_block": { "type": CLAUDE_BLOCK_THINKING, "thinking": "" },
            }));
        }

        results.push(json!({
            "type": "content_block_delta",
            "index": state.thinking_block_index,
            "delta": { "type": "thinking_delta", "thinking": reasoning },
        }));
    }

    // Regular content.
    let text = extract_text_content(
        delta.and_then(|d| d.get("content")).unwrap_or(&Value::Null),
        "",
    );
    if !text.is_empty() {
        stop_thinking_block(state, &mut results);

        if !state.text_block_started {
            state.text_block_index = state.next_block_index;
            state.next_block_index += 1;
            state.text_block_started = true;
            state.text_block_closed = false;
            results.push(json!({
                "type": "content_block_start",
                "index": state.text_block_index,
                "content_block": { "type": CLAUDE_BLOCK_TEXT, "text": "" },
            }));
        }

        results.push(json!({
            "type": "content_block_delta",
            "index": state.text_block_index,
            "delta": { "type": "text_delta", "text": text },
        }));
    }

    // Tool calls.
    if let Some(calls) = delta
        .and_then(|d| d.get("tool_calls"))
        .and_then(Value::as_array)
    {
        for tc in calls {
            // `tc.index ?? 0` — `preserve_order` keeps the JSON number.
            let idx = tc
                .get("index")
                .filter(|v| js_truthy(v))
                .and_then(js_integer)
                .unwrap_or(0);

            // GLM/fireworks repeats id+null-name on every arg chunk: open once.
            let id = tc.get("id").filter(|v| js_truthy(v));
            if let Some(id) = id {
                if !state.tool_calls.iter().any(|(k, _)| *k == idx) {
                    stop_thinking_block(state, &mut results);
                    stop_text_block(state, &mut results);

                    let block_index = state.next_block_index;
                    state.next_block_index += 1;
                    let mut name = tc
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .filter(|v| js_truthy(v))
                        .map(js_string)
                        .unwrap_or_default();
                    state.tool_calls.push((
                        idx,
                        ClaudeToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            block_index,
                        },
                    ));

                    name = strip_tool_prefix(&name).to_string();

                    results.push(json!({
                        "type": "content_block_start",
                        "index": block_index,
                        "content_block": {
                            "type": CLAUDE_BLOCK_TOOL_USE,
                            "id": id,
                            "name": name,
                            "input": {},
                        },
                    }));
                }
            }

            if let Some(arguments) = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .filter(|v| js_truthy(v))
            {
                if let Some(tool) = state.tool_calls.iter().find(|(k, _)| *k == idx) {
                    let fragment = js_string(arguments);
                    let name = tool.1.name.clone();
                    match state.tool_arg_buffers.iter_mut().find(|(k, _)| *k == idx) {
                        Some((_, buf)) => buf.push_str(&fragment),
                        None => state.tool_arg_buffers.push((idx, fragment)),
                    }
                    let _ = name;
                }
            }
        }
    }

    // Finish.
    if let Some(finish) = choice.get("finish_reason").filter(|v| js_truthy(v)) {
        stop_thinking_block(state, &mut results);
        stop_text_block(state, &mut results);

        for (idx, tool) in state.tool_calls.iter() {
            let buffered = state
                .tool_arg_buffers
                .iter()
                .find(|(k, _)| k == idx)
                .map(|(_, b)| b.clone());
            if let Some(buffered) = buffered.filter(|b| !b.is_empty()) {
                let sanitized = sanitize_tool_args(&tool.name, &buffered);
                results.push(json!({
                    "type": "content_block_delta",
                    "index": tool.block_index,
                    "delta": { "type": "input_json_delta", "partial_json": sanitized },
                }));
            }
            results.push(json!({
                "type": "content_block_stop",
                "index": tool.block_index,
            }));
        }

        state.finish_reason = Some(finish.clone());

        results.push(json!({
            "type": "message_delta",
            "delta": { "stop_reason": stop_reason(finish.clone()) },
            "usage": state
                .usage
                .as_ref()
                .map(|u| Value::Object(u.clone()))
                .unwrap_or_else(|| json!({ "input_tokens": 0, "output_tokens": 0 })),
        }));
        results.push(json!({ "type": "message_stop" }));
    }

    if results.is_empty() {
        None
    } else {
        Some(results)
    }
}

/// `chunk.id?.replace("chatcmpl-", "") || \`msg_${Date.now()}\`` plus the
/// extend-fields fallback when the first result is too short to be a real id.
fn message_id(chunk: &Value, now_ms: i64) -> Value {
    let fallback = || json!(format!("msg_{now_ms}"));
    let stripped = chunk
        .get("id")
        .and_then(Value::as_str)
        .map(|id| id.replacen("chatcmpl-", "", 1));
    let mut id = stripped
        .filter(|s| !s.is_empty())
        .map(Value::String)
        .unwrap_or_else(fallback);

    let short = match id.as_str() {
        Some(s) => s == "chat" || s.chars().count() < 8,
        None => false,
    };
    if short {
        let extend = chunk.get("extend_fields");
        id = extend
            .and_then(|e| e.get("requestId"))
            .filter(|v| js_truthy(v))
            .or_else(|| {
                extend
                    .and_then(|e| e.get("traceId"))
                    .filter(|v| js_truthy(v))
            })
            .cloned()
            .unwrap_or_else(fallback);
    }
    id
}

/// Track OpenAI usage; cache keys are only written when non-zero.
fn track_usage(usage: Option<&Value>, state: &mut ClaudeStreamState) {
    let Some(usage @ Value::Object(_)) = usage else {
        return;
    };
    let prompt = number_field(usage.get("prompt_tokens"));
    let output = number_field(usage.get("completion_tokens"));

    let details = usage.get("prompt_tokens_details");
    let cache_read = number_field(details.and_then(|d| d.get("cached_tokens")));
    let cache_create = number_field(details.and_then(|d| d.get("cache_creation_tokens")));

    let mut map = Map::new();
    map.insert(
        "input_tokens".into(),
        js_number_value(prompt - cache_read - cache_create),
    );
    map.insert("output_tokens".into(), js_number_value(output));
    if cache_read > 0.0 {
        map.insert(
            "cache_read_input_tokens".into(),
            js_number_value(cache_read),
        );
    }
    if cache_create > 0.0 {
        map.insert(
            "cache_creation_input_tokens".into(),
            js_number_value(cache_create),
        );
    }
    state.usage = Some(map);
}

fn stop_thinking_block(state: &mut ClaudeStreamState, results: &mut Vec<Value>) {
    if !state.thinking_block_started {
        return;
    }
    results.push(json!({
        "type": "content_block_stop",
        "index": state.thinking_block_index,
    }));
    state.thinking_block_started = false;
}

fn stop_text_block(state: &mut ClaudeStreamState, results: &mut Vec<Value>) {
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

fn strip_tool_prefix(name: &str) -> &str {
    name.strip_prefix(CLAUDE_OAUTH_TOOL_PREFIX).unwrap_or(name)
}

/// `fromOpenAIFinish(reason, "claude")` — its claude branch never returns
/// undefined.
fn stop_reason(reason: Value) -> Value {
    from_openai_finish(Some(&reason), &json!("claude")).unwrap_or(Value::Null)
}

/// `sanitizeToolArgs(toolName, argsJson)` — re-serialized on success, the raw
/// string on any parse error.
fn sanitize_tool_args(tool_name: &str, args_json: &str) -> String {
    let Ok(parsed) = serde_json::from_str::<Value>(args_json) else {
        return args_json.to_string();
    };
    if !parsed.is_object() {
        // `JSON.parse` succeeded but the source mutates `args.read`/`args.limit`
        // on a non-object — primitives and null are left alone by the guards,
        // and `JSON.stringify` still round-trips them.
        return js_json_stringify(&parsed);
    }
    let mut args = parsed;
    if strip_tool_prefix(tool_name) == "Read" {
        sanitize_read_args(&mut args);
    }
    js_json_stringify(&args)
}

/// `sanitizeReadArgs(args)` — coerce numeric strings, clamp, drop bad `pages`.
fn sanitize_read_args(args: &mut Value) {
    let Some(obj) = args.as_object_mut() else {
        return;
    };

    if let Some(Value::String(s)) = obj.get("limit").cloned() {
        if is_digits(&s) {
            obj.insert("limit".into(), json!(s.parse::<f64>().unwrap_or(0.0)));
        }
    }
    if let Some(Value::String(s)) = obj.get("offset").cloned() {
        if is_signed_digits(&s) {
            obj.insert("offset".into(), json!(s.parse::<f64>().unwrap_or(0.0)));
        }
    }

    if let Some(Value::Number(n)) = obj.get("limit").cloned() {
        let limit = n.as_f64().unwrap_or(0.0);
        if limit > 2000.0 {
            obj.insert("limit".into(), json!(2000));
        }
        if limit < 1.0 {
            obj.remove("limit");
        }
    }
    if let Some(Value::Number(n)) = obj.get("offset").cloned() {
        if n.as_f64().unwrap_or(0.0) < 0.0 {
            obj.insert("offset".into(), json!(0));
        }
    }

    if obj.contains_key("pages") {
        let file_path = obj.get("file_path").cloned().unwrap_or(Value::Null);
        let pages = obj.get("pages").cloned().unwrap_or(Value::Null);
        if !is_valid_pdf_pages_arg(&file_path, &pages) {
            obj.remove("pages");
        }
    }
}

/// `isValidPdfPagesArg(filePath, pages)`.
fn is_valid_pdf_pages_arg(file_path: &Value, pages: &Value) -> bool {
    let (Some(path), Value::String(pages)) = (file_path.as_str(), pages) else {
        return false;
    };
    path.to_lowercase().ends_with(".pdf") && is_page_range(pages)
}

/// `/^\d+(?:-\d+)?$/`
fn is_page_range(s: &str) -> bool {
    match s.split_once('-') {
        Some((a, b)) => is_digits(a) && is_digits(b),
        None => is_digits(s),
    }
}

/// `/^\d+$/` — `[0-9]`, not `\d` (which would also match other scripts).
fn is_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `/^-?\d+$/`
fn is_signed_digits(s: &str) -> bool {
    match s.strip_prefix('-') {
        Some(rest) => is_digits(rest),
        None => is_digits(s),
    }
}

/// `typeof v === "number" ? v : 0`
fn number_field(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// A JS number with serde's int/float distinction erased: JS prints `7`, never
/// `7.0`, so an integral value must become a JSON integer.
fn js_number_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15 {
        Value::Number(serde_json::Number::from(n as i64))
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// An integer JSON number, for an array index.
fn js_integer(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        _ => None,
    }
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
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

    const NOW: i64 = 1_700_000_000_000;

    fn step(state: &mut ClaudeStreamState, chunk: Value) -> Option<Vec<Value>> {
        openai_to_claude_response(&chunk, state, NOW)
    }

    fn types(out: &[Value]) -> Vec<&str> {
        out.iter()
            .map(|v| v.get("type").and_then(Value::as_str).unwrap_or(""))
            .collect()
    }

    #[test]
    fn a_chunk_without_choices_emits_nothing_and_leaves_state_untouched() {
        let mut state = ClaudeStreamState::new();
        assert_eq!(step(&mut state, json!(null)), None);
        assert_eq!(step(&mut state, json!({})), None);
        assert_eq!(step(&mut state, json!({"choices": []})), None);
        assert!(!state.message_start_sent);
    }

    #[test]
    fn the_first_chunk_opens_message_start_with_a_stripped_id() {
        let mut state = ClaudeStreamState::new();
        let out = step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "model": "gpt-x", "choices": [{"delta": {}}]}),
        )
        .expect("chunk");
        assert_eq!(types(&out), vec!["message_start"]);
        let msg = &out[0]["message"];
        assert_eq!(msg["id"], json!("abc12345"));
        assert_eq!(msg["model"], json!("gpt-x"));
        assert_eq!(msg["role"], json!("assistant"));
        assert_eq!(msg["usage"], json!({"input_tokens": 0, "output_tokens": 0}));
        assert_eq!(state.next_block_index, 0);
    }

    #[test]
    fn a_short_or_missing_id_falls_back_to_extend_fields_then_the_clock() {
        let mut state = ClaudeStreamState::new();
        let out = step(
            &mut state,
            json!({"id": "chat", "extend_fields": {"traceId": "trace-1"},
                "choices": [{"delta": {}}]}),
        )
        .expect("chunk");
        assert_eq!(out[0]["message"]["id"], json!("trace-1"));

        let mut state = ClaudeStreamState::new();
        let out = step(&mut state, json!({"choices": [{"delta": {}}]})).expect("chunk");
        assert_eq!(out[0]["message"]["id"], json!(format!("msg_{NOW}")));
        assert_eq!(out[0]["message"]["model"], json!("unknown"));
    }

    #[test]
    fn reasoning_opens_a_thinking_block_and_content_closes_it() {
        let mut state = ClaudeStreamState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "choices": [{"delta": {}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"reasoning_content": "hm"}}]}),
        )
        .expect("chunk");
        assert_eq!(
            types(&out),
            vec!["content_block_start", "content_block_delta"]
        );
        assert_eq!(out[0]["index"], json!(0));
        assert_eq!(
            out[0]["content_block"],
            json!({"type": "thinking", "thinking": ""})
        );
        assert_eq!(
            out[1]["delta"],
            json!({"type": "thinking_delta", "thinking": "hm"})
        );

        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"content": "hi"}}]}),
        )
        .expect("chunk");
        assert_eq!(
            types(&out),
            vec![
                "content_block_stop",
                "content_block_start",
                "content_block_delta"
            ]
        );
        assert_eq!(out[0]["index"], json!(0)); // thinking block closed
        assert_eq!(out[1]["index"], json!(1)); // text block opened
        assert!(!state.thinking_block_started);
    }

    #[test]
    fn tool_args_are_buffered_and_emitted_sanitized_at_finish() {
        let mut state = ClaudeStreamState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "choices": [{"delta": {}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1",
                "function": {"name": "proxy_Read", "arguments": "{\"limit\":\"5000\",\"offset\":\"-2\",\"pages\":\"3\"}"}
            }]}}]}),
        )
        .expect("chunk");
        assert_eq!(types(&out), vec!["content_block_start"]);
        assert_eq!(out[0]["content_block"]["name"], json!("Read"));
        assert_eq!(state.tool_arg_buffers.len(), 1);

        // A fragment with no id is appended to the same buffer.
        let out = step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0, "function": {"arguments": "\"x\"}"}
            }]}}]}),
        );
        assert_eq!(out, None);
        assert_eq!(
            state.tool_arg_buffers[0].1,
            "{\"limit\":\"5000\",\"offset\":\"-2\",\"pages\":\"3\"}\"x\"}"
        );
    }

    #[test]
    fn a_repeated_id_does_not_open_a_second_block() {
        let mut state = ClaudeStreamState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "choices": [{"delta": {}}]}),
        );
        for _ in 0..2 {
            let out = step(
                &mut state,
                json!({"choices": [{"delta": {"tool_calls": [{
                    "index": 0, "id": "call_1", "function": {"name": "f", "arguments": "{}"}
                }]}}]}),
            );
            if let Some(out) = out {
                assert_eq!(types(&out), vec!["content_block_start"]);
            }
        }
        assert_eq!(state.tool_calls.len(), 1);
        assert_eq!(state.next_block_index, 1);
    }

    #[test]
    fn finish_closes_blocks_emits_sanitized_args_and_usage() {
        let mut state = ClaudeStreamState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "model": "m", "choices": [{"delta": {}}]}),
        );
        step(
            &mut state,
            json!({"choices": [{"delta": {"tool_calls": [{
                "index": 0, "id": "call_1",
                "function": {"name": "Read", "arguments": "{\"limit\":\"9999\"}"}
            }]}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"finish_reason": "tool_calls", "delta": {}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 4,
                    "prompt_tokens_details": {"cached_tokens": 3}}}),
        )
        .expect("chunk");
        assert_eq!(
            types(&out),
            vec![
                "content_block_delta",
                "content_block_stop",
                "message_delta",
                "message_stop"
            ]
        );
        // limit clamps to 2000 and stays a number.
        assert_eq!(
            out[0]["delta"],
            json!({"type": "input_json_delta", "partial_json": "{\"limit\":2000}"})
        );
        assert_eq!(out[2]["delta"], json!({"stop_reason": "tool_use"}));
        // input = prompt - cached - cache_creation
        assert_eq!(
            out[2]["usage"],
            json!({"input_tokens": 7, "output_tokens": 4, "cache_read_input_tokens": 3})
        );
        assert_eq!(state.finish_reason, Some(json!("tool_calls")));
    }

    #[test]
    fn finish_without_usage_reports_zeros() {
        let mut state = ClaudeStreamState::new();
        step(
            &mut state,
            json!({"id": "chatcmpl-abc12345", "choices": [{"delta": {"content": "x"}}]}),
        );
        let out = step(
            &mut state,
            json!({"choices": [{"finish_reason": "stop", "delta": {}}]}),
        )
        .expect("chunk");
        // stop_thinking_block is a no-op, stop_text_block closes the text block,
        // then message_delta + message_stop.
        assert_eq!(
            types(&out),
            vec!["content_block_stop", "message_delta", "message_stop"]
        );
        assert_eq!(
            out[1]["usage"],
            json!({"input_tokens": 0, "output_tokens": 0})
        );
        assert_eq!(out[1]["delta"], json!({"stop_reason": "end_turn"}));
    }

    #[test]
    fn sanitize_read_args_matches_the_source_rules() {
        let one = |s: &str| sanitize_tool_args("Read", s);
        // numeric strings are coerced, then clamped / erased — `"0"` parses to 0
        // and `limit < 1` deletes it
        assert_eq!(one(r#"{"limit":"0"}"#), "{}");
        assert_eq!(one(r#"{"limit":"5"}"#), r#"{"limit":5}"#);
        assert_eq!(one(r#"{"offset":"-3"}"#), r#"{"offset":0}"#);
        assert_eq!(one(r#"{"offset":"-3.5"}"#), r#"{"offset":"-3.5"}"#);
        assert_eq!(one(r#"{"offset":-1}"#), r#"{"offset":0}"#);
        // pages: valid only for a .pdf path with a \d+(-\d+)? string
        assert_eq!(
            one(r#"{"file_path":"a.PDF","pages":"1-2"}"#),
            r#"{"file_path":"a.PDF","pages":"1-2"}"#
        );
        assert_eq!(
            one(r#"{"file_path":"a.pdf","pages":"1-"}"#),
            r#"{"file_path":"a.pdf"}"#
        );
        assert_eq!(one(r#"{"pages":"1"}"#), r#"{}"#);
        // an unparseable body comes back verbatim
        assert_eq!(one("{not json"), "{not json");
        // non-Read tools keep their args (number formatting still JS's)
        assert_eq!(sanitize_tool_args("Other", r#"{"a":1.0}"#), r#"{"a":1}"#);
    }
}
