//! Port of `open-sse/translator/response/kiro-to-openai.js` (ADR-082).
//!
//! | JS | Rust |
//! |---|---|
//! | `kiroToOpenAIResponse(chunk, state)` | [`kiro_to_openai_response`] |
//!
//! Kiro's AWS EventStream is already turned into OpenAI-shaped chunks (or raw
//! SSE strings) by `KiroExecutor`; this maps those to `chat.completion.chunk`.
//!
//! Three inputs share one entry point, and the branch order is the contract:
//!
//! 1. an **OpenAI chunk** (`object === "chat.completion.chunk"` with `choices`)
//!    passes through, with cloaked tool names restored when a map is present;
//! 2. a **string** is parsed as `event:`/`data:` SSE text (or a bare JSON line)
//!    into `{...data, _eventType}`;
//! 3. anything else is used as the event object directly.
//!
//! `state.responseId`/`created` are initialised only on the **non-passthrough**
//! path, so a passthrough chunk never touches them.

use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::reasoning::reasoning_delta;
use schema_translator::roles::ROLE_ASSISTANT;
use serde_json::{json, Map, Value};
use tool_call_core::fallback_tool_call_id;

const OPENAI_BLOCK_FUNCTION: &str = "function";

/// `state` for one Kiro → OpenAI stream.
#[derive(Debug, Default, Clone)]
pub struct KiroResponseState {
    pub response_id: Option<Value>,
    pub created: Option<Value>,
    pub chunk_index: i64,
    /// `state.chunkIndex !== undefined` — the passthrough path never sets it.
    pub chunk_index_initialised: bool,
    pub had_tool_use: bool,
    pub finish_reason: Option<Value>,
    pub usage: Option<Value>,
    pub model: Option<Value>,
    /// `state.toolNameMap` — sanitized name → the client's original name.
    pub tool_name_map: Option<Vec<(String, String)>>,
}

impl KiroResponseState {
    pub fn new() -> Self {
        Self::default()
    }
}

/// `restoreToolName(state, name)`.
fn restore_tool_name(state: &KiroResponseState, name: &str) -> String {
    state
        .tool_name_map
        .as_ref()
        .and_then(|map| map.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
        .unwrap_or_else(|| name.to_string())
}

/// `kiroToOpenAIResponse(chunk, state)`.
///
/// `now_ms` stands in for every `Date.now()` in the source (`responseId`,
/// `created`, and `fallbackToolCallId`'s default).
pub fn kiro_to_openai_response(
    chunk: Option<&Value>,
    state: &mut KiroResponseState,
    now_ms: i64,
) -> Option<Value> {
    let chunk = chunk.filter(|v| js_truthy(v))?;

    // --- branch 1: an already-OpenAI chunk ---------------------------------
    let is_openai_chunk = chunk.get("object").and_then(Value::as_str)
        == Some("chat.completion.chunk")
        && chunk.get("choices").is_some_and(js_truthy);
    if is_openai_chunk {
        let has_map = state.tool_name_map.as_ref().is_some_and(|m| !m.is_empty());
        if !has_map {
            return Some(chunk.clone());
        }
        return Some(restore_names_on_chunk(chunk, state));
    }

    // --- branch 2: a raw SSE string ----------------------------------------
    let data = match chunk {
        Value::String(text) => parse_sse_string(text)?,
        other => other.clone(),
    };

    // --- state init, only on the non-passthrough path ----------------------
    if !state.response_id.as_ref().is_some_and(js_truthy) {
        state.response_id = Some(Value::String(format!("chatcmpl-{now_ms}")));
        state.created = Some(Value::from(now_ms.div_euclid(1000)));
        state.chunk_index = 0;
        state.chunk_index_initialised = true;
    }

    let event_type = data
        .get("_eventType")
        .filter(|v| js_truthy(v))
        .or_else(|| data.get("event").filter(|v| js_truthy(v)))
        .map(js_number_core::js_string)
        .unwrap_or_default();

    let first_chunk = state.chunk_index == 0;

    if event_type == "assistantResponseEvent"
        || data.get("assistantResponseEvent").is_some_and(js_truthy)
    {
        let content = data
            .get("assistantResponseEvent")
            .and_then(|e| e.get("content"))
            .filter(|v| js_truthy(v))
            .or_else(|| data.get("content").filter(|v| js_truthy(v)));
        let content = content?;
        let mut delta = Map::new();
        if first_chunk {
            delta.insert("role".into(), json!(ROLE_ASSISTANT));
        }
        delta.insert("content".into(), content.clone());
        let out = make_chunk(state, &Value::Object(delta), None, now_ms);
        state.chunk_index += 1;
        return Some(out);
    }

    if event_type == "reasoningContentEvent"
        || data.get("reasoningContentEvent").is_some_and(js_truthy)
    {
        // `data.reasoningContentEvent || data` — a string event is the text.
        let reasoning = match data.get("reasoningContentEvent").filter(|v| js_truthy(v)) {
            Some(value) => value.clone(),
            None => data.clone(),
        };
        let content = if let Some(text) = reasoning.as_str() {
            text.to_string()
        } else {
            let candidate = reasoning
                .get("text")
                .filter(|v| js_truthy(v))
                .or_else(|| reasoning.get("content").filter(|v| js_truthy(v)))
                .or_else(|| data.get("content").filter(|v| js_truthy(v)));
            js_number_core::js_string(candidate?)
        };
        if content.is_empty() {
            return None;
        }
        let out = make_chunk(
            state,
            &reasoning_delta(&content, Some(first_chunk)),
            None,
            now_ms,
        );
        state.chunk_index += 1;
        return Some(out);
    }

    if event_type == "toolUseEvent" || data.get("toolUseEvent").is_some_and(js_truthy) {
        state.had_tool_use = true;
        let tool_use = match data.get("toolUseEvent").filter(|v| js_truthy(v)) {
            Some(value) => value.clone(),
            None => data.clone(),
        };
        let tool_call_id = tool_use
            .get("toolUseId")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(fallback_tool_call_id(None, now_ms)));
        let tool_name = restore_tool_name(
            state,
            &tool_use
                .get("name")
                .map(js_number_core::js_string)
                .unwrap_or_default(),
        );
        let tool_input = tool_use
            .get("input")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!({}));

        let mut delta = Map::new();
        if first_chunk {
            delta.insert("role".into(), json!(ROLE_ASSISTANT));
        }
        delta.insert(
            "tool_calls".into(),
            json!([{
                "index": 0,
                "id": tool_call_id,
                "type": OPENAI_BLOCK_FUNCTION,
                "function": {
                    "name": tool_name,
                    "arguments": js_number_core::js_json_stringify(&tool_input),
                },
            }]),
        );
        let out = make_chunk(state, &Value::Object(delta), None, now_ms);
        state.chunk_index += 1;
        return Some(out);
    }

    if event_type == "messageStopEvent"
        || event_type == "done"
        || data.get("messageStopEvent").is_some_and(js_truthy)
    {
        // Kiro has no explicit reason, so it is inferred from the tool use.
        let finish_reason = finish_reason_core::to_openai_finish(
            Some(&json!(if state.had_tool_use {
                "tool_use"
            } else {
                "stop"
            })),
            &json!("kiro"),
        );
        state.finish_reason = finish_reason.clone();
        let mut out = make_chunk(state, &json!({}), finish_reason.as_ref(), now_ms);
        if let Some(usage) = state.usage.as_ref().filter(|v| v.is_object()) {
            out.as_object_mut()
                .expect("chunk is an object")
                .insert("usage".into(), usage.clone());
        }
        return Some(out);
    }

    if event_type == "usageEvent" || data.get("usageEvent").is_some_and(js_truthy) {
        let raw = match data.get("usageEvent").filter(|v| js_truthy(v)) {
            Some(value) => value.clone(),
            None => data.clone(),
        };
        if let Some(usage) = usage_core::to_openai_usage(&raw, "kiro") {
            state.usage = Some(usage);
        }
        return None;
    }

    None
}

/// `{...chunk, choices: chunk.choices.map(...)}` with cloaked names restored.
fn restore_names_on_chunk(chunk: &Value, state: &KiroResponseState) -> Value {
    let mut out = match chunk {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Array(choices)) = chunk.get("choices") {
        let mapped: Vec<Value> = choices
            .iter()
            .map(|choice| {
                let Some(Value::Array(calls)) =
                    choice.get("delta").and_then(|d| d.get("tool_calls"))
                else {
                    return choice.clone();
                };
                let mut choice_copy = match choice {
                    Value::Object(map) => map.clone(),
                    _ => Map::new(),
                };
                let mut delta = choice
                    .get("delta")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                delta.insert(
                    "tool_calls".into(),
                    Value::Array(
                        calls
                            .iter()
                            .map(|call| {
                                let Some(name) = call
                                    .get("function")
                                    .and_then(|f| f.get("name"))
                                    .filter(|v| js_truthy(v))
                                else {
                                    return call.clone();
                                };
                                let mut call_copy = match call {
                                    Value::Object(map) => map.clone(),
                                    _ => Map::new(),
                                };
                                let mut function = call
                                    .get("function")
                                    .and_then(Value::as_object)
                                    .cloned()
                                    .unwrap_or_default();
                                function.insert(
                                    "name".into(),
                                    Value::String(restore_tool_name(
                                        state,
                                        &js_number_core::js_string(name),
                                    )),
                                );
                                call_copy.insert("function".into(), Value::Object(function));
                                Value::Object(call_copy)
                            })
                            .collect(),
                    ),
                );
                choice_copy.insert("delta".into(), Value::Object(delta));
                Value::Object(choice_copy)
            })
            .collect();
        out.insert("choices".into(), Value::Array(mapped));
    }
    Value::Object(out)
}

/// `chunkMeta(state)` — `{ id: state.responseId, created, model: model||"kiro" }`.
fn make_chunk(
    state: &KiroResponseState,
    delta: &Value,
    finish_reason: Option<&Value>,
    _now_ms: i64,
) -> Value {
    let created = state.created.clone().unwrap_or_else(|| Value::from(0));
    let model = match state.model.as_ref().filter(|v| js_truthy(v)) {
        Some(model) => model.clone(),
        None => json!("kiro"),
    };
    build_chunk(
        ChunkMeta {
            id: state.response_id.as_ref().unwrap_or(&Value::Null),
            created: &created,
            model: &model,
        },
        delta,
        finish_reason,
    )
}

/// The SSE-text branch: `event:`/`:event-type:`/`data:`/`:content-type:` lines,
/// then a bare JSON line, producing `{...data, _eventType}`.
fn parse_sse_string(text: &str) -> Option<Value> {
    let mut event_type = String::new();
    let mut event_data = String::new();

    for line in text.split('\n') {
        if let Some(rest) = line.strip_prefix("event:") {
            event_type = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix(":event-type:") {
            event_type = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            event_data = rest.trim().to_string();
        } else if line.starts_with(":content-type:") {
            // Header line, skipped.
        } else if !line.trim().is_empty() && !line.starts_with(':') {
            event_data = line.trim().to_string();
        }
    }

    if event_data.is_empty() {
        return None;
    }

    match serde_json::from_str::<Value>(&event_data) {
        Ok(Value::Object(mut map)) => {
            // Always overwritten — a JSON line that already carried `_eventType`
            // loses it to the (usually empty) parsed event name. That is why a
            // bare `{"_eventType": …}` line emits nothing: it becomes `""`.
            map.insert("_eventType".into(), Value::String(event_type));
            Some(Value::Object(map))
        }
        Ok(other) => {
            // `data._eventType = eventType` on a primitive does nothing in
            // non-strict mode; the parsed value is what flows on.
            Some(other)
        }
        Err(_) => Some(json!({"text": event_data, "_eventType": event_type})),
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

    fn step(state: &mut KiroResponseState, chunk: Value) -> Option<Value> {
        kiro_to_openai_response(Some(&chunk), state, NOW)
    }

    #[test]
    fn the_first_event_chunk_carries_the_role_and_the_fallback_id() {
        let mut state = KiroResponseState::new();
        let out = step(
            &mut state,
            json!({"_eventType": "assistantResponseEvent", "content": "He"}),
        )
        .expect("chunk");
        assert_eq!(out["id"], json!(format!("chatcmpl-{NOW}")));
        assert_eq!(out["created"], json!(NOW / 1000));
        assert_eq!(out["model"], json!("kiro"));
        assert_eq!(
            out["choices"][0]["delta"],
            json!({"role": "assistant", "content": "He"})
        );

        // The second chunk drops the role.
        let second = step(
            &mut state,
            json!({"_eventType": "assistantResponseEvent", "content": "llo"}),
        )
        .expect("chunk");
        assert_eq!(second["choices"][0]["delta"], json!({"content": "llo"}));
        assert_eq!(state.chunk_index, 2);
    }

    #[test]
    fn a_chunk_with_no_content_emits_nothing() {
        let mut state = KiroResponseState::new();
        assert_eq!(
            step(&mut state, json!({"_eventType": "assistantResponseEvent"})),
            None
        );
        assert_eq!(state.chunk_index, 0);
    }

    #[test]
    fn reasoning_accepts_an_object_a_string_and_the_content_fallback() {
        let mut state = KiroResponseState::new();
        let from_object = step(
            &mut state,
            json!({"_eventType": "reasoningContentEvent", "text": "thinking"}),
        )
        .expect("chunk");
        assert!(from_object["choices"][0]["delta"]
            .get("reasoning_content")
            .is_some());

        let from_string = step(&mut state, json!({"reasoningContentEvent": "raw"})).expect("chunk");
        assert_eq!(
            from_string["choices"][0]["delta"]["reasoning_content"],
            json!("raw")
        );
    }

    #[test]
    fn a_tool_use_restores_the_cloaked_name_and_marks_the_turn() {
        let mut state = KiroResponseState::new();
        state.tool_name_map = Some(vec![("read_ide".into(), "read".into())]);
        let out = step(
            &mut state,
            json!({"_eventType": "toolUseEvent", "toolUseId": "t1", "name": "read_ide", "input": {"p": 1}}),
        )
        .expect("chunk");
        let call = &out["choices"][0]["delta"]["tool_calls"][0];
        assert_eq!(call["id"], json!("t1"));
        assert_eq!(call["function"]["name"], json!("read"));
        assert_eq!(call["function"]["arguments"], json!("{\"p\":1}"));
        assert!(state.had_tool_use);
    }

    #[test]
    fn a_tool_use_without_an_id_and_a_name_falls_back() {
        let mut state = KiroResponseState::new();
        let out = step(&mut state, json!({"_eventType": "toolUseEvent"})).expect("chunk");
        let call = &out["choices"][0]["delta"]["tool_calls"][0];
        // `fallbackToolCallId()` from the injected clock.
        assert!(call["id"].as_str().unwrap().starts_with("call_"));
        assert_eq!(call["function"]["name"], json!(""));
        assert_eq!(call["function"]["arguments"], json!("{}"));
    }

    #[test]
    fn the_stop_event_infers_the_reason_from_the_tool_use_flag() {
        let mut plain = KiroResponseState::new();
        step(
            &mut plain,
            json!({"_eventType": "assistantResponseEvent", "content": "x"}),
        );
        let stopped = step(&mut plain, json!({"_eventType": "messageStopEvent"})).expect("chunk");
        assert_eq!(stopped["choices"][0]["finish_reason"], json!("stop"));
        assert_eq!(plain.finish_reason, Some(json!("stop")));

        let mut tool = KiroResponseState::new();
        step(
            &mut tool,
            json!({"_eventType": "toolUseEvent", "name": "f"}),
        );
        let with_tool = step(&mut tool, json!({"_eventType": "done"})).expect("chunk");
        assert_eq!(
            with_tool["choices"][0]["finish_reason"],
            json!("tool_calls")
        );
    }

    #[test]
    fn usage_is_attached_to_the_stop_chunk() {
        let mut state = KiroResponseState::new();
        assert_eq!(
            step(
                &mut state,
                json!({"_eventType": "usageEvent", "inputTokens": 3, "outputTokens": 2})
            ),
            None
        );
        let out = step(&mut state, json!({"_eventType": "messageStopEvent"})).expect("chunk");
        assert!(out.get("usage").is_some());
    }

    #[test]
    fn an_openai_chunk_passes_through_and_an_empty_map_is_a_no_op() {
        let chunk = json!({"object": "chat.completion.chunk", "id": "c1", "choices": []});
        let mut with_map = KiroResponseState::new();
        with_map.tool_name_map = Some(vec![("a".into(), "b".into())]);
        // An empty `choices` array is truthy, so the passthrough branch runs and
        // the state is never initialised.
        assert_eq!(step(&mut with_map, chunk.clone()), Some(chunk.clone()));
        assert!(!with_map.chunk_index_initialised);

        let mut no_map = KiroResponseState::new();
        assert_eq!(step(&mut no_map, chunk.clone()), Some(chunk));
    }

    #[test]
    fn passthrough_renames_only_calls_that_carry_a_function_name() {
        let mut state = KiroResponseState::new();
        state.tool_name_map = Some(vec![("read_ide".into(), "read".into())]);
        let out = step(
            &mut state,
            json!({"object": "chat.completion.chunk", "id": "c", "choices": [
                {"index": 0, "delta": {"tool_calls": [
                    {"index": 0, "function": {"name": "read_ide", "arguments": "{}"}},
                    {"index": 1, "function": {"arguments": "{}"}},
                ]}},
                {"index": 1, "delta": {"content": "x"}},
                {"index": 2},
            ]}),
        )
        .expect("chunk");
        let choices = out["choices"].as_array().unwrap();
        assert_eq!(
            choices[0]["delta"]["tool_calls"][0]["function"]["name"],
            json!("read")
        );
        // A call with no name is left exactly as it was.
        assert_eq!(
            choices[0]["delta"]["tool_calls"][1]["function"]["arguments"],
            json!("{}")
        );
        assert!(choices[0]["delta"]["tool_calls"][1]["function"]
            .get("name")
            .is_none());
        // A choice with no tool calls is untouched.
        assert_eq!(choices[1]["delta"], json!({"content": "x"}));
        assert_eq!(choices[2], json!({"index": 2}));
    }

    #[test]
    fn an_sse_string_is_parsed_into_an_event() {
        let mut state = KiroResponseState::new();
        let out = step(
            &mut state,
            json!("event: assistantResponseEvent\ndata: {\"content\":\"from sse\"}"),
        )
        .expect("chunk");
        assert_eq!(out["choices"][0]["delta"]["content"], json!("from sse"));

        // A bare JSON line hits the raw branch and parses, but the parser then
        // overwrites `_eventType` with the (empty) event name, so the event is
        // unrecognised and nothing is emitted — measured against the live JS.
        assert_eq!(
            step(
                &mut state,
                json!("{\"_eventType\":\"assistantResponseEvent\",\"content\":\"bare\"}"),
            ),
            None
        );

        // Non-JSON becomes `{text}` and is then not a known event.
        assert_eq!(step(&mut state, json!("data: not json")), None);
        // No data at all is nothing.
        assert_eq!(step(&mut state, json!("event: usageEvent")), None);
    }

    #[test]
    fn the_colon_prefixed_event_type_is_honoured() {
        let mut state = KiroResponseState::new();
        let out = step(
            &mut state,
            json!(":event-type: reasoningContentEvent\n:content-type: application/json\ndata: {\"text\":\"r\"}"),
        )
        .expect("chunk");
        assert_eq!(out["choices"][0]["delta"]["reasoning_content"], json!("r"));
    }
}
