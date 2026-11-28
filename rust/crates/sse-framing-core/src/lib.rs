//! Port of `open-sse/utils/streamHelpers.js` and
//! `open-sse/utils/responsesStreamHelpers.js` — both files in full.
//!
//! Framing (`formatSSE` with its `cleanUsagePayload` helper,
//! `getOpenAIResponsesEventName`, `isOpenAIResponsesTerminalEvent`,
//! `formatIncompleteOpenAIResponsesStreamFailure`, and the string half of
//! `buildAbortedResponsesTerminalBytes`) lives here (ADR-046). The line half
//! (`parseSSELine`, `hasValuableContent`, `ensureStreamToolCallIds`,
//! `fixInvalidId`, `buildStreamErrorBytes`) lives in [`stream_lines`] (ADR-057).
//!
//! **Not ported:** every `TextEncoder.encode` — the caller owns its byte buffer.

pub mod empty_failover;
pub mod stream_lines;

use formats_core::{CLAUDE, OPENAI_RESPONSES};
use serde_json::{Map, Value};

/// `SSE_DONE` (`open-sse/utils/sseConstants.js`), duplicated here rather than
/// pulling `utils-core` in for one string (ADR-046).
pub const SSE_DONE: &str = "data: [DONE]\n\n";

/// `cleanUsagePayload(payload)` — drops a `usage: null` key and a
/// `usage.perf_metrics: null` key, recursing into `response`.
///
/// Key order is preserved (`serde_json` with `preserve_order`), and the
/// recursion only replaces `response` when the child actually changed — the
/// source compares by reference, which is observationally identical.
fn clean_usage_payload(payload: &Value) -> Value {
    let Value::Object(obj) = payload else {
        // `!payload || typeof payload !== "object" || Array.isArray(payload)`
        return payload.clone();
    };

    let mut cleaned = obj.clone();
    if let Some(usage) = obj.get("usage") {
        if usage.is_null() {
            // `delete` shifts the rest down; `Map::remove` is `swap_remove`
            // under `preserve_order` and would move the last key here, changing
            // the frame's byte order.
            cleaned.shift_remove("usage");
        } else if let Value::Object(usage_obj) = usage {
            if usage_obj.get("perf_metrics").is_some_and(Value::is_null) {
                let mut without_perf = usage_obj.clone();
                without_perf.shift_remove("perf_metrics");
                cleaned.insert("usage".into(), Value::Object(without_perf));
            }
        }
    }

    if let Some(response @ Value::Object(_)) = cleaned.get("response") {
        let cleaned_response = clean_usage_payload(response);
        if &cleaned_response != response {
            cleaned.insert("response".into(), cleaned_response);
        }
    }

    Value::Object(cleaned)
}

/// `formatSSE(data, sourceFormat)`.
///
/// Branches in source order:
///
/// 1. `null`/`undefined` → `"data: null\n\n"`;
/// 2. a truthy `done` → `"data: [DONE]\n\n"`;
/// 3. both `event` and `data` present → `event: …\ndata: …\n\n` (JSON of the
///    cleaned `data`);
/// 4. otherwise `data: …\n\n`, with the Claude `event:` line only when the
///    source format is Claude **and** the payload carries a truthy `type`.
///
/// `data: Option<&Value>` — `None` is JS `null`/`undefined`.
pub fn format_sse(data: Option<&Value>, source_format: &str) -> String {
    let Some(data) = data else {
        return "data: null\n\n".to_string();
    };

    // `if (data && data.done)` — an object with a truthy `done`.
    if let Value::Object(obj) = data {
        if obj.get("done").is_some_and(js_truthy) {
            return SSE_DONE.to_string();
        }
        // `if (data && data.event && data.data)`
        let has_event = obj.get("event").is_some_and(js_truthy);
        let has_data = obj.get("data").is_some_and(js_truthy);
        if has_event && has_data {
            let event = obj.get("event").expect("checked above");
            let inner = obj.get("data").expect("checked above");
            let cleaned = clean_usage_payload(inner);
            return format!(
                "event: {}\ndata: {}\n\n",
                js_string(event),
                json_text(&cleaned)
            );
        }
    }

    let cleaned = clean_usage_payload(data);
    if source_format == CLAUDE {
        if let Value::Object(obj) = &cleaned {
            if obj.get("type").is_some_and(js_truthy) {
                return format!(
                    "event: {}\ndata: {}\n\n",
                    js_string(obj.get("type").expect("checked above")),
                    json_text(&cleaned)
                );
            }
        }
    }

    format!("data: {}\n\n", json_text(&cleaned))
}

/// `JSON.stringify(value)` — `js-number-core`'s serializer, because
/// `serde_json`'s differs on numbers: it emits `-0.0` where JS writes `0`, and
/// `1.0` where JS writes `1`. A frame is a byte contract, so the difference is
/// observable (caught by the `big-numbers` crosscheck case).
fn json_text(value: &Value) -> String {
    js_number_core::js_json_stringify(value)
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` — what a template literal interpolates.
fn js_string(v: &Value) -> String {
    js_number_core::js_string(v)
}

// ---------------------------------------------------------------------------
// responsesStreamHelpers.js
// ---------------------------------------------------------------------------

const TERMINAL_EVENTS: [&str; 4] = [
    "response.completed",
    "response.done",
    "response.failed",
    "error",
];

/// `getOpenAIResponsesEventName(eventName, chunk)`.
///
/// `event_name` is `Option<&str>`: `None` is JS `null`/`undefined`, and an
/// empty string is falsy too.
pub fn get_openai_responses_event_name<'a>(
    event_name: Option<&'a str>,
    chunk: Option<&'a Value>,
) -> Option<String> {
    if let Some(name) = event_name.filter(|s| !s.is_empty()) {
        return Some(name.to_string());
    }
    match chunk?.get("type")? {
        Value::String(s) => Some(s.clone()),
        // `typeof chunk.type === "string"` — a non-string type falls through to null.
        _ => None,
    }
}

/// `isOpenAIResponsesTerminalEvent(eventName, chunk)`.
pub fn is_openai_responses_terminal_event(event_name: Option<&str>, chunk: Option<&Value>) -> bool {
    if let Some(name) = get_openai_responses_event_name(event_name, chunk) {
        if TERMINAL_EVENTS.contains(&name.as_str()) {
            return true;
        }
    }
    matches!(
        chunk.and_then(|c| c.get("response")).and_then(|r| r.get("status")),
        Some(Value::String(s)) if s == "completed" || s == "failed"
    )
}

/// `formatIncompleteOpenAIResponsesStreamFailure()`.
///
/// `now_ms` is `Date.now()` for the `resp_` id (injected per ADR-008 rule 5).
pub fn format_incomplete_openai_responses_stream_failure(now_ms: i64) -> String {
    let mut response = Map::new();
    response.insert("id".into(), Value::String(format!("resp_{now_ms}")));
    response.insert("status".into(), Value::String("failed".into()));
    let mut error = Map::new();
    error.insert("type".into(), Value::String("stream_error".into()));
    error.insert("code".into(), Value::String("stream_disconnected".into()));
    error.insert(
        "message".into(),
        Value::String("stream closed before response.completed".into()),
    );
    response.insert("error".into(), Value::Object(error));
    let mut data = Map::new();
    data.insert("type".into(), Value::String("response.failed".into()));
    data.insert("response".into(), Value::Object(response));
    let mut wrapper = Map::new();
    wrapper.insert("event".into(), Value::String("response.failed".into()));
    wrapper.insert("data".into(), Value::Object(data));

    format_sse(Some(&Value::Object(wrapper)), OPENAI_RESPONSES)
}

/// The string half of `buildAbortedResponsesTerminalBytes()` — the caller
/// encodes it (`TextEncoder` in JS, `bytes` in Rust).
pub fn build_aborted_responses_terminal_text(now_ms: i64) -> String {
    format!(
        "{}data: [DONE]\n\n",
        format_incomplete_openai_responses_stream_failure(now_ms)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use formats_core::OPENAI;
    use serde_json::json;

    #[test]
    fn null_and_done_frames() {
        assert_eq!(format_sse(None, "openai"), "data: null\n\n");
        assert_eq!(
            format_sse(Some(&json!({"done": true})), "openai"),
            "data: [DONE]\n\n"
        );
        // A falsy `done` is not the sentinel.
        assert_eq!(
            format_sse(Some(&json!({"done": false, "a": 1})), "openai"),
            "data: {\"done\":false,\"a\":1}\n\n"
        );
    }

    #[test]
    fn event_and_data_use_the_event_line() {
        let out = format_sse(
            Some(&json!({"event": "response.failed", "data": {"type": "x"}})),
            "openai-responses",
        );
        assert_eq!(out, "event: response.failed\ndata: {\"type\":\"x\"}\n\n");
    }

    #[test]
    fn event_without_truthy_data_falls_through() {
        // `data.data` must be truthy; `null` and `0` and `""` are not.
        for falsy in [json!(null), json!(0), json!(""), json!(false)] {
            let out = format_sse(
                Some(&json!({"event": "e", "data": falsy.clone()})),
                "openai",
            );
            assert!(
                out.starts_with("data: "),
                "unexpected framing for {falsy}: {out}"
            );
        }
    }

    #[test]
    fn claude_type_becomes_an_event_line() {
        let out = format_sse(
            Some(&json!({"type": "content_block_delta", "x": 1})),
            CLAUDE,
        );
        assert_eq!(
            out,
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"x\":1}\n\n"
        );
        // Not Claude → plain data line.
        assert_eq!(
            format_sse(Some(&json!({"type": "content_block_delta"})), "openai"),
            "data: {\"type\":\"content_block_delta\"}\n\n"
        );
    }

    #[test]
    fn nested_null_usage_keys_are_dropped() {
        let out = format_sse(
            Some(&json!({
                "response": {
                    "usage": null,
                    "id": "r",
                },
                "z": 1,
            })),
            OPENAI_RESPONSES,
        );
        // Key order preserved; `usage` gone from the nested object.
        assert_eq!(out, "data: {\"response\":{\"id\":\"r\"},\"z\":1}\n\n");
    }

    #[test]
    fn null_perf_metrics_is_dropped_inside_usage() {
        let out = format_sse(
            Some(&json!({"usage": {"perf_metrics": null, "tokens": 5}})),
            "openai",
        );
        assert_eq!(out, "data: {\"usage\":{\"tokens\":5}}\n\n");
    }

    #[test]
    fn deleting_usage_keeps_the_remaining_key_order() {
        // `delete o.usage` on `{usage, a, b}` leaves `{a, b}`; a swap_remove
        // would emit `{b, a}`. Caught by `formatSSE`'s byte comparison.
        let out = format_sse(Some(&json!({"usage": null, "a": 1, "b": 2})), OPENAI);
        assert_eq!(out, "data: {\"a\":1,\"b\":2}\n\n");
    }

    #[test]
    fn non_null_usage_and_perf_metrics_are_kept() {
        let out = format_sse(
            Some(&json!({"usage": {"perf_metrics": {"x": 1}, "tokens": 5}})),
            "openai",
        );
        assert_eq!(
            out,
            "data: {\"usage\":{\"perf_metrics\":{\"x\":1},\"tokens\":5}}\n\n"
        );
    }

    #[test]
    fn terminal_event_names_and_statuses() {
        for name in TERMINAL_EVENTS {
            assert!(
                is_openai_responses_terminal_event(Some(name), None),
                "{name}"
            );
        }
        assert!(is_openai_responses_terminal_event(
            None,
            Some(&json!({"type": "error"}))
        ));
        assert!(is_openai_responses_terminal_event(
            Some("response.created"),
            Some(&json!({"response": {"status": "completed"}}))
        ));
        assert!(!is_openai_responses_terminal_event(
            Some("response.created"),
            Some(&json!({"response": {"status": "in_progress"}}))
        ));
        assert!(!is_openai_responses_terminal_event(None, None));
    }

    #[test]
    fn event_name_falls_back_to_chunk_type_only_when_a_string() {
        assert_eq!(
            get_openai_responses_event_name(None, Some(&json!({"type": "response.done"})))
                .as_deref(),
            Some("response.done")
        );
        assert_eq!(
            get_openai_responses_event_name(Some("x"), Some(&json!({"type": "y"}))).as_deref(),
            Some("x")
        );
        // Falsy eventName then non-string type → null.
        assert_eq!(
            get_openai_responses_event_name(Some(""), Some(&json!({"type": 5}))),
            None
        );
    }

    #[test]
    fn incomplete_failure_frame_matches_the_source_shape() {
        let out = format_incomplete_openai_responses_stream_failure(1_700_000_000_000);
        assert_eq!(
            out,
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1700000000000\",\"status\":\"failed\",\"error\":{\"type\":\"stream_error\",\"code\":\"stream_disconnected\",\"message\":\"stream closed before response.completed\"}}}\n\n"
        );
        assert_eq!(
            build_aborted_responses_terminal_text(1),
            format!(
                "{}data: [DONE]\n\n",
                format_incomplete_openai_responses_stream_failure(1)
            )
        );
    }
}

// ---------------------------------------------------------------------------
// sse.js — the two frame builders
// ---------------------------------------------------------------------------

/// `sseChunk(data)` — `"data: <json>\n\n"`.
pub fn sse_chunk(data: &Value) -> String {
    format!("data: {}\n\n", js_number_core::js_json_stringify(data))
}

/// `chatChunkSse({id, created, model, delta, finishReason})`.
///
/// Key order is the contract: `id, object, created, model, choices`, and the
/// choice is `{index, delta, finish_reason}`.
pub fn chat_chunk_sse(
    id: &Value,
    created: &Value,
    model: &Value,
    delta: &Value,
    finish_reason: Option<&Value>,
) -> String {
    let mut frame = serde_json::Map::new();
    frame.insert("id".into(), id.clone());
    frame.insert(
        "object".into(),
        Value::String("chat.completion.chunk".into()),
    );
    frame.insert("created".into(), created.clone());
    frame.insert("model".into(), model.clone());
    frame.insert(
        "choices".into(),
        Value::Array(vec![serde_json::json!({
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason.cloned().unwrap_or(Value::Null),
        })]),
    );
    sse_chunk(&Value::Object(frame))
}

#[cfg(test)]
mod sse_builder_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sse_chunk_wraps_json_with_js_number_text() {
        assert_eq!(
            sse_chunk(&json!({"a": 1.0, "b": -0.0})),
            "data: {\"a\":1,\"b\":0}\n\n"
        );
    }

    #[test]
    fn chat_chunk_key_order_is_the_contract() {
        let frame = chat_chunk_sse(
            &json!("c1"),
            &json!(1700000000),
            &json!("m"),
            &json!({"content": "hi"}),
            Some(&json!("stop")),
        );
        assert_eq!(
            frame,
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1700000000,\
             \"model\":\"m\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\
             \"finish_reason\":\"stop\"}]}\n\n"
        );
    }

    #[test]
    fn a_null_finish_reason_is_written_not_omitted() {
        let frame = chat_chunk_sse(&json!("c"), &json!(1), &json!("m"), &json!({}), None);
        assert!(frame.contains("\"finish_reason\":null"), "{frame}");
    }
}
