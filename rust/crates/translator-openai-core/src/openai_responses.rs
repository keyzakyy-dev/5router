//! Port of `open-sse/translator/response/openai-responses.js` (ADR-067).
//!
//! Two directions in one module because they share the state shape and the
//! item constants:
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToOpenAIResponsesResponse(chunk, state)` | [`openai_to_openai_responses_response`] |
//! | `openaiResponsesToOpenAIResponse(chunk, state)` | [`openai_responses_to_openai_response`] |
//!
//! The first is **event-shaped**: it returns `{ event, data }` records whose
//! `data.sequence_number` is a running counter seeded from `state.seq`. The
//! second returns one chat chunk or `null`.
//!
//! ## State
//!
//! `initState(FORMATS.OPENAI_RESPONSES)` in `translator/index.js` seeds the
//! state, and the source also accepts a caller-built object (`stream.js`),
//! treating every field as optional. [`ResponsesState`] mirrors that: every
//! field is `Option`/`Default`, and the lazy `??=` initialisations happen where
//! the source does them.
//!
//! The `msgItemAdded`/`funcCallIds` style objects are keyed by
//! `output_index`, and the source iterates them with `for (const i in obj)` —
//! **string** keys in insertion order for integer-like keys. Rust keeps insertion
//! order in a `Vec`; integer keys sort identically either way.
//!
//! ## What is deliberately not simplified
//!
//! - `state.seq` is pre-incremented per emitted event, in emission order.
//! - `state.responseId` defaults to `resp_{now}` and is only replaced when
//!   `chunk.id` is truthy.
//! - `flushEvents` runs when the caller passes a falsy chunk (end of stream), so
//!   the same function answers "no chunk yet" and "stream over".
//! - The `completionPending` rule: completion waits for usage only on the direct
//!   `openai:openai-responses` route.

use js_number_core::js_json_stringify;
use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::reasoning::{extract_reasoning_text, reasoning_delta};
use schema_translator::defaults::MODEL_FALLBACK;
use schema_translator::roles::ROLE_ASSISTANT;
use serde_json::{json, Map, Value};
use tool_call_core::fallback_tool_call_id;
use usage_core::build_usage;

const RESPONSES_ITEM_MESSAGE: &str = "message";
const RESPONSES_ITEM_FUNCTION_CALL: &str = "function_call";
const RESPONSES_ITEM_CUSTOM_TOOL_CALL: &str = "custom_tool_call";
const RESPONSES_ITEM_REASONING: &str = "reasoning";
const RESPONSES_ITEM_OUTPUT_TEXT: &str = "output_text";
const RESPONSES_ITEM_SUMMARY_TEXT: &str = "summary_text";
const OPENAI_BLOCK_FUNCTION: &str = "function";
const OPENAI_FINISH_STOP: &str = "stop";
const OPENAI_FINISH_TOOL_CALLS: &str = "tool_calls";
/// `FORMATS.OPENAI` — the direct-route target that makes `flushEvents` reachable.
const FORMAT_OPENAI: &str = "openai";

/// One `{ event, data }` record.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponsesEvent {
    pub event: String,
    pub data: Value,
}

/// Per-stream state, with the source's field names.
#[derive(Debug, Default, Clone)]
pub struct ResponsesState {
    /// `state.seq` — pre-incremented per emitted event.
    pub seq: i64,
    pub response_id: Option<String>,
    pub created: Option<Value>,
    pub started: bool,

    /// `msgItemAdded` / `msgContentAdded` / `msgItemDone` — keyed by output index.
    pub msg_item_added: Vec<i64>,
    pub msg_content_added: Vec<i64>,
    pub msg_item_done: Vec<i64>,
    pub msg_text_buf: Vec<(i64, String)>,

    pub reasoning_id: Option<String>,
    pub reasoning_index: Option<i64>,
    pub reasoning_buf: String,
    pub reasoning_part_added: bool,
    pub reasoning_done: bool,
    pub in_thinking: bool,

    pub func_args_buf: Vec<(i64, String)>,
    pub func_names: Vec<(i64, String)>,
    pub func_call_ids: Vec<(i64, Value)>,
    pub func_item_added: Vec<i64>,
    pub func_args_done: Vec<i64>,
    pub func_item_done: Vec<i64>,

    pub custom_tool_names: Vec<String>,
    /// Chat Completions usage for `response.completed` (never `state.usage`).
    pub responses_usage: Option<Value>,
    pub completion_pending: bool,
    pub completed_sent: bool,
    /// `completedOutputItems` — lazily created, keyed by output index.
    pub completed_output_items: Vec<(i64, Value)>,

    // --- fields the second direction owns ---
    pub chat_id: Option<String>,
    pub model: Option<Value>,
    pub tool_call_index: i64,
    pub current_tool_call_id: Option<Value>,
    pub resp_tool_chat_index: Vec<(String, i64)>,
    pub resp_tool_args_emitted: Vec<i64>,
    pub finish_reason_sent: bool,
    pub finish_reason: Option<Value>,
    pub usage: Option<Value>,
    pub error: Option<Value>,
    /// `state.targetFormat` — set by the caller, read by the completion rule.
    pub target_format: Option<String>,
}

impl ResponsesState {
    /// A state seeded the way `initState(FORMATS.OPENAI_RESPONSES)` seeds it.
    pub fn for_responses(now_ms: i64) -> Self {
        ResponsesState {
            response_id: Some(format!("resp_{now_ms}")),
            created: Some(Value::from(now_ms.div_euclid(1000))),
            reasoning_index: Some(-1),
            ..ResponsesState::default()
        }
    }

    /// `for (const i in obj)` key order — integer keys ascending, exactly what a
    /// JS object's own-property order gives.
    fn sorted(keys: &[i64]) -> Vec<i64> {
        let mut out = keys.to_vec();
        out.sort_unstable();
        out
    }

    fn map_get(entries: &[(i64, String)], key: i64) -> Option<&str> {
        entries
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.as_str())
    }

    fn map_set(entries: &mut Vec<(i64, String)>, key: i64, value: String) {
        match entries.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => entries.push((key, value)),
        }
    }

    fn ids_get(&self, key: i64) -> Option<&Value> {
        self.func_call_ids
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v)
    }

    fn ids_set(&mut self, key: i64, value: Value) {
        match self.func_call_ids.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.func_call_ids.push((key, value)),
        }
    }
}

/// `toResponsesUsage(usage)` — the Chat-Completions usage shape Responses clients
/// understand, or `None` when the counts are placeholders.
///
/// `find(Number.isInteger)` picks the **first** integer of the two candidates,
/// so `input_tokens: 0` wins over `prompt_tokens: 5` — reproduced.
fn to_responses_usage(usage: Option<&Value>) -> Option<Value> {
    let usage = usage.filter(|v| matches!(v, Value::Object(_)))?;
    let find_int = |a: Option<&Value>, b: Option<&Value>| -> Option<i64> {
        [a, b].into_iter().flatten().find_map(|v| {
            v.as_i64().or_else(|| {
                // `Number.isInteger` accepts a float with no fraction only via
                // `as_f64`; JSON integers arrive as i64.
                v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)
            })
        })
    };
    let input = find_int(usage.get("input_tokens"), usage.get("prompt_tokens"));
    let output = find_int(usage.get("output_tokens"), usage.get("completion_tokens"));
    let (input, output) = match (input, output) {
        (Some(i), Some(o)) if i + o > 0 => (i, o),
        _ => return None,
    };

    let mut out = Map::new();
    out.insert("input_tokens".into(), json!(input));
    out.insert("output_tokens".into(), json!(output));
    out.insert("total_tokens".into(), json!(input + output));

    let cached = find_int(
        usage
            .get("input_tokens_details")
            .and_then(|d| d.get("cached_tokens")),
        usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens")),
    );
    let reasoning = find_int(
        usage
            .get("output_tokens_details")
            .and_then(|d| d.get("reasoning_tokens")),
        usage
            .get("completion_tokens_details")
            .and_then(|d| d.get("reasoning_tokens")),
    );
    if let Some(cached) = cached {
        out.insert(
            "input_tokens_details".into(),
            json!({"cached_tokens": cached}),
        );
    }
    if let Some(reasoning) = reasoning {
        out.insert(
            "output_tokens_details".into(),
            json!({"reasoning_tokens": reasoning}),
        );
    }
    Some(Value::Object(out))
}

/// A closure-free emitter: `nextSeq` + `push({event, data})`.
struct Emitter<'a> {
    state: &'a mut ResponsesState,
    events: Vec<ResponsesEvent>,
}

impl<'a> Emitter<'a> {
    fn new(state: &'a mut ResponsesState) -> Self {
        Emitter {
            state,
            events: Vec::new(),
        }
    }

    /// `emit(eventType, data)` — assigns `sequence_number` first, then pushes.
    fn emit(&mut self, event_type: &str, mut data: Value) {
        self.state.seq += 1;
        if let Some(obj) = data.as_object_mut() {
            obj.insert("sequence_number".into(), json!(self.state.seq));
        }
        self.events.push(ResponsesEvent {
            event: event_type.to_string(),
            data,
        });
    }
}

/// `openaiToOpenAIResponsesResponse(chunk, state)`.
///
/// A falsy `chunk` is the flush signal (`flushEvents`).
pub fn openai_to_openai_responses_response(
    chunk: Option<&Value>,
    state: &mut ResponsesState,
) -> Vec<ResponsesEvent> {
    let Some(chunk) = chunk.filter(|v| js_truthy(v)) else {
        return flush_events(state);
    };

    // Usage is captured **before** the choices guard: OpenAI may send it on a
    // trailer whose `choices` array is empty.
    if let Some(usage) = to_responses_usage(chunk.get("usage")) {
        state.responses_usage = Some(usage);
    }

    let choices_len = chunk
        .get("choices")
        .and_then(Value::as_array)
        .map(|c| c.len())
        .unwrap_or(0);
    if choices_len == 0 {
        return if state.completion_pending && state.responses_usage.is_some() {
            flush_events(state)
        } else {
            Vec::new()
        };
    }

    let mut emitter = Emitter::new(state);

    let choice = chunk
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let idx = choice.get("index").and_then(Value::as_i64).unwrap_or(0);
    let delta = choice
        .get("delta")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));

    if !emitter.state.started {
        emitter.state.started = true;
        if let Some(id) = chunk.get("id").filter(|v| js_truthy(v)) {
            // `resp_${chunk.id}` — `String()` of whatever the id is.
            emitter.state.response_id = Some(format!("resp_{}", js_number_core::js_string(id)));
        }

        let response_id = emitter.state.response_id.clone().unwrap_or_default();
        let created = emitter.state.created.clone().unwrap_or(Value::Null);

        emitter.emit(
            "response.created",
            json!({
                "type": "response.created",
                "response": {
                    "id": response_id,
                    "object": "response",
                    "created_at": created,
                    "status": "in_progress",
                    "background": false,
                    "error": null,
                    "output": [],
                },
            }),
        );
        emitter.emit(
            "response.in_progress",
            json!({
                "type": "response.in_progress",
                "response": {
                    "id": response_id,
                    "object": "response",
                    "created_at": created,
                    "status": "in_progress",
                },
            }),
        );
    }

    // Reasoning, in any of the vendor shapes.
    let reasoning_text = extract_reasoning_text(&delta);
    if !reasoning_text.is_empty() {
        start_reasoning(&mut emitter, idx);
        emit_reasoning_delta(&mut emitter, &reasoning_text);
    }

    // Text content, including the inline ` thinking` markers.
    if let Some(content_value) = delta.get("content").filter(|v| js_truthy(v)) {
        let mut content = js_number_core::js_string(content_value);

        if content.contains("<think>") {
            emitter.state.in_thinking = true;
            content = content.replacen("<think>", "", 1);
            start_reasoning(&mut emitter, idx);
        }

        if content.contains("</think>") {
            let parts: Vec<&str> = content.split("</think>").collect();
            let think_part = parts.first().copied().unwrap_or("");
            let text_part = parts[1..].join("</think>");
            if !think_part.is_empty() {
                emit_reasoning_delta(&mut emitter, think_part);
            }
            close_reasoning(&mut emitter);
            emitter.state.in_thinking = false;
            content = text_part;
        }

        if emitter.state.in_thinking && !content.is_empty() {
            emit_reasoning_delta(&mut emitter, &content);
            return emitter.events;
        }

        if !content.is_empty() {
            // The answer started, so thinking is over.
            close_reasoning(&mut emitter);
            emit_text_content(&mut emitter, idx, &content);
        }
    }

    // Tool calls — an empty array is truthy in JS, so require a real call.
    if let Some(calls) = delta
        .get("tool_calls")
        .and_then(Value::as_array)
        .filter(|c| !c.is_empty())
    {
        close_reasoning(&mut emitter);
        close_message(&mut emitter, idx);
        for tc in calls {
            emit_tool_call(&mut emitter, tc);
        }
    }

    // finish_reason
    if choice.get("finish_reason").is_some_and(js_truthy) {
        for i in ResponsesState::sorted(&emitter.state.msg_item_added) {
            close_message(&mut emitter, i);
        }
        close_reasoning(&mut emitter);
        let call_ids: Vec<i64> = emitter
            .state
            .func_call_ids
            .iter()
            .map(|(k, _)| *k)
            .collect();
        for i in ResponsesState::sorted(&call_ids) {
            close_tool_call(&mut emitter, i);
        }
        // On the direct `openai:openai-responses` route the trailing usage chunk
        // arrives after this one, so completion waits for it. On a pivot the
        // terminal null chunk never reaches us and deferring would swallow it.
        let flush_reaches_us = emitter.state.target_format.as_deref() == Some(FORMAT_OPENAI);
        if emitter.state.responses_usage.is_some() || !flush_reaches_us {
            send_completed(&mut emitter);
        } else {
            emitter.state.completion_pending = true;
        }
    }

    emitter.events
}

/// `startReasoning(state, emit, idx)`.
fn start_reasoning(emitter: &mut Emitter<'_>, idx: i64) {
    if emitter.state.reasoning_id.is_some() {
        return;
    }
    let response_id = emitter.state.response_id.clone().unwrap_or_default();
    let reasoning_id = format!("rs_{response_id}_{idx}");
    emitter.state.reasoning_id = Some(reasoning_id.clone());
    emitter.state.reasoning_index = Some(idx);

    emitter.emit(
        "response.output_item.added",
        json!({
            "type": "response.output_item.added",
            "output_index": idx,
            "item": { "id": reasoning_id, "type": RESPONSES_ITEM_REASONING, "summary": [] },
        }),
    );
    emitter.emit(
        "response.reasoning_summary_part.added",
        json!({
            "type": "response.reasoning_summary_part.added",
            "item_id": reasoning_id,
            "output_index": idx,
            "summary_index": 0,
            "part": { "type": RESPONSES_ITEM_SUMMARY_TEXT, "text": "" },
        }),
    );
    emitter.state.reasoning_part_added = true;
}

/// `emitReasoningDelta(state, emit, text)`.
fn emit_reasoning_delta(emitter: &mut Emitter<'_>, text: &str) {
    if text.is_empty() {
        return;
    }
    emitter.state.reasoning_buf.push_str(text);
    let reasoning_id = emitter.state.reasoning_id.clone().unwrap_or_default();
    let reasoning_index = emitter.state.reasoning_index.unwrap_or(-1);
    emitter.emit(
        "response.reasoning_summary_text.delta",
        json!({
            "type": "response.reasoning_summary_text.delta",
            "item_id": reasoning_id,
            "output_index": reasoning_index,
            "summary_index": 0,
            "delta": text,
        }),
    );
}

/// `closeReasoning(state, emit)`.
fn close_reasoning(emitter: &mut Emitter<'_>) {
    if emitter.state.reasoning_id.is_none() || emitter.state.reasoning_done {
        return;
    }
    emitter.state.reasoning_done = true;
    let reasoning_id = emitter.state.reasoning_id.clone().unwrap_or_default();
    let reasoning_index = emitter.state.reasoning_index.unwrap_or(-1);
    let buf = emitter.state.reasoning_buf.clone();

    emitter.emit(
        "response.reasoning_summary_text.done",
        json!({
            "type": "response.reasoning_summary_text.done",
            "item_id": reasoning_id,
            "output_index": reasoning_index,
            "summary_index": 0,
            "text": buf,
        }),
    );
    emitter.emit(
        "response.reasoning_summary_part.done",
        json!({
            "type": "response.reasoning_summary_part.done",
            "item_id": reasoning_id,
            "output_index": reasoning_index,
            "summary_index": 0,
            "part": { "type": RESPONSES_ITEM_SUMMARY_TEXT, "text": buf },
        }),
    );

    let item = json!({
        "id": reasoning_id,
        "type": RESPONSES_ITEM_REASONING,
        "summary": [{ "type": RESPONSES_ITEM_SUMMARY_TEXT, "text": buf }],
    });
    emitter.emit(
        "response.output_item.done",
        json!({
            "type": "response.output_item.done",
            "output_index": reasoning_index,
            "item": item,
        }),
    );
    record_completed_output_item(emitter.state, reasoning_index, item);
}

/// `emitTextContent(state, emit, idx, content)`.
fn emit_text_content(emitter: &mut Emitter<'_>, idx: i64, content: &str) {
    let response_id = emitter.state.response_id.clone().unwrap_or_default();
    let msg_id = format!("msg_{response_id}_{idx}");

    if !emitter.state.msg_item_added.contains(&idx) {
        emitter.state.msg_item_added.push(idx);
        emitter.emit(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": idx,
                "item": {
                    "id": msg_id,
                    "type": RESPONSES_ITEM_MESSAGE,
                    "content": [],
                    "role": ROLE_ASSISTANT,
                },
            }),
        );
    }

    if !emitter.state.msg_content_added.contains(&idx) {
        emitter.state.msg_content_added.push(idx);
        emitter.emit(
            "response.content_part.added",
            json!({
                "type": "response.content_part.added",
                "item_id": msg_id,
                "output_index": idx,
                "content_index": 0,
                "part": {
                    "type": RESPONSES_ITEM_OUTPUT_TEXT,
                    "annotations": [],
                    "logprobs": [],
                    "text": "",
                },
            }),
        );
    }

    emitter.emit(
        "response.output_text.delta",
        json!({
            "type": "response.output_text.delta",
            "item_id": msg_id,
            "output_index": idx,
            "content_index": 0,
            "delta": content,
            "logprobs": [],
        }),
    );

    let existing = ResponsesState::map_get(&emitter.state.msg_text_buf, idx)
        .map(str::to_string)
        .unwrap_or_default();
    ResponsesState::map_set(
        &mut emitter.state.msg_text_buf,
        idx,
        format!("{existing}{content}"),
    );
}

/// `closeMessage(state, emit, idx)`.
fn close_message(emitter: &mut Emitter<'_>, idx: i64) {
    if !emitter.state.msg_item_added.contains(&idx) || emitter.state.msg_item_done.contains(&idx) {
        return;
    }
    emitter.state.msg_item_done.push(idx);
    let full_text = ResponsesState::map_get(&emitter.state.msg_text_buf, idx)
        .map(str::to_string)
        .unwrap_or_default();
    let response_id = emitter.state.response_id.clone().unwrap_or_default();
    let msg_id = format!("msg_{response_id}_{idx}");

    emitter.emit(
        "response.output_text.done",
        json!({
            "type": "response.output_text.done",
            "item_id": msg_id,
            "output_index": idx,
            "content_index": 0,
            "text": full_text,
            "logprobs": [],
        }),
    );
    emitter.emit(
        "response.content_part.done",
        json!({
            "type": "response.content_part.done",
            "item_id": msg_id,
            "output_index": idx,
            "content_index": 0,
            "part": {
                "type": RESPONSES_ITEM_OUTPUT_TEXT,
                "annotations": [],
                "logprobs": [],
                "text": full_text,
            },
        }),
    );

    let item = json!({
        "id": msg_id,
        "type": RESPONSES_ITEM_MESSAGE,
        "content": [{
            "type": RESPONSES_ITEM_OUTPUT_TEXT,
            "annotations": [],
            "logprobs": [],
            "text": full_text,
        }],
        "role": ROLE_ASSISTANT,
    });
    emitter.emit(
        "response.output_item.done",
        json!({
            "type": "response.output_item.done",
            "output_index": idx,
            "item": item,
        }),
    );
    record_completed_output_item(emitter.state, idx, item);
}

/// `isCustomTool(state, name)`.
fn is_custom_tool(state: &ResponsesState, name: Option<&str>) -> bool {
    name.is_some_and(|n| !n.is_empty() && state.custom_tool_names.iter().any(|c| c == n))
}

/// `extractCustomToolInput(argumentsText)`.
fn extract_custom_tool_input(arguments_text: &str) -> String {
    match serde_json::from_str::<Value>(arguments_text) {
        Ok(Value::Object(obj)) => match obj.get("input") {
            Some(Value::String(s)) => s.clone(),
            _ => arguments_text.to_string(),
        },
        _ => arguments_text.to_string(),
    }
}

/// `emitToolCall(state, emit, tc)`.
fn emit_tool_call(emitter: &mut Emitter<'_>, tc: &Value) {
    let tc_idx = tc
        .get("index")
        .filter(|v| !v.is_null())
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let new_call_id = tc.get("id").filter(|v| js_truthy(v)).cloned();
    let func_name = tc
        .get("function")
        .and_then(|f| f.get("name"))
        .filter(|v| js_truthy(v))
        .map(js_number_core::js_string);

    if let Some(name) = &func_name {
        ResponsesState::map_set(&mut emitter.state.func_names, tc_idx, name.clone());
    }
    if let Some(id) = &new_call_id {
        emitter.state.ids_set(tc_idx, id.clone());
    }

    // Both the id and the name must be known before announcing the item, or an
    // `exec` call could be irreversibly announced as `function_call`.
    let call_id = emitter.state.ids_get(tc_idx).cloned();
    let name = ResponsesState::map_get(&emitter.state.func_names, tc_idx)
        .map(str::to_string)
        .unwrap_or_default();
    if !emitter.state.func_item_added.contains(&tc_idx) && call_id.is_some() && !name.is_empty() {
        emitter.state.func_item_added.push(tc_idx);
        let call_id_str = call_id
            .as_ref()
            .map(js_number_core::js_string)
            .unwrap_or_default();
        let custom = is_custom_tool(emitter.state, Some(&name));
        let mut item = Map::new();
        item.insert(
            "id".into(),
            json!(format!(
                "{}_{}",
                if custom { "ctc" } else { "fc" },
                call_id_str
            )),
        );
        item.insert(
            "type".into(),
            json!(if custom {
                RESPONSES_ITEM_CUSTOM_TOOL_CALL
            } else {
                RESPONSES_ITEM_FUNCTION_CALL
            }),
        );
        if custom {
            item.insert("input".into(), json!(""));
        } else {
            item.insert("arguments".into(), json!(""));
        }
        item.insert("call_id".into(), call_id.clone().unwrap_or(Value::Null));
        item.insert("name".into(), json!(name));
        emitter.emit(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": tc_idx,
                "item": Value::Object(item),
            }),
        );
    }

    if ResponsesState::map_get(&emitter.state.func_args_buf, tc_idx).is_none() {
        ResponsesState::map_set(&mut emitter.state.func_args_buf, tc_idx, String::new());
    }

    if let Some(arguments) = tc
        .get("function")
        .and_then(|f| f.get("arguments"))
        .filter(|v| js_truthy(v))
        .map(js_number_core::js_string)
    {
        let ref_call_id = emitter
            .state
            .ids_get(tc_idx)
            .cloned()
            .or_else(|| new_call_id.clone());
        if emitter.state.func_item_added.contains(&tc_idx)
            && ref_call_id.is_some()
            && !is_custom_tool(emitter.state, Some(&name))
        {
            let ref_call_id = ref_call_id
                .as_ref()
                .map(js_number_core::js_string)
                .unwrap_or_default();
            emitter.emit(
                "response.function_call_arguments.delta",
                json!({
                    "type": "response.function_call_arguments.delta",
                    "item_id": format!("fc_{ref_call_id}"),
                    "output_index": tc_idx,
                    "delta": arguments,
                }),
            );
        }
        // Custom input streams once at close: the raw Chat JSON wrapper would
        // otherwise leak to the client.
        let existing = ResponsesState::map_get(&emitter.state.func_args_buf, tc_idx)
            .map(str::to_string)
            .unwrap_or_default();
        ResponsesState::map_set(
            &mut emitter.state.func_args_buf,
            tc_idx,
            format!("{existing}{arguments}"),
        );
    }
}

/// `closeToolCall(state, emit, idx)`.
fn close_tool_call(emitter: &mut Emitter<'_>, idx: i64) {
    let Some(call_id) = emitter.state.ids_get(idx).cloned() else {
        return;
    };
    if emitter.state.func_item_done.contains(&idx) {
        return;
    }
    let call_id_str = js_number_core::js_string(&call_id);
    let args = ResponsesState::map_get(&emitter.state.func_args_buf, idx)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "{}".to_string());
    let name = ResponsesState::map_get(&emitter.state.func_names, idx)
        .map(str::to_string)
        .unwrap_or_default();
    let custom = is_custom_tool(emitter.state, Some(&name));

    let item = if custom {
        let input = extract_custom_tool_input(&args);
        emitter.emit(
            "response.custom_tool_call_input.delta",
            json!({
                "type": "response.custom_tool_call_input.delta",
                "item_id": format!("ctc_{call_id_str}"),
                "output_index": idx,
                "delta": input,
            }),
        );
        emitter.emit(
            "response.custom_tool_call_input.done",
            json!({
                "type": "response.custom_tool_call_input.done",
                "item_id": format!("ctc_{call_id_str}"),
                "output_index": idx,
                "input": input,
            }),
        );
        json!({
            "id": format!("ctc_{call_id_str}"),
            "type": RESPONSES_ITEM_CUSTOM_TOOL_CALL,
            "input": input,
            "call_id": call_id,
            "name": name,
        })
    } else {
        emitter.emit(
            "response.function_call_arguments.done",
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": format!("fc_{call_id_str}"),
                "output_index": idx,
                "arguments": args,
            }),
        );
        json!({
            "id": format!("fc_{call_id_str}"),
            "type": RESPONSES_ITEM_FUNCTION_CALL,
            "arguments": args,
            "call_id": call_id,
            "name": name,
        })
    };

    emitter.emit(
        "response.output_item.done",
        json!({
            "type": "response.output_item.done",
            "output_index": idx,
            "item": item,
        }),
    );
    record_completed_output_item(emitter.state, idx, item);

    emitter.state.func_item_done.push(idx);
    emitter.state.func_args_done.push(idx);
}

/// `recordCompletedOutputItem(state, outputIndex, item)`.
///
/// Keyed by index so a repeated close overwrites rather than duplicates.
fn record_completed_output_item(state: &mut ResponsesState, output_index: i64, item: Value) {
    match state
        .completed_output_items
        .iter_mut()
        .find(|(k, _)| *k == output_index)
    {
        Some(slot) => slot.1 = item,
        None => state.completed_output_items.push((output_index, item)),
    }
}

/// `collectCompletedOutputItems(state)` — ascending by output index.
fn collect_completed_output_items(state: &ResponsesState) -> Vec<Value> {
    let mut entries = state.completed_output_items.clone();
    entries.sort_by_key(|(k, _)| *k);
    entries.into_iter().map(|(_, v)| v).collect()
}

/// `sendCompleted(state, emit)`.
fn send_completed(emitter: &mut Emitter<'_>) {
    if emitter.state.completed_sent {
        return;
    }
    emitter.state.completed_sent = true;
    let response_id = emitter.state.response_id.clone().unwrap_or_default();
    let created = emitter.state.created.clone().unwrap_or(Value::Null);
    let output = collect_completed_output_items(emitter.state);

    let mut response = Map::new();
    response.insert("id".into(), json!(response_id));
    response.insert("object".into(), json!("response"));
    response.insert("created_at".into(), created);
    response.insert("status".into(), json!("completed"));
    response.insert("background".into(), json!(false));
    response.insert("error".into(), Value::Null);
    response.insert("output".into(), Value::Array(output));
    if let Some(usage) = &emitter.state.responses_usage {
        // `...(state.responsesUsage ? { usage } : {})` — last.
        response.insert("usage".into(), usage.clone());
    }
    emitter.emit(
        "response.completed",
        json!({ "type": "response.completed", "response": Value::Object(response) }),
    );
}

/// `flushEvents(state)` — close everything still open, then complete.
fn flush_events(state: &mut ResponsesState) -> Vec<ResponsesEvent> {
    if state.completed_sent {
        return Vec::new();
    }
    let mut emitter = Emitter::new(state);
    for i in ResponsesState::sorted(&emitter.state.msg_item_added.clone()) {
        close_message(&mut emitter, i);
    }
    close_reasoning(&mut emitter);
    let call_ids: Vec<i64> = emitter
        .state
        .func_call_ids
        .iter()
        .map(|(k, _)| *k)
        .collect();
    for i in ResponsesState::sorted(&call_ids) {
        close_tool_call(&mut emitter, i);
    }
    send_completed(&mut emitter);
    emitter.events
}

// ---------------------------------------------------------------------------
// Non-streaming: Chat Completions body → Responses body
// ---------------------------------------------------------------------------

/// `extractCustomToolInput(argumentsValue)` — the raw freeform input a custom
/// tool was called with, or the arguments text unchanged.
fn extract_custom_tool_input_value(arguments_value: Option<&Value>) -> String {
    let arguments_text = match arguments_value {
        Some(Value::String(s)) => s.clone(),
        Some(other) => js_json_stringify(other),
        None => js_json_stringify(&json!({})),
    };
    match serde_json::from_str::<Value>(&arguments_text) {
        Ok(parsed) => match parsed.get("input") {
            Some(Value::String(input)) => input.clone(),
            _ => arguments_text,
        },
        Err(_) => arguments_text,
    }
}

/// `openAICompletionToResponses(responseBody, customToolNames)` — the JSON half
/// of the `openai:openai-responses` response pair (`nonStreamingHandler.js`).
///
/// `chatCompletionToResponses` in `sseToJsonHandler.js` is the same body with a
/// fixed `status: "completed"`; [`status_from_finish`] selects between them.
///
/// Returns the body unchanged when it carries no `choices[0]`.
pub fn openai_completion_to_responses(
    response_body: &Value,
    custom_tool_names: &[String],
    now_ms: i64,
    status_from_finish: bool,
) -> Value {
    let Some(choice) = response_body.get("choices").and_then(|c| c.get(0)).cloned() else {
        return response_body.clone();
    };
    let message = choice.get("message").cloned().unwrap_or_else(|| json!({}));
    let mut output: Vec<Value> = Vec::new();

    let reasoning = message
        .get("reasoning_content")
        .filter(|v| js_truthy(v))
        .or_else(|| message.get("reasoning").filter(|v| js_truthy(v)));
    if let Some(Value::String(text)) = reasoning {
        if !text.is_empty() {
            output.push(json!({
                "type": RESPONSES_ITEM_REASONING,
                "summary": [{"type": RESPONSES_ITEM_SUMMARY_TEXT, "text": text}],
            }));
        }
    }

    if let Some(Value::String(text)) = message.get("content") {
        if !text.is_empty() {
            output.push(json!({
                "type": RESPONSES_ITEM_MESSAGE,
                "role": ROLE_ASSISTANT,
                "content": [{"type": RESPONSES_ITEM_OUTPUT_TEXT, "text": text, "annotations": []}],
            }));
        }
    }

    for tc in message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let function = tc.get("function").cloned().unwrap_or_else(|| json!({}));
        let name = function
            .get("name")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let custom = name
            .as_str()
            .is_some_and(|n| !n.is_empty() && custom_tool_names.iter().any(|c| c == n));
        let id = tc
            .get("id")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(""));
        let mut item = Map::new();
        item.insert(
            "type".into(),
            json!(if custom {
                RESPONSES_ITEM_CUSTOM_TOOL_CALL
            } else {
                RESPONSES_ITEM_FUNCTION_CALL
            }),
        );
        item.insert(
            "id".into(),
            json!(format!(
                "{}_{}",
                if custom { "ctc" } else { "fc" },
                js_number_core::js_string(&id)
            )),
        );
        item.insert("call_id".into(), id.clone());
        item.insert("name".into(), name);
        if custom {
            item.insert(
                "input".into(),
                json!(extract_custom_tool_input_value(function.get("arguments"))),
            );
        } else {
            let arguments = match function.get("arguments") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => js_json_stringify(other),
                None => js_json_stringify(&json!({})),
            };
            item.insert("arguments".into(), json!(arguments));
        }
        output.push(Value::Object(item));
    }

    let usage = response_body
        .get("usage")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let field = |a: &str, b: &str| {
        usage
            .get(a)
            .filter(|v| js_truthy(v))
            .or_else(|| usage.get(b).filter(|v| js_truthy(v)))
            .cloned()
            .unwrap_or_else(|| json!(0))
    };
    let prompt = field("prompt_tokens", "input_tokens");
    let completion = field("completion_tokens", "output_tokens");
    let total = usage
        .get("total_tokens")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| {
            let sum =
                js_number_core::js_to_number(&prompt) + js_number_core::js_to_number(&completion);
            if sum.fract() == 0.0 && sum.abs() < 9e15 {
                json!(sum as i64)
            } else {
                json!(sum)
            }
        });

    let finish_reason = choice.get("finish_reason").and_then(Value::as_str);
    // `nonStreamingHandler` maps `tool_calls`/`stop` to `completed` and keeps any
    // other reason; `sseToJsonHandler` always writes `completed`.
    let status = if status_from_finish {
        "completed".to_string()
    } else {
        match finish_reason {
            Some("tool_calls") | Some("stop") => "completed".to_string(),
            Some(other) => other.to_string(),
            None => "completed".to_string(),
        }
    };

    let raw_id = response_body
        .get("id")
        .filter(|v| js_truthy(v))
        .map(js_number_core::js_string)
        .unwrap_or_default();
    let id = format!("resp_{raw_id}");
    // `/^resp_chatcmpl-/` → `resp_`: the doubled prefix collapses.
    let id = id.replacen("resp_chatcmpl-", "resp_", 1);

    let mut response = Map::new();
    response.insert("id".into(), json!(id));
    response.insert("object".into(), json!("response"));
    response.insert(
        "created_at".into(),
        response_body
            .get("created")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(now_ms.div_euclid(1000))),
    );
    response.insert(
        "model".into(),
        response_body
            .get("model")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(MODEL_FALLBACK)),
    );
    response.insert("status".into(), json!(status));
    response.insert("background".into(), json!(false));
    response.insert("error".into(), Value::Null);
    response.insert("output".into(), Value::Array(output));
    response.insert(
        "usage".into(),
        json!({
            "input_tokens": prompt,
            "output_tokens": completion,
            "total_tokens": total,
        }),
    );
    Value::Object(response)
}

// ---------------------------------------------------------------------------
// Responses API → Chat Completions
// ---------------------------------------------------------------------------

/// `computeFinishReason(state)` — sticky for the current turn, so a call emitted
/// before the stream ended still finalises as `tool_calls`.
fn compute_finish_reason(state: &ResponsesState) -> &'static str {
    if state.tool_call_index > 0 || state.current_tool_call_id.as_ref().is_some_and(js_truthy) {
        OPENAI_FINISH_TOOL_CALLS
    } else {
        OPENAI_FINISH_STOP
    }
}

/// `openaiResponsesToOpenAIResponse(chunk, state)`.
///
/// `None` is the source's `null`. A falsy chunk is the flush signal and answers
/// the terminal chunk **or** `None` when nothing was started.
pub fn openai_responses_to_openai_response(
    chunk: Option<&Value>,
    state: &mut ResponsesState,
    now_ms: i64,
) -> Option<Value> {
    let Some(chunk) = chunk.filter(|v| js_truthy(v)) else {
        if state.finish_reason_sent || !state.started {
            return None;
        }
        let finish_reason = compute_finish_reason(state);
        state.finish_reason_sent = true;
        state.finish_reason = Some(json!(finish_reason));

        let mut final_chunk = build_chunk(
            ChunkMeta {
                id: &json!(state
                    .chat_id
                    .clone()
                    .unwrap_or_else(|| format!("chatcmpl-{now_ms}"))),
                created: &state
                    .created
                    .clone()
                    .unwrap_or_else(|| Value::from(now_ms.div_euclid(1000))),
                model: &state.model.clone().unwrap_or_else(|| json!(MODEL_FALLBACK)),
            },
            &json!({}),
            Some(&json!(finish_reason)),
        );
        if let Some(usage @ Value::Object(_)) = &state.usage {
            final_chunk
                .as_object_mut()
                .expect("chunk is an object")
                .insert("usage".into(), usage.clone());
        }
        return Some(final_chunk);
    };

    let event_type = chunk
        .get("type")
        .filter(|v| js_truthy(v))
        .or_else(|| chunk.get("event").filter(|v| js_truthy(v)))
        .and_then(Value::as_str)
        .unwrap_or("");
    // `const data = chunk.data || chunk`
    let data = chunk
        .get("data")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| chunk.clone());

    if !state.started {
        state.started = true;
        state.chat_id = Some(format!("chatcmpl-{now_ms}"));
        state.created = Some(Value::from(now_ms.div_euclid(1000)));
        state.tool_call_index = 0;
        state.current_tool_call_id = None;
    }

    let chunk_for = |state: &ResponsesState, delta: Value, finish: Option<&Value>| {
        build_chunk(
            ChunkMeta {
                id: &json!(state.chat_id.clone().unwrap_or_default()),
                created: &state.created.clone().unwrap_or(Value::Null),
                model: &state.model.clone().unwrap_or_else(|| json!(MODEL_FALLBACK)),
            },
            &delta,
            finish,
        )
    };

    match event_type {
        "response.output_text.delta" => {
            let delta = data.get("delta").filter(|v| js_truthy(v)).cloned()?;
            Some(chunk_for(state, json!({"content": delta}), None))
        }
        "response.output_text.done" => None,
        "response.output_item.added" => {
            let item = data.get("item")?;
            let item_type = item.get("type").and_then(Value::as_str);
            if item_type != Some(RESPONSES_ITEM_FUNCTION_CALL)
                && item_type != Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL)
            {
                return None;
            }
            let call_id = item
                .get("call_id")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(fallback_tool_call_id(None, now_ms)));
            state.current_tool_call_id = Some(call_id.clone());

            let key = item
                .get("id")
                .filter(|v| js_truthy(v))
                .or_else(|| data.get("item_id").filter(|v| js_truthy(v)))
                .map(js_number_core::js_string)
                .unwrap_or_else(|| js_number_core::js_string(&call_id));

            let idx = match state
                .resp_tool_chat_index
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| *v)
            {
                Some(existing) => existing,
                None => {
                    let idx = state.tool_call_index;
                    state.tool_call_index += 1;
                    state.resp_tool_chat_index.push((key, idx));
                    idx
                }
            };

            let name = item
                .get("name")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(""));
            Some(chunk_for(
                state,
                json!({
                    "tool_calls": [{
                        "index": idx,
                        "id": call_id,
                        "type": OPENAI_BLOCK_FUNCTION,
                        "function": { "name": name, "arguments": "" },
                    }],
                }),
                None,
            ))
        }
        "response.function_call_arguments.delta" | "response.custom_tool_call_input.delta" => {
            let args_delta = data.get("delta").filter(|v| js_truthy(v)).cloned()?;
            let known = data.get("item_id").filter(|v| js_truthy(v)).and_then(|id| {
                let key = js_number_core::js_string(id);
                state
                    .resp_tool_chat_index
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| *v)
            });
            let idx = known.unwrap_or_else(|| 0.max(state.tool_call_index.saturating_sub(1)));
            if !state.resp_tool_args_emitted.contains(&idx) {
                state.resp_tool_args_emitted.push(idx);
            }
            Some(chunk_for(
                state,
                json!({"tool_calls": [{"index": idx, "function": {"arguments": args_delta}}]}),
                None,
            ))
        }
        "response.output_item.done" => {
            let item = data.get("item")?;
            let item_type = item.get("type").and_then(Value::as_str);
            if item_type != Some(RESPONSES_ITEM_FUNCTION_CALL)
                && item_type != Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL)
            {
                return None;
            }
            let key = item
                .get("id")
                .filter(|v| js_truthy(v))
                .or_else(|| data.get("item_id").filter(|v| js_truthy(v)))
                .map(js_number_core::js_string);
            let idx = key
                .and_then(|k| {
                    state
                        .resp_tool_chat_index
                        .iter()
                        .find(|(k2, _)| *k2 == k)
                        .map(|(_, v)| *v)
                })
                .unwrap_or_else(|| 0.max(state.tool_call_index.saturating_sub(1)));
            // Some upstreams send the whole arguments string only here.
            if let Some(full_args) = item
                .get("arguments")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                if !state.resp_tool_args_emitted.contains(&idx) {
                    state.resp_tool_args_emitted.push(idx);
                    return Some(chunk_for(
                        state,
                        json!({
                            "tool_calls": [{"index": idx, "function": {"arguments": full_args}}],
                        }),
                        None,
                    ));
                }
            }
            None
        }
        "response.completed" | "response.done" => {
            if let Some(response_usage @ Value::Object(_)) =
                data.get("response").and_then(|r| r.get("usage"))
            {
                let truthy_or_zero = |v: Option<&Value>| {
                    v.filter(|v| js_truthy(v))
                        .map(js_number_core::js_string)
                        .unwrap_or_else(|| "0".to_string())
                };
                let input = truthy_or_zero(
                    response_usage
                        .get("input_tokens")
                        .filter(|v| js_truthy(v))
                        .or_else(|| response_usage.get("prompt_tokens")),
                )
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .unwrap_or(0.0);
                let output = truthy_or_zero(
                    response_usage
                        .get("output_tokens")
                        .filter(|v| js_truthy(v))
                        .or_else(|| response_usage.get("completion_tokens")),
                )
                .parse::<f64>()
                .ok()
                .filter(|f| f.is_finite())
                .unwrap_or(0.0);
                let cached = response_usage
                    .get("input_tokens_details")
                    .and_then(|d| d.get("cached_tokens"))
                    .filter(|v| js_truthy(v))
                    .or_else(|| {
                        response_usage
                            .get("cache_read_input_tokens")
                            .filter(|v| js_truthy(v))
                    })
                    .cloned()
                    .unwrap_or_else(|| json!(0));

                // Integral token counts must serialise as integers, not `2.0`.
                let int_value = |n: f64| {
                    if n.fract() == 0.0 && n.abs() < 9e15 {
                        json!(n as i64)
                    } else {
                        json!(n)
                    }
                };
                state.usage = Some(build_usage(
                    Some(&int_value(input)),
                    Some(&int_value(output)),
                    Some(&int_value(input + output)),
                    Some(&cached),
                    None,
                    None,
                ));
            }

            if state.finish_reason_sent {
                return None;
            }
            let finish_reason = compute_finish_reason(state);
            state.finish_reason_sent = true;
            state.finish_reason = Some(json!(finish_reason));

            let mut final_chunk = chunk_for(state, json!({}), Some(&json!(finish_reason)));
            if let Some(usage @ Value::Object(_)) = &state.usage {
                final_chunk
                    .as_object_mut()
                    .expect("chunk is an object")
                    .insert("usage".into(), usage.clone());
            }
            Some(final_chunk)
        }
        "error" | "response.failed" => {
            // `error` and `response.failed` arrive back-to-back; only the first wins.
            if state.finish_reason_sent {
                return None;
            }
            let error = data
                .get("error")
                .filter(|v| js_truthy(v))
                .or_else(|| {
                    data.get("response")
                        .and_then(|r| r.get("error"))
                        .filter(|v| js_truthy(v))
                })
                .cloned();
            let error = error?;
            state.error = Some(error.clone());
            state.finish_reason_sent = true;

            let message = error
                .get("message")
                .filter(|v| js_truthy(v))
                .map(js_number_core::js_string)
                .unwrap_or_else(|| js_json_stringify(&error));
            Some(build_chunk(
                ChunkMeta {
                    id: &json!(state
                        .chat_id
                        .clone()
                        .unwrap_or_else(|| format!("chatcmpl-{now_ms}"))),
                    created: &state
                        .created
                        .clone()
                        .unwrap_or_else(|| Value::from(now_ms.div_euclid(1000))),
                    model: &state.model.clone().unwrap_or_else(|| json!(MODEL_FALLBACK)),
                },
                &json!({"content": format!("[Error] {message}")}),
                Some(&json!(OPENAI_FINISH_STOP)),
            ))
        }
        "response.reasoning_summary_text.delta" => {
            let delta = data.get("delta").filter(|v| js_truthy(v))?;
            Some(chunk_for(
                state,
                reasoning_delta(&js_number_core::js_string(delta), None),
                None,
            ))
        }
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

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn sequence_numbers_are_assigned_in_emission_order() {
        let mut state = ResponsesState::for_responses(NOW);
        state.target_format = Some(FORMAT_OPENAI.to_string());
        let events = openai_to_openai_responses_response(
            Some(&json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": "hi"}}]})),
            &mut state,
        );
        let seqs: Vec<i64> = events
            .iter()
            .map(|e| {
                e.data
                    .get("sequence_number")
                    .and_then(Value::as_i64)
                    .unwrap_or(-1)
            })
            .collect();
        assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
        assert_eq!(state.seq, 5);
        // The id is `resp_` + the chunk id, not the seeded one.
        assert_eq!(events[0].data["response"]["id"], json!("resp_c1"));
    }

    #[test]
    fn seeded_state_uses_the_injected_clock() {
        let state = ResponsesState::for_responses(NOW);
        assert_eq!(state.response_id.as_deref(), Some("resp_1700000000000"));
        assert_eq!(state.created, Some(json!(1_700_000_000)));
        assert_eq!(state.reasoning_index, Some(-1));
        assert_eq!(state.seq, 0);
    }

    #[test]
    fn completion_is_deferred_on_the_direct_route_without_usage() {
        let mut state = ResponsesState::for_responses(NOW);
        state.target_format = Some(FORMAT_OPENAI.to_string());
        let events = openai_to_openai_responses_response(
            Some(
                &json!({"id": "c", "choices": [{"index": 0, "delta": {"content": "x"}, "finish_reason": "stop"}]}),
            ),
            &mut state,
        );
        assert!(
            !events.iter().any(|e| e.event == "response.completed"),
            "completion must wait for the usage trailer"
        );
        assert!(state.completion_pending);

        let flush = openai_to_openai_responses_response(None, &mut state);
        assert_eq!(flush.last().expect("completed").event, "response.completed");
        assert!(state.completed_sent);
        assert!(openai_to_openai_responses_response(None, &mut state).is_empty());
    }

    #[test]
    fn placeholder_usage_does_not_freeze_completion() {
        assert!(
            to_responses_usage(Some(&json!({"prompt_tokens": 0, "completion_tokens": 0})))
                .is_none()
        );
        // `find(Number.isInteger)` takes the FIRST integer, so `input_tokens: 0`
        // wins over `prompt_tokens: 5`.
        assert_eq!(
            to_responses_usage(Some(
                &json!({"input_tokens": 0, "prompt_tokens": 5, "completion_tokens": 1})
            )),
            Some(json!({"input_tokens": 0, "output_tokens": 1, "total_tokens": 1}))
        );
        assert_eq!(
            to_responses_usage(Some(&json!({
                "input_tokens": 4, "output_tokens": 2,
                "input_tokens_details": {"cached_tokens": 1},
                "output_tokens_details": {"reasoning_tokens": 1},
            }))),
            Some(json!({
                "input_tokens": 4, "output_tokens": 2, "total_tokens": 6,
                "input_tokens_details": {"cached_tokens": 1},
                "output_tokens_details": {"reasoning_tokens": 1},
            }))
        );
    }

    #[test]
    fn reasoning_block_closes_once() {
        let mut state = ResponsesState::for_responses(NOW);
        state.target_format = Some(FORMAT_OPENAI.to_string());
        let events = openai_to_openai_responses_response(
            Some(
                &json!({"id": "c", "choices": [{"index": 0, "delta": {"reasoning_content": "hm"}}]}),
            ),
            &mut state,
        );
        let names: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.reasoning_summary_part.added",
                "response.reasoning_summary_text.delta",
            ]
        );
        let events = openai_to_openai_responses_response(
            Some(&json!({"choices": [{"index": 0, "delta": {"content": "a"}}]})),
            &mut state,
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.event == "response.reasoning_summary_text.done")
                .count(),
            1
        );
    }

    #[test]
    fn reverse_starts_on_first_event_and_finishes_on_completion() {
        let mut state = ResponsesState::default();
        let first = openai_responses_to_openai_response(
            Some(&json!({"type": "response.output_text.delta", "delta": "He"})),
            &mut state,
            NOW,
        )
        .expect("chunk");
        assert_eq!(first["id"], json!(format!("chatcmpl-{NOW}")));
        assert_eq!(first["created"], json!(1_700_000_000));

        let final_chunk = openai_responses_to_openai_response(
            Some(&json!({"type": "response.completed", "response": {"usage": {"input_tokens": 2, "output_tokens": 1}}})),
            &mut state,
            NOW,
        )
        .expect("final");
        // No tool call was added and `currentToolCallId` is null → `stop`.
        assert_eq!(final_chunk["choices"][0]["finish_reason"], json!("stop"));
        assert_eq!(final_chunk["usage"]["prompt_tokens"], json!(2));
        assert!(openai_responses_to_openai_response(
            Some(&json!({"type": "response.completed"})),
            &mut state,
            NOW
        )
        .is_none());
    }

    #[test]
    fn reverse_attributes_parallel_tool_calls_by_item_id() {
        let mut state = ResponsesState::default();
        for (id, call) in [("i1", "c1"), ("i2", "c2")] {
            openai_responses_to_openai_response(
                Some(&json!({"type": "response.output_item.added",
                    "item": {"id": id, "type": "function_call", "call_id": call, "name": "f"}})),
                &mut state,
                NOW,
            );
        }
        let delta = openai_responses_to_openai_response(
            Some(&json!({"type": "response.function_call_arguments.delta", "item_id": "i1", "delta": "x"})),
            &mut state,
            NOW,
        )
        .expect("chunk");
        assert_eq!(
            delta["choices"][0]["delta"]["tool_calls"][0]["index"],
            json!(0)
        );
    }

    #[test]
    fn error_chunk_carries_the_message_and_stops_further_events() {
        let mut state = ResponsesState::default();
        let chunk = openai_responses_to_openai_response(
            Some(&json!({"type": "error", "error": {"message": "boom"}})),
            &mut state,
            NOW,
        )
        .expect("error chunk");
        assert_eq!(
            chunk["choices"][0]["delta"]["content"],
            json!("[Error] boom")
        );
        assert_eq!(chunk["choices"][0]["finish_reason"], json!("stop"));
        assert!(openai_responses_to_openai_response(
            Some(&json!({"type": "response.failed", "response": {"error": {"message": "boom"}}})),
            &mut state,
            NOW
        )
        .is_none());
    }

    #[test]
    fn flush_signature_is_also_the_no_chunk_signal() {
        let mut state = ResponsesState::default();
        assert!(openai_responses_to_openai_response(None, &mut state, NOW).is_none());
    }
}
