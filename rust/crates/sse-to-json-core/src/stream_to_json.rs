//! Port of `open-sse/transformer/streamToJsonConverter.js` (ADR-067).
//!
//! | JS | Rust |
//! |---|---|
//! | `processSSEMessage(msg, state)` | [`process_message`] |
//! | `convertResponsesStreamToJson(stream)` | [`convert_responses_stream_to_json`] |
//!
//! One function, two halves: the streaming read loop (which the caller owns,
//! since Rust has no `ReadableStream`) and the pure state machine the loop
//! drives. Splitting them keeps the state machine testable without I/O and lets
//! the server feed it the same buffered frames its SSE reader already produces.
//!
//! # Deviations
//!
//! * **The reader is the caller's.** JS consumes a `ReadableStream`; here the
//!   conversion takes the decoded text, which is what `TextDecoder` already
//!   produced. A partial trailing frame is flushed the same way the source's
//!   `finally`-adjacent flush does.
//! * **The random fallback id is not reproduced.** `resp_${Date.now()}_${Math.random()…}`
//!   has no deterministic equivalent; the caller injects `now_ms` and gets
//!   `resp_${now_ms}`. Anything that *is* observed on the wire (the id carried by
//!   `response.created`) is reproduced exactly.

use js_number_core::{js_json_stringify, js_string};
use serde_json::{json, Map, Value};

/// The empty `usage` object `EMPTY_RESPONSE` starts from.
pub fn empty_usage() -> Value {
    json!({"input_tokens": 0, "output_tokens": 0, "total_tokens": 0})
}

/// `state` in `convertResponsesStreamToJson`.
#[derive(Debug, Clone)]
pub struct ResponsesStreamState {
    pub response_id: String,
    /// `state.created` — a `Value` because the source copies `created_at`
    /// through verbatim (`|| state.created`), and a provider may send a string.
    pub created: Value,
    pub status: String,
    pub usage: Value,
    /// `items: Map<output_index, item>` — insertion order, deduped by index.
    pub items: Vec<(i64, Value)>,
}

impl ResponsesStreamState {
    /// The source's initial `state`, with `Math.floor(Date.now() / 1000)` injected.
    pub fn new(now_ms: i64) -> Self {
        Self {
            response_id: String::new(),
            created: json!(now_ms.div_euclid(1000)),
            status: "in_progress".to_string(),
            usage: empty_usage(),
            items: Vec::new(),
        }
    }
}

/// `processSSEMessage(msg, state)` — one complete `\n\n`-delimited frame.
///
/// The source requires **both** an `event:` and a `data:` line; a frame missing
/// either is ignored entirely (which is why a bare `data:` chunk never updates
/// the state here, unlike `parseSSEToOpenAIResponse`).
pub fn process_message(msg: &str, state: &mut ResponsesStreamState) {
    if js_trim(msg).is_empty() {
        return;
    }
    let event_name = msg
        .lines()
        .find_map(|l| l.strip_prefix("event:").map(str::trim));
    let data = msg
        .lines()
        .find_map(|l| l.strip_prefix("data:").map(str::trim));
    let (Some(event_name), Some(data)) = (event_name, data) else {
        return;
    };
    if data == "[DONE]" {
        return;
    }
    let Ok(parsed) = serde_json::from_str::<Value>(data) else {
        return;
    };

    match event_name {
        "response.created" => {
            let response = parsed.get("response");
            if let Some(id) = response.and_then(|r| r.get("id")).filter(|v| js_truthy(v)) {
                state.response_id = js_string(id);
            }
            if let Some(created_at) = response
                .and_then(|r| r.get("created_at"))
                .filter(|v| js_truthy(v))
            {
                state.created = created_at.clone();
            }
        }
        "response.output_item.done" => {
            // `parsed.output_index ?? 0`
            let index = match parsed.get("output_index") {
                Some(Value::Null) | None => 0,
                Some(other) => js_number_core::js_to_number(other) as i64,
            };
            let item = parsed.get("item").cloned().unwrap_or(Value::Null);
            match state.items.iter_mut().find(|(k, _)| *k == index) {
                Some(slot) => slot.1 = item,
                None => state.items.push((index, item)),
            }
        }
        "response.completed" | "response.done" => {
            state.status = "completed".to_string();
            if let Some(usage) = parsed
                .get("response")
                .and_then(|r| r.get("usage"))
                .filter(|v| js_truthy(v))
            {
                let field = |key: &str| {
                    usage
                        .get(key)
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!(0))
                };
                state.usage = json!({
                    "input_tokens": field("input_tokens"),
                    "output_tokens": field("output_tokens"),
                    "total_tokens": field("total_tokens"),
                });
            }
        }
        "response.failed" => state.status = "failed".to_string(),
        _ => {}
    }
}

/// The `output[]` the source rebuilds from `items`: every index from 0 to the
/// highest present, a missing one filled with an empty assistant message.
pub fn build_output(state: &ResponsesStreamState) -> Vec<Value> {
    let max_index = state.items.iter().map(|(k, _)| *k).max();
    let Some(max_index) = max_index else {
        return Vec::new();
    };
    (0..=max_index)
        .map(|i| {
            state
                .items
                .iter()
                .find(|(k, _)| *k == i)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| json!({"type": "message", "content": [], "role": "assistant"}))
        })
        .collect()
}

/// `convertResponsesStreamToJson(stream)`.
///
/// `raw_sse` is the decoded body. The source returns a fixed failure body when
/// the stream is not readable at all; that branch is the caller's to detect, so
/// this takes the text. A stream that yields no events still answers the
/// `in_progress` default, exactly as the source's unmodified state does.
pub fn convert_responses_stream_to_json(raw_sse: &str, now_ms: i64) -> Value {
    let mut state = ResponsesStreamState::new(now_ms);
    let mut buffer = String::new();

    for chunk in raw_sse.split_inclusive("\n\n") {
        buffer.push_str(chunk);
        while let Some(idx) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..idx + 2).collect();
            process_message(&frame, &mut state);
        }
    }
    // The last event may not end with `\n\n`.
    if !js_trim(&buffer).is_empty() {
        process_message(&buffer, &mut state);
    }

    let id = if state.response_id.is_empty() {
        format!("resp_{now_ms}")
    } else {
        state.response_id.clone()
    };
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("object".into(), json!("response"));
    out.insert("created_at".into(), state.created.clone());
    out.insert("status".into(), json!(state.status));
    out.insert("output".into(), Value::Array(build_output(&state)));
    out.insert("usage".into(), state.usage.clone());
    Value::Object(out)
}

/// The fixed body the source returns when `stream.getReader` is unavailable.
pub fn unreadable_stream_body(now_ms: i64) -> Value {
    json!({
        "id": format!("resp_{now_ms}"),
        "object": "response",
        "created_at": now_ms.div_euclid(1000),
        "status": "failed",
        "output": [],
        "usage": empty_usage(),
    })
}

/// `String.prototype.trim()` — the JS whitespace set, via the shared helper.
fn js_trim(s: &str) -> &str {
    utils_js_trim(s)
}

/// Local trim that matches `String.prototype.trim()` (WhiteSpace + LineTerminator).
fn utils_js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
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

/// `JSON.stringify` with JS number text — used by the crosscheck example only.
pub fn stringify(value: &Value) -> String {
    js_json_stringify(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn sse(frames: &[(&str, Value)]) -> String {
        frames
            .iter()
            .map(|(e, d)| format!("event: {e}\ndata: {}\n\n", js_json_stringify(d)))
            .collect()
    }

    #[test]
    fn created_and_completed_carry_id_usage_and_items() {
        let raw = sse(&[
            (
                "response.created",
                json!({"type": "response.created", "response": {"id": "resp_abc", "created_at": 99}}),
            ),
            (
                "response.output_item.done",
                json!({"type": "response.output_item.done", "output_index": 0,
                       "item": {"type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": "hi"}]}}),
            ),
            (
                "response.completed",
                json!({"type": "response.completed", "response": {
                    "usage": {"input_tokens": 3, "output_tokens": 2, "total_tokens": 5}}}),
            ),
        ]);
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["id"], json!("resp_abc"));
        assert_eq!(out["created_at"], json!(99));
        assert_eq!(out["status"], json!("completed"));
        assert_eq!(out["output"][0]["content"][0]["text"], json!("hi"));
        assert_eq!(
            out["usage"],
            json!({"input_tokens": 3, "output_tokens": 2, "total_tokens": 5})
        );
    }

    #[test]
    fn missing_indices_are_filled_with_an_empty_message() {
        let raw = sse(&[
            (
                "response.output_item.done",
                json!({"output_index": 0, "item": {"type": "message", "content": [{"text": "a"}]}}),
            ),
            (
                "response.output_item.done",
                json!({"output_index": 2, "item": {"type": "message", "content": [{"text": "c"}]}}),
            ),
        ]);
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["output"].as_array().unwrap().len(), 3);
        assert_eq!(
            out["output"][1],
            json!({"type": "message", "content": [], "role": "assistant"})
        );
    }

    #[test]
    fn a_failed_event_sets_failed_and_a_bare_data_frame_is_ignored() {
        let raw = format!(
            "data: {}\n\nevent: response.failed\ndata: {{\"type\":\"response.failed\"}}\n\n",
            js_json_stringify(&json!({"output_index": 0, "item": {"x": 1}}))
        );
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["status"], json!("failed"));
        // The bare `data:` frame carried no `event:` line, so it updated nothing.
        assert!(out["output"].as_array().unwrap().is_empty());
    }

    #[test]
    fn an_empty_stream_keeps_the_in_progress_default() {
        let out = convert_responses_stream_to_json("", NOW);
        assert_eq!(out["status"], json!("in_progress"));
        assert_eq!(out["id"], json!(format!("resp_{NOW}")));
        assert_eq!(out["output"], json!([]));
    }

    #[test]
    fn the_trailing_frame_without_a_blank_line_is_flushed() {
        let raw = format!(
            "event: response.created\ndata: {}",
            js_json_stringify(&json!({"response": {"id": "resp_tail"}}))
        );
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["id"], json!("resp_tail"));
    }

    #[test]
    fn a_falsy_created_at_keeps_the_initial_value_and_a_string_is_kept_verbatim() {
        // `parsed.response?.created_at || state.created` — 0 is falsy, so the
        // injected clock's value stays.
        let raw = sse(&[(
            "response.created",
            json!({"response": {"id": "r", "created_at": 0}}),
        )]);
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["created_at"], json!(NOW / 1000));

        // A non-empty string is truthy and is copied through unchanged.
        let raw = sse(&[(
            "response.created",
            json!({"response": {"id": "r", "created_at": "nope"}}),
        )]);
        let out = convert_responses_stream_to_json(&raw, NOW);
        assert_eq!(out["created_at"], json!("nope"));
    }
}
