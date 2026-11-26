//! Port of the **pure** half of `open-sse/services/emptyFailover.js`.
//!
//! Detects a streamed completion that finished without ever producing usable
//! content, so the combo handler can fall through to the next candidate instead
//! of returning a 200 that carries nothing.
//!
//! | JS | Rust |
//! |---|---|
//! | `deltaHasClientContent(delta)` | [`delta_has_client_content`] |
//! | `inspectSSELine(line)` | [`inspect_sse_line`] |
//! | `scanSSEBuffer(text, state)` | [`scan_sse_buffer`] |
//! | `isNoRetryFinish(finishReason)` | [`is_no_retry_finish`] |
//! | `peekStreamForContent` / `reconstructStream` | **not ported** — stream I/O |
//!
//! The signal is **structural**, not an enum: "the stream ended and no content
//! frame was ever released". Finish reasons appear only in the inverse — to not
//! retry a legitimately-empty content-filter block.
//!
//! # Parity notes
//!
//! - `delta.role` is deliberately **not** content: 9router emits
//!   `{role:"assistant"}` on the first frame regardless of content.
//! - Neither is `reasoning_content` / `delta.reasoning`: a think-then-abort
//!   produced reasoning only, and it must still fall through.
//! - Finish reasons are reported in the hub (OpenAI) vocabulary so
//!   `is_no_retry_finish` applies to every client format.

use serde_json::{json, Value};

use crate::stream_lines::parse_sse_line;
use finish_reason_core::to_openai_finish;
use formats_core::CLAUDE;
use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_USE, RESPONSES_ITEM_CUSTOM_TOOL_CALL,
    RESPONSES_ITEM_FUNCTION_CALL,
};
use schema_translator::finish_reasons::{
    is_no_retry_empty_finish, OPENAI_FINISH_CONTENT_FILTER, OPENAI_FINISH_LENGTH,
    OPENAI_FINISH_STOP, RESPONSES_STATUS_FAILED, RESPONSES_STATUS_INCOMPLETE,
};
use schema_translator::stream_events::{
    CLAUDE_DELTA_INPUT_JSON, CLAUDE_DELTA_TEXT, CLAUDE_EVENT_CONTENT_BLOCK_DELTA,
    CLAUDE_EVENT_CONTENT_BLOCK_START, CLAUDE_EVENT_MESSAGE_DELTA, RESPONSES_EVENT_COMPLETED,
    RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA, RESPONSES_EVENT_FAILED,
    RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA, RESPONSES_EVENT_INCOMPLETE,
    RESPONSES_EVENT_OUTPUT_ITEM_ADDED, RESPONSES_EVENT_OUTPUT_ITEM_DONE,
    RESPONSES_EVENT_OUTPUT_TEXT_DELTA, RESPONSES_EVENT_OUTPUT_TEXT_DONE, RESPONSES_EVENT_PREFIX,
};

/// `nonEmptyString(s)`.
fn non_empty_string(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
}

/// `inspect...(obj)` result: whether the line carried content, and its finish
/// reason in the hub vocabulary.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct LineInfo {
    pub content: bool,
    pub finish_reason: Option<Value>,
}

/// `deltaHasClientContent(delta)`.
pub fn delta_has_client_content(delta: Option<&Value>) -> bool {
    let Some(delta) = delta.filter(|value| value.is_object()) else {
        return false;
    };
    match delta.get("content") {
        Some(Value::String(text)) if !text.is_empty() => return true,
        Some(Value::Array(items)) if !items.is_empty() => return true,
        _ => {}
    }
    if delta
        .get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|calls| !calls.is_empty())
    {
        return true;
    }
    // Responses-style deltas occasionally carry `output_text`.
    non_empty_string(delta.get("output_text"))
}

/// `inspectClaudeEvent(obj)`.
fn inspect_claude_event(obj: &Value) -> LineInfo {
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let mut info = LineInfo::default();
    if kind == CLAUDE_EVENT_CONTENT_BLOCK_DELTA {
        let delta = obj.get("delta").unwrap_or(&Value::Null);
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
        if delta_type == CLAUDE_DELTA_TEXT && non_empty_string(delta.get("text")) {
            info.content = true;
        }
        if delta_type == CLAUDE_DELTA_INPUT_JSON && non_empty_string(delta.get("partial_json")) {
            info.content = true;
        }
    } else if kind == CLAUDE_EVENT_CONTENT_BLOCK_START {
        let block = obj.get("content_block").unwrap_or(&Value::Null);
        let block_type = block.get("type").and_then(Value::as_str).unwrap_or("");
        if block_type == CLAUDE_BLOCK_TOOL_USE {
            info.content = true;
        }
        if block_type == CLAUDE_BLOCK_TEXT && non_empty_string(block.get("text")) {
            info.content = true;
        }
    } else if kind == CLAUDE_EVENT_MESSAGE_DELTA
        && obj
            .get("delta")
            .and_then(|d| d.get("stop_reason"))
            .is_some_and(js_truthy)
    {
        // refusal → content_filter: the translator renders content_filter as
        // refusal for Claude clients.
        info.finish_reason = to_openai_finish(
            obj.get("delta").and_then(|d| d.get("stop_reason")),
            &json!(CLAUDE),
        );
    }
    info
}

/// `RESPONSES_INCOMPLETE_FINISH` — keyed by `incomplete_details.reason`.
fn responses_incomplete_finish(reason: Option<&Value>) -> &'static str {
    match reason.and_then(Value::as_str) {
        Some(RESPONSES_INCOMPLETE_REASON_CONTENT_FILTER) => OPENAI_FINISH_CONTENT_FILTER,
        Some(RESPONSES_INCOMPLETE_REASON_MAX_OUTPUT_TOKENS) => OPENAI_FINISH_LENGTH,
        _ => RESPONSES_STATUS_INCOMPLETE,
    }
}

/// `inspectResponsesEvent(obj)`.
fn inspect_responses_event(obj: &Value) -> LineInfo {
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let mut info = LineInfo::default();
    match kind {
        RESPONSES_EVENT_OUTPUT_TEXT_DELTA
        | RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA
        | RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA => {
            info.content = non_empty_string(obj.get("delta"));
        }
        RESPONSES_EVENT_OUTPUT_TEXT_DONE => {
            info.content = non_empty_string(obj.get("text"));
        }
        RESPONSES_EVENT_OUTPUT_ITEM_ADDED | RESPONSES_EVENT_OUTPUT_ITEM_DONE => {
            let item_type = obj
                .get("item")
                .and_then(|item| item.get("type"))
                .and_then(Value::as_str);
            info.content = matches!(
                item_type,
                Some(RESPONSES_ITEM_FUNCTION_CALL) | Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL)
            );
        }
        RESPONSES_EVENT_COMPLETED => {
            info.finish_reason = Some(json!(OPENAI_FINISH_STOP));
        }
        RESPONSES_EVENT_INCOMPLETE => {
            let reason = obj
                .get("response")
                .and_then(|r| r.get("incomplete_details"))
                .and_then(|d| d.get("reason"));
            info.finish_reason = Some(json!(responses_incomplete_finish(reason)));
        }
        RESPONSES_EVENT_FAILED => {
            info.finish_reason = Some(json!(RESPONSES_STATUS_FAILED));
        }
        _ => {}
    }
    info
}

/// `inspectSSELine(line)`.
pub fn inspect_sse_line(line: &str) -> LineInfo {
    let parsed = match parse_sse_line(Some(line.trim_start()), None) {
        Some(parsed) => parsed,
        None => return LineInfo::default(),
    };
    // `parsed.done` — a `[DONE]` sentinel carries nothing.
    if parsed.get("done").and_then(Value::as_bool) == Some(true) {
        return LineInfo::default();
    }

    let is_typed_event = parsed.get("type").and_then(Value::as_str).is_some()
        && !parsed.get("choices").is_some_and(Value::is_array);
    if is_typed_event {
        let kind = parsed.get("type").and_then(Value::as_str).unwrap_or("");
        return if kind.starts_with(RESPONSES_EVENT_PREFIX) {
            inspect_responses_event(&parsed)
        } else {
            inspect_claude_event(&parsed)
        };
    }

    let mut info = LineInfo::default();
    if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
        for choice in choices {
            // `choice.delta || choice.message || {}`
            let delta = choice
                .get("delta")
                .filter(|value| js_truthy(value))
                .or_else(|| choice.get("message").filter(|value| js_truthy(value)));
            if delta_has_client_content(delta) {
                info.content = true;
            }
            if choice.get("finish_reason").is_some_and(js_truthy) {
                info.finish_reason = choice.get("finish_reason").cloned();
            }
        }
    }
    info
}

/// The running decision `scanSSEBuffer` carries across chunks.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct ScanState {
    pub saw_content: bool,
    pub finish_reason: Option<Value>,
    /// The trailing fragment, still being received.
    pub pending: String,
}

/// `scanSSEBuffer(text, state)` — scans the **complete** lines only.
///
/// The trailing fragment is returned in `pending` for the caller to prepend to
/// the next chunk, exactly as the source does. `saw_content` latches true; a
/// later finish reason overwrites an earlier one.
pub fn scan_sse_buffer(text: &str, mut state: ScanState) -> ScanState {
    let mut lines: Vec<&str> = text.split('\n').collect();
    // `lines.pop()` — `split` on a trailing newline yields a final `""`, which is
    // exactly the JS behaviour.
    state.pending = lines.pop().unwrap_or("").to_string();
    for line in lines {
        let info = inspect_sse_line(line);
        if info.content {
            state.saw_content = true;
        }
        if info.finish_reason.is_some() {
            state.finish_reason = info.finish_reason;
        }
    }
    state
}

/// `isNoRetryFinish(finishReason)`.
pub fn is_no_retry_finish(finish_reason: Option<&Value>) -> bool {
    let Some(finish_reason) = finish_reason.filter(|value| js_truthy(value)) else {
        return false;
    };
    // `String(finishReason).toLowerCase()`
    let text = match finish_reason {
        Value::String(text) => text.clone(),
        other => js_number_core::js_string(other),
    };
    is_no_retry_empty_finish(&text.to_lowercase())
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `RESPONSES_INCOMPLETE_REASON` — the two spellings the peek understands.
const RESPONSES_INCOMPLETE_REASON_CONTENT_FILTER: &str = "content_filter";
const RESPONSES_INCOMPLETE_REASON_MAX_OUTPUT_TOKENS: &str = "max_output_tokens";
