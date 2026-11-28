//! Port of the pure half of `open-sse/services/emptyFailover.js`.
//!
//! A 2xx that streams **no content** must not be delivered as a successful empty
//! answer: the combo advances to the next member instead. The signal is
//! structural ("the stream ended and no content frame was ever released"), which
//! covers a Gemini `MALFORMED_FUNCTION_CALL` abort, any future flush reason that
//! carries no text, and a stream that simply dies.
//!
//! Reasoning is **not** content: a think-then-abort turn produces reasoning only
//! and must still fall through.
//!
//! | JS | Rust |
//! |---|---|
//! | `deltaHasClientContent(delta)` | [`delta_has_client_content`] |
//! | `inspectSSELine(line)` | [`inspect_sse_line`] |
//! | `scanSSEBuffer(text, state)` | [`scan_sse_buffer`] |
//! | `isNoRetryFinish(reason)` | `combo_core::is_no_retry_finish` |
//! | `peekStreamForContent` / `reconstructStream` | the server's stream replay |

use schema_translator::{
    CLAUDE_DELTA_INPUT_JSON, CLAUDE_DELTA_TEXT, CLAUDE_EVENT_CONTENT_BLOCK_DELTA,
    CLAUDE_EVENT_CONTENT_BLOCK_START, CLAUDE_EVENT_MESSAGE_DELTA, OPENAI_FINISH_CONTENT_FILTER,
    OPENAI_FINISH_LENGTH, OPENAI_FINISH_STOP, RESPONSES_EVENT_COMPLETED,
    RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA, RESPONSES_EVENT_FAILED,
    RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA, RESPONSES_EVENT_INCOMPLETE,
    RESPONSES_EVENT_OUTPUT_ITEM_ADDED, RESPONSES_EVENT_OUTPUT_ITEM_DONE,
    RESPONSES_EVENT_OUTPUT_TEXT_DELTA, RESPONSES_EVENT_OUTPUT_TEXT_DONE, RESPONSES_EVENT_PREFIX,
};
use serde_json::Value;

use formats_core::CLAUDE;

/// Running decision while scanning a stream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanState {
    pub saw_content: bool,
    pub finish_reason: Option<String>,
    /// Trailing line fragment, carried to the next chunk.
    pub pending: String,
}

/// `deltaHasClientContent(delta)` — answer text and tool calls only.
pub fn delta_has_client_content(delta: &Value) -> bool {
    if !delta.is_object() {
        return false;
    }
    match delta.get("content") {
        Some(Value::String(s)) if !s.is_empty() => return true,
        Some(Value::Array(a)) if !a.is_empty() => return true,
        _ => {}
    }
    if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
        if !calls.is_empty() {
            return true;
        }
    }
    delta
        .get("output_text")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn non_empty_str(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

/// `inspectClaudeEvent(obj)`.
fn inspect_claude_event(obj: &Value) -> (bool, Option<String>) {
    let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
    if ty == CLAUDE_EVENT_CONTENT_BLOCK_DELTA {
        let delta = obj.get("delta").unwrap_or(&Value::Null);
        let dty = delta.get("type").and_then(Value::as_str).unwrap_or("");
        let content = (dty == CLAUDE_DELTA_TEXT && non_empty_str(delta.get("text")))
            || (dty == CLAUDE_DELTA_INPUT_JSON && non_empty_str(delta.get("partial_json")));
        return (content, None);
    }
    if ty == CLAUDE_EVENT_CONTENT_BLOCK_START {
        let block = obj.get("content_block").unwrap_or(&Value::Null);
        let bty = block.get("type").and_then(Value::as_str).unwrap_or("");
        let content = bty == "tool_use" || (bty == "text" && non_empty_str(block.get("text")));
        return (content, None);
    }
    if ty == CLAUDE_EVENT_MESSAGE_DELTA {
        if let Some(stop) = obj.pointer("/delta/stop_reason").filter(|v| !v.is_null()) {
            return (
                false,
                finish_reason_core::to_openai_finish(Some(stop), &Value::String(CLAUDE.into()))
                    .and_then(|v| v.as_str().map(str::to_string)),
            );
        }
    }
    (false, None)
}

/// `inspectResponsesEvent(obj)`.
fn inspect_responses_event(obj: &Value) -> (bool, Option<String>) {
    let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
    match ty {
        RESPONSES_EVENT_OUTPUT_TEXT_DELTA
        | RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA
        | RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA => (non_empty_str(obj.get("delta")), None),
        RESPONSES_EVENT_OUTPUT_TEXT_DONE => (non_empty_str(obj.get("text")), None),
        RESPONSES_EVENT_OUTPUT_ITEM_ADDED | RESPONSES_EVENT_OUTPUT_ITEM_DONE => {
            let item_ty = obj
                .pointer("/item/type")
                .and_then(Value::as_str)
                .unwrap_or("");
            (
                matches!(item_ty, "function_call" | "custom_tool_call"),
                None,
            )
        }
        RESPONSES_EVENT_COMPLETED => (false, Some(OPENAI_FINISH_STOP.to_string())),
        RESPONSES_EVENT_INCOMPLETE => {
            let reason = obj
                .pointer("/response/incomplete_details/reason")
                .and_then(Value::as_str)
                .unwrap_or("");
            let finish = match reason {
                "content_filter" => OPENAI_FINISH_CONTENT_FILTER,
                "max_output_tokens" => OPENAI_FINISH_LENGTH,
                _ => "incomplete",
            };
            (false, Some(finish.to_string()))
        }
        RESPONSES_EVENT_FAILED => (false, Some("failed".to_string())),
        _ => (false, None),
    }
}

/// `inspectSSELine(line)` — `(has_content, finish_reason)`.
///
/// A non-data line, an unparseable one and `[DONE]` carry nothing.
pub fn inspect_sse_line(line: &str) -> (bool, Option<String>) {
    let parsed = match sse_framing_core::stream_lines::parse_sse_line(Some(line.trim_start()), None)
    {
        Some(v) => v,
        None => return (false, None),
    };
    if parsed.get("done").and_then(Value::as_bool) == Some(true) {
        return (false, None);
    }

    if let Some(ty) = parsed.get("type").and_then(Value::as_str) {
        if parsed.get("choices").and_then(Value::as_array).is_none() {
            return if ty.starts_with(RESPONSES_EVENT_PREFIX) {
                inspect_responses_event(&parsed)
            } else {
                inspect_claude_event(&parsed)
            };
        }
    }

    let mut content = false;
    let mut finish_reason = None;
    if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
        for choice in choices {
            let delta = choice
                .get("delta")
                .or_else(|| choice.get("message"))
                .unwrap_or(&Value::Null);
            if delta_has_client_content(delta) {
                content = true;
            }
            if let Some(reason) = choice.get("finish_reason").filter(|v| !v.is_null()) {
                finish_reason = reason.as_str().map(str::to_string);
            }
        }
    }
    (content, finish_reason)
}

/// `scanSSEBuffer(text, state)` — scans **complete** lines and keeps the trailing
/// fragment in `state.pending`. `saw_content` latches true.
pub fn scan_sse_buffer(text: &str, state: &mut ScanState) {
    let mut lines: Vec<&str> = text.split('\n').collect();
    state.pending = lines.pop().unwrap_or("").to_string();
    for line in lines {
        let (content, finish) = inspect_sse_line(line);
        if content {
            state.saw_content = true;
        }
        if finish.is_some() {
            state.finish_reason = finish;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn role_frame_is_not_content() {
        assert!(!delta_has_client_content(&json!({"role": "assistant"})));
    }

    #[test]
    fn reasoning_is_not_content() {
        assert!(!delta_has_client_content(
            &json!({"reasoning_content": "thinking"})
        ));
        assert!(!delta_has_client_content(&json!({"content": ""})));
        assert!(delta_has_client_content(&json!({"content": "x"})));
        assert!(delta_has_client_content(
            &json!({"content": [{"type": "text"}]})
        ));
        assert!(delta_has_client_content(
            &json!({"tool_calls": [{"id": "1"}]})
        ));
        assert!(delta_has_client_content(&json!({"output_text": "y"})));
    }

    #[test]
    fn openai_content_line_is_detected() {
        let (content, finish) =
            inspect_sse_line(r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#);
        assert!(content);
        assert_eq!(finish, None);
    }

    #[test]
    fn openai_finish_reason_is_reported() {
        let (content, finish) = inspect_sse_line(
            r#"data: {"choices":[{"delta":{},"finish_reason":"content_filter"}]}"#,
        );
        assert!(!content);
        assert_eq!(finish.as_deref(), Some("content_filter"));
    }

    #[test]
    fn claude_text_delta_counts() {
        let line =
            r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"a"}}"#;
        assert!(inspect_sse_line(line).0);
    }

    #[test]
    fn claude_stop_reason_maps_to_openai_vocabulary() {
        let line = r#"data: {"type":"message_delta","delta":{"stop_reason":"refusal"}}"#;
        let (_, finish) = inspect_sse_line(line);
        assert_eq!(finish.as_deref(), Some("content_filter"));
    }

    #[test]
    fn responses_tool_item_counts_as_content() {
        let line = r#"data: {"type":"response.output_item.added","item":{"type":"function_call"}}"#;
        assert!(inspect_sse_line(line).0);
    }

    #[test]
    fn responses_terminal_events_set_finish() {
        let (_, done) = inspect_sse_line(r#"data: {"type":"response.completed"}"#);
        assert_eq!(done.as_deref(), Some("stop"));
        let (_, incomplete) = inspect_sse_line(
            r#"data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"content_filter"}}}"#,
        );
        assert_eq!(incomplete.as_deref(), Some("content_filter"));
        let (_, failed) = inspect_sse_line(r#"data: {"type":"response.failed"}"#);
        assert_eq!(failed.as_deref(), Some("failed"));
    }

    #[test]
    fn done_and_noise_carry_nothing() {
        assert_eq!(inspect_sse_line("data: [DONE]"), (false, None));
        assert_eq!(inspect_sse_line(": keepalive"), (false, None));
        assert_eq!(inspect_sse_line("event: ping"), (false, None));
    }

    #[test]
    fn scan_keeps_the_partial_line_for_next_chunk() {
        let mut state = ScanState::default();
        scan_sse_buffer(
            r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
            &mut state,
        );
        // The only line is still unterminated, so nothing is inspected yet.
        assert!(!state.saw_content);
        assert!(state.pending.contains("content"));

        let rest = state.pending.clone();
        scan_sse_buffer(&format!("{rest}\n"), &mut state);
        assert!(state.saw_content);
        assert_eq!(state.pending, "");
    }

    #[test]
    fn scan_latches_content_and_records_finish() {
        let mut state = ScanState::default();
        scan_sse_buffer(
            "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\ndata: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n",
            &mut state,
        );
        assert!(state.saw_content);
        assert_eq!(state.finish_reason.as_deref(), Some("stop"));
    }
}
