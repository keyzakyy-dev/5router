//! Port of `open-sse/translator/response/commandcode-to-openai.js` (ADR-065).
//!
//! CommandCode emits AI-SDK-v5 NDJSON events (`text-delta`, `tool-input-*`,
//! `finish-step`, `finish`, …). Each becomes zero or more OpenAI
//! `chat.completion.chunk` values.
//!
//! The stream is **stateful and multi-output**, and the source's return value has
//! three *distinct* shapes: `null` (nothing to emit), a single chunk object (the
//! already-OpenAI passthrough), or an array. [`CommandCodeOutput`] keeps that
//! three-way split instead of flattening it into a `Vec`, because a caller that
//! fans an array out and a caller that forwards one object behave differently.
//!
//! An `error` event **throws** in the source — deliberately, so the downstream
//! handler marks the stream as aborted. Rust has no exception channel, so it is
//! `Err` with the source's message, exactly as `format_provider_error` does for
//! the app-side handlers.

use js_number_core::{js_json_stringify, js_string};
use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::reasoning::reasoning_delta;
use schema_translator::roles::ROLE_ASSISTANT;
use serde_json::{json, Map, Value};
use tool_call_core::fallback_tool_call_id;
use usage_core::to_openai_usage;

/// `OPENAI_BLOCK.FUNCTION`.
const OPENAI_BLOCK_FUNCTION: &str = "function";

/// The source's three return shapes.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandCodeOutput {
    /// `return null` — nothing to emit for this event.
    None,
    /// An already-OpenAI chunk, returned by reference in the source.
    Single(Value),
    /// The event's zero-or-more translated chunks.
    Many(Vec<Value>),
}

/// `state` for one CommandCode stream.
#[derive(Debug, Default, Clone)]
pub struct CommandCodeState {
    pub response_id: Option<String>,
    pub created: Option<Value>,
    pub model: Option<Value>,
    pub chunk_index: i64,
    pub tool_index: i64,
    /// `toolIndexById` — insertion order is not observable, only the lookup.
    pub tool_index_by_id: Vec<(String, i64)>,
    /// `openTools`. The source adds ids and never reads the set back for output;
    /// kept so a later unit that inspects it does not have to re-derive it.
    pub open_tools: Vec<String>,
    pub open_text: bool,
    pub finish_reason: Option<Value>,
    pub usage: Option<Value>,
}

impl CommandCodeState {
    fn tool_index(&self, id: &str) -> Option<i64> {
        self.tool_index_by_id
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, v)| *v)
    }
}

/// `ensureState(state, model)` — lazy init on the first event that reaches it.
fn ensure_state(state: &mut CommandCodeState, model: Option<&Value>, now_ms: i64) {
    if state.response_id.is_some() {
        return;
    }
    state.response_id = Some(format!("chatcmpl-{now_ms}"));
    state.created = Some(Value::from(now_ms.div_euclid(1000)));
    if !state.model.as_ref().is_some_and(is_truthy) {
        state.model = model
            .filter(|v| is_truthy(v))
            .cloned()
            .or_else(|| Some(json!("commandcode")));
    }
    state.chunk_index = 0;
    state.tool_index = 0;
    state.tool_index_by_id.clear();
    state.open_tools.clear();
    state.open_text = false;
    state.finish_reason = None;
    state.usage = None;
}

/// `makeChunk(state, delta, finishReason)`.
fn make_chunk(state: &CommandCodeState, delta: &Value, finish_reason: Option<Value>) -> Value {
    build_chunk(
        ChunkMeta {
            id: &Value::String(state.response_id.clone().unwrap_or_default()),
            created: state.created.as_ref().unwrap_or(&Value::Null),
            model: state.model.as_ref().unwrap_or(&Value::Null),
        },
        delta,
        finish_reason.as_ref(),
    )
}

/// `commandCodeToOpenAIResponse(chunk, state)`.
///
/// `Ok(CommandCodeOutput::None)` is the source's `null`; `Err` is its `throw`.
pub fn command_code_to_openai_response(
    chunk: &Value,
    state: &mut CommandCodeState,
    now_ms: i64,
) -> Result<CommandCodeOutput, String> {
    if !is_truthy(chunk) {
        return Ok(CommandCodeOutput::None);
    }

    // Already-OpenAI chunk: pass through untouched — the source returns it by
    // reference, so this is a `Single`, not a one-element `Many`.
    if chunk.get("object").and_then(Value::as_str) == Some("chat.completion.chunk") {
        return Ok(CommandCodeOutput::Single(chunk.clone()));
    }

    // A string event is one NDJSON line; tolerate "data: {...}" framing.
    let event = match chunk {
        Value::String(raw) => {
            let line = js_trim(raw);
            if line.is_empty() {
                return Ok(CommandCodeOutput::None);
            }
            let json_text = line.strip_prefix("data:").map(js_trim).unwrap_or(line);
            if json_text.is_empty() || json_text == "[DONE]" {
                return Ok(CommandCodeOutput::None);
            }
            match serde_json::from_str::<Value>(json_text) {
                Ok(v) => v,
                Err(_) => return Ok(CommandCodeOutput::None),
            }
        }
        other => other.clone(),
    };

    if !is_object_like(&event) || !event.get("type").is_some_and(is_truthy) {
        return Ok(CommandCodeOutput::None);
    }

    ensure_state(state, event.get("model"), now_ms);
    let mut out: Vec<Value> = Vec::new();

    match event.get("type").and_then(Value::as_str) {
        Some("text-delta") => {
            // `event.text || event.delta || ""`
            let text = event
                .get("text")
                .filter(|v| is_truthy(v))
                .or_else(|| event.get("delta").filter(|v| is_truthy(v)))
                .cloned()
                .unwrap_or_else(|| json!(""));
            if !is_truthy(&text) {
                return Ok(CommandCodeOutput::None);
            }
            let mut delta = Map::new();
            if state.chunk_index == 0 {
                delta.insert("role".into(), json!(ROLE_ASSISTANT));
            }
            delta.insert("content".into(), text);
            state.chunk_index += 1;
            state.open_text = true;
            out.push(make_chunk(state, &Value::Object(delta), None));
        }
        Some("reasoning-delta") => {
            let text = event.get("text").filter(|v| is_truthy(v)).cloned();
            let Some(text) = text else {
                return Ok(CommandCodeOutput::None);
            };
            let delta = reasoning_delta(&js_string(&text), Some(state.chunk_index == 0));
            state.chunk_index += 1;
            out.push(make_chunk(state, &delta, None));
        }
        Some("tool-input-start") => {
            let id = event
                .get("id")
                .filter(|v| is_truthy(v))
                .or_else(|| event.get("toolCallId").filter(|v| is_truthy(v)))
                .map(js_string)
                .unwrap_or_else(|| {
                    fallback_tool_call_id(Some(&Value::from(state.tool_index)), now_ms)
                });
            let mut idx = state.tool_index(&id);
            if idx.is_none() {
                idx = Some(state.tool_index);
                state.tool_index += 1;
                state
                    .tool_index_by_id
                    .push((id.clone(), state.tool_index - 1));
            }
            let idx = idx.expect("assigned above");
            state.open_tools.push(id.clone());

            let mut call = Map::new();
            call.insert("index".into(), Value::from(idx));
            call.insert("id".into(), Value::String(id));
            call.insert("type".into(), json!(OPENAI_BLOCK_FUNCTION));
            let mut function = Map::new();
            function.insert(
                "name".into(),
                event
                    .get("toolName")
                    .filter(|v| is_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!("")),
            );
            function.insert("arguments".into(), json!(""));
            call.insert("function".into(), Value::Object(function));

            let mut delta = Map::new();
            if state.chunk_index == 0 {
                delta.insert("role".into(), json!(ROLE_ASSISTANT));
            }
            delta.insert("tool_calls".into(), Value::Array(vec![Value::Object(call)]));
            state.chunk_index += 1;
            out.push(make_chunk(state, &Value::Object(delta), None));
        }
        Some("tool-input-delta") => {
            let id = event
                .get("id")
                .filter(|v| is_truthy(v))
                .or_else(|| event.get("toolCallId").filter(|v| is_truthy(v)))
                .map(js_string);
            let idx = id.as_deref().and_then(|id| state.tool_index(id));
            let Some(idx) = idx else {
                return Ok(CommandCodeOutput::None);
            };
            let arguments = event
                .get("delta")
                .filter(|v| is_truthy(v))
                .or_else(|| event.get("inputTextDelta").filter(|v| is_truthy(v)))
                .cloned()
                .unwrap_or_else(|| json!(""));
            let delta = json!({
                "tool_calls": [{
                    "index": idx,
                    "function": { "arguments": arguments },
                }],
            });
            out.push(make_chunk(state, &delta, None));
        }
        Some("tool-call") => {
            let id = event
                .get("toolCallId")
                .map(js_string)
                .unwrap_or_else(|| js_string(&Value::Null));
            if state.tool_index(&id).is_some() {
                return Ok(CommandCodeOutput::None);
            }
            let idx = state.tool_index;
            state.tool_index += 1;
            state.tool_index_by_id.push((id.clone(), idx));

            // `typeof input === "string" ? input : JSON.stringify(input ?? {})`
            let arguments = match event.get("input") {
                Some(Value::String(s)) => s.clone(),
                Some(v) => js_json_stringify(v),
                None => "{}".into(),
            };

            let mut delta = Map::new();
            if state.chunk_index == 0 {
                delta.insert("role".into(), json!(ROLE_ASSISTANT));
            }
            let mut function = Map::new();
            function.insert(
                "name".into(),
                event
                    .get("toolName")
                    .filter(|v| is_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!("")),
            );
            function.insert("arguments".into(), Value::String(arguments));
            let call = json!({
                "index": idx,
                "id": id,
                "type": OPENAI_BLOCK_FUNCTION,
                "function": Value::Object(function),
            });
            delta.insert("tool_calls".into(), Value::Array(vec![call]));
            state.chunk_index += 1;
            out.push(make_chunk(state, &Value::Object(delta), None));
        }
        Some("finish-step") => {
            state.finish_reason = map_finish_reason(event.get("finishReason"));
            if let Some(usage) = event.get("usage").filter(|v| is_truthy(v)) {
                state.usage = Some(usage.clone());
            }
        }
        Some("finish") => {
            let finish_reason = state
                .finish_reason
                .clone()
                .filter(is_truthy)
                .or_else(|| {
                    let raw = event
                        .get("finishReason")
                        .filter(|v| is_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!("stop"));
                    map_finish_reason(Some(&raw))
                })
                .unwrap_or(Value::Null);
            let final_chunk = make_chunk(state, &json!({}), Some(finish_reason));
            let total_usage = event
                .get("totalUsage")
                .filter(|v| is_truthy(v))
                .cloned()
                .or_else(|| state.usage.clone());
            if let Some(usage) = total_usage.and_then(|u| to_openai_usage(&u, "commandcode")) {
                let mut chunk = final_chunk;
                chunk
                    .as_object_mut()
                    .expect("chunk is an object")
                    .insert("usage".into(), usage);
                out.push(chunk);
            } else {
                out.push(final_chunk);
            }
        }
        Some("error") => {
            // `event.error ?? event.message ?? "unknown"`
            let err_val = event
                .get("error")
                .filter(|v| !v.is_null())
                .or_else(|| event.get("message").filter(|v| !v.is_null()))
                .cloned()
                .unwrap_or_else(|| json!("unknown"));
            let err_str = match &err_val {
                Value::String(s) => s.clone(),
                other => js_json_stringify(other),
            };
            return Err(format!("[CommandCode error: {err_str}]"));
        }
        // start, start-step, reasoning-start/end, text-start/end, metadata, …
        _ => {}
    }

    // `return out.length ? out : null` — an event that produced nothing is the
    // same as one that produced nothing at all.
    if out.is_empty() {
        Ok(CommandCodeOutput::None)
    } else {
        Ok(CommandCodeOutput::Many(out))
    }
}

/// `mapFinishReason(reason)` — `toOpenAIFinish(reason, "commandcode")`.
fn map_finish_reason(reason: Option<&Value>) -> Option<Value> {
    finish_reason_core::to_openai_finish(reason, &json!("commandcode"))
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_object_like(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

/// JS `String.prototype.trim` (drops `U+FEFF`, keeps `U+0085`).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}'..='\u{d}'
                | ' '
                | '\u{a0}'
                | '\u{1680}'
                | '\u{2000}'..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn first_chunk_carries_the_role_and_later_ones_do_not() {
        let mut state = CommandCodeState::default();
        let first = command_code_to_openai_response(
            &json!({"type": "text-delta", "text": "a", "model": "cc"}),
            &mut state,
            NOW,
        )
        .expect("ok");
        let CommandCodeOutput::Many(chunks) = first else {
            panic!("expected chunks");
        };
        assert_eq!(chunks[0]["choices"][0]["delta"]["role"], json!("assistant"));

        let CommandCodeOutput::Many(second) = command_code_to_openai_response(
            &json!({"type": "text-delta", "text": "b"}),
            &mut state,
            NOW,
        )
        .expect("ok") else {
            panic!("expected chunks");
        };
        assert!(second[0]["choices"][0]["delta"].get("role").is_none());
    }

    #[test]
    fn tool_input_index_is_assigned_once_per_id() {
        let mut state = CommandCodeState::default();
        for _ in 0..2 {
            command_code_to_openai_response(
                &json!({"type": "tool-input-start", "id": "t1", "toolName": "f"}),
                &mut state,
                NOW,
            )
            .expect("ok");
        }
        let CommandCodeOutput::Many(chunks) = command_code_to_openai_response(
            &json!({"type": "tool-input-delta", "id": "t1", "delta": "x"}),
            &mut state,
            NOW,
        )
        .expect("ok") else {
            panic!("expected chunks");
        };
        assert_eq!(
            chunks[0]["choices"][0]["delta"]["tool_calls"][0]["index"],
            json!(0)
        );
        assert_eq!(state.tool_index, 1);
    }

    #[test]
    fn a_consolidated_tool_call_is_skipped_when_deltas_ran() {
        let mut state = CommandCodeState::default();
        command_code_to_openai_response(
            &json!({"type": "tool-input-start", "id": "t1", "toolName": "f"}),
            &mut state,
            NOW,
        )
        .expect("ok");
        let out = command_code_to_openai_response(
            &json!({"type": "tool-call", "toolCallId": "t1", "toolName": "f", "input": "{}"}),
            &mut state,
            NOW,
        )
        .expect("ok");
        assert_eq!(out, CommandCodeOutput::None);
    }

    #[test]
    fn empty_text_delta_emits_nothing() {
        let mut state = CommandCodeState::default();
        let out = command_code_to_openai_response(
            &json!({"type": "text-delta", "text": ""}),
            &mut state,
            NOW,
        )
        .expect("ok");
        assert_eq!(out, CommandCodeOutput::None);
        assert_eq!(state.chunk_index, 0);
    }

    #[test]
    fn an_openai_chunk_passes_through_as_a_single() {
        let mut state = CommandCodeState::default();
        let passthrough = json!({"object": "chat.completion.chunk", "id": "x"});
        let out = command_code_to_openai_response(&passthrough, &mut state, NOW).expect("ok");
        assert_eq!(out, CommandCodeOutput::Single(passthrough));
        // Passthrough does not initialise the state.
        assert!(state.response_id.is_none());
    }

    #[test]
    fn error_event_throws_with_the_source_message() {
        let mut state = CommandCodeState::default();
        let err = command_code_to_openai_response(
            &json!({"type": "error", "error": "boom"}),
            &mut state,
            NOW,
        )
        .expect_err("error event");
        assert_eq!(err, "[CommandCode error: boom]");

        // A non-string error is re-serialised.
        let err = command_code_to_openai_response(
            &json!({"type": "error", "error": {"a": 1}}),
            &mut state,
            NOW,
        )
        .expect_err("error event");
        assert_eq!(err, r#"[CommandCode error: {"a":1}]"#);
    }

    #[test]
    fn string_events_tolerate_data_framing_and_garbage() {
        let mut state = CommandCodeState::default();
        let framed = command_code_to_openai_response(
            &json!("data: {\"type\":\"text-delta\",\"text\":\"x\"}"),
            &mut state,
            NOW,
        )
        .expect("ok");
        assert!(matches!(framed, CommandCodeOutput::Many(ref c) if c.len() == 1));
        for garbage in [
            json!(""),
            json!("[DONE]"),
            json!("data: [DONE]"),
            json!("not json"),
        ] {
            assert_eq!(
                command_code_to_openai_response(&garbage, &mut state, NOW).expect("ok"),
                CommandCodeOutput::None
            );
        }
    }
}
