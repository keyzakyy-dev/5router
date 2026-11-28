//! Port of the **decoding** half of Cursor's response path:
//! `readCursorFrame` (`open-sse/executors/cursor.js`) and
//! `extractTextFromResponse` (`open-sse/utils/cursorProtobuf.js`).
//!
//! A ConnectRPC response is a sequence of `flags|len|payload` frames. Each
//! payload is a protobuf message whose field 1 is a tool call and field 2 is a
//! text/thinking chunk. Anything else is ignored, which is what keeps a protocol
//! addition from breaking the stream.
//!
//! # Why errors are values
//!
//! The source returns `{ error }` and lets the caller decide whether to treat it
//! as terminal (content already emitted) or as the whole answer (nothing yet).
//! [`decode_payload`] returns the same shape so the caller keeps that decision.

use crate::protobuf::{decode_message, FieldValue};

/// One decoded response frame.
#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    /// `{ status: "ok" }` with a decompressed payload.
    Payload(Vec<u8>),
    /// A frame that could not be decompressed — the source's `"skip"`.
    Skip,
    /// Not enough bytes for a whole frame yet (`"done"`).
    Done,
}

/// `readCursorFrame(buffer, offset)` — the source's frame reader.
///
/// `gzip` is passed in rather than linked so this crate stays dependency-light;
/// the caller supplies `flate2`-backed decompression when it has it.
pub fn read_cursor_frame<F>(buffer: &[u8], offset: usize, gunzip: &F) -> (Frame, usize)
where
    F: Fn(&[u8]) -> Option<Vec<u8>>,
{
    if offset + 5 > buffer.len() {
        return (Frame::Done, offset);
    }
    let flags = buffer[offset];
    let length = u32::from_be_bytes([
        buffer[offset + 1],
        buffer[offset + 2],
        buffer[offset + 3],
        buffer[offset + 4],
    ]) as usize;
    let end = offset + 5 + length;
    if end > buffer.len() {
        return (Frame::Done, offset);
    }
    let raw = &buffer[offset + 5..end];
    let payload = if flags & 0x01 != 0 {
        match gunzip(raw) {
            Some(bytes) => bytes,
            None => return (Frame::Skip, end),
        }
    } else {
        raw.to_vec()
    };
    (Frame::Payload(payload), end)
}

/// One piece of a Cursor response.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Extracted {
    pub text: Option<String>,
    pub thinking: Option<String>,
    pub tool_call: Option<ToolCall>,
    pub error: Option<String>,
}

/// `extractToolCall(toolCallData)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolCall {
    pub tool_call_id: String,
    pub name: String,
    pub raw_args: String,
    pub is_last: bool,
}

// `StreamUnifiedChatResponse` field numbers.
const F_TOOL_CALL: u32 = 1;
const F_RESPONSE: u32 = 2;
const F_TOOL_ID: u32 = 3;
const F_TOOL_NAME: u32 = 9;
const F_TOOL_RAW_ARGS: u32 = 10;
const F_TOOL_IS_LAST: u32 = 11;
const F_TOOL_MCP_PARAMS: u32 = 27;
const F_MCP_TOOLS_LIST: u32 = 1;
const F_MCP_NESTED_NAME: u32 = 1;
const F_RESPONSE_TEXT: u32 = 1;
const F_THINKING: u32 = 25;
const F_THINKING_TEXT: u32 = 1;

fn first_bytes(fields: &[(u32, Vec<FieldValue>)], field: u32) -> Option<Vec<u8>> {
    fields
        .iter()
        .find(|(num, _)| *num == field)
        .and_then(|(_, values)| values.first())
        .and_then(|v| v.bytes().map(<[u8]>::to_vec))
}

fn first_u64(fields: &[(u32, Vec<FieldValue>)], field: u32) -> Option<u64> {
    fields
        .iter()
        .find(|(num, _)| *num == field)
        .and_then(|(_, values)| values.first())
        .and_then(|v| v.as_u64())
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).to_string()
}

/// `extractToolCall(toolCallData)`.
pub fn extract_tool_call(data: &[u8]) -> Option<ToolCall> {
    let fields = decode_message(data);
    let tool_call_id = first_bytes(&fields, F_TOOL_ID)
        .map(|b| text(&b))
        // Cursor returns a multi-line id; only the first line is the call id.
        .map(|full| full.split('\n').next().unwrap_or("").to_string())
        .unwrap_or_default();
    let mut name = first_bytes(&fields, F_TOOL_NAME)
        .map(|b| text(&b))
        .unwrap_or_default();
    let is_last = first_u64(&fields, F_TOOL_IS_LAST).is_some_and(|v| v != 0);
    let mut raw_args = String::new();

    // The real tool lives in the nested MCP params.
    if let Some(mcp_bytes) = first_bytes(&fields, F_TOOL_MCP_PARAMS) {
        let mcp = decode_message(&mcp_bytes);
        if let Some(tool_bytes) = first_bytes(&mcp, F_MCP_TOOLS_LIST) {
            let tool = decode_message(&tool_bytes);
            if name.is_empty() {
                if let Some(nested) = first_bytes(&tool, F_MCP_NESTED_NAME) {
                    name = text(&nested);
                }
            }
            if let Some(params) = first_bytes(&tool, 3) {
                raw_args = text(&params);
            }
        }
    }

    if let Some(args) = first_bytes(&fields, F_TOOL_RAW_ARGS) {
        if raw_args.is_empty() {
            raw_args = text(&args);
        }
    }

    if name.is_empty() && tool_call_id.is_empty() {
        return None;
    }
    Some(ToolCall {
        tool_call_id,
        name,
        raw_args,
        is_last,
    })
}

/// `extractTextAndThinking(responseData)`.
fn extract_text_and_thinking(data: &[u8]) -> (Option<String>, Option<String>) {
    let nested = decode_message(data);
    let response_text = first_bytes(&nested, F_RESPONSE_TEXT).map(|b| text(&b));
    let thinking = first_bytes(&nested, F_THINKING).and_then(|bytes| {
        let thinking_msg = decode_message(&bytes);
        first_bytes(&thinking_msg, F_THINKING_TEXT).map(|b| text(&b))
    });
    (response_text, thinking)
}

/// `extractTextFromResponse(payload)`.
pub fn decode_payload(payload: &[u8]) -> Extracted {
    let fields = decode_message(payload);

    if fields.iter().any(|(num, _)| *num == F_TOOL_CALL) {
        if let Some(bytes) = first_bytes(&fields, F_TOOL_CALL) {
            if let Some(tool_call) = extract_tool_call(&bytes) {
                return Extracted {
                    tool_call: Some(tool_call),
                    ..Extracted::default()
                };
            }
        }
    }

    if fields.iter().any(|(num, _)| *num == F_RESPONSE) {
        if let Some(bytes) = first_bytes(&fields, F_RESPONSE) {
            let (text, thinking) = extract_text_and_thinking(&bytes);
            if text.is_some() || thinking.is_some() {
                return Extracted {
                    text,
                    thinking,
                    ..Extracted::default()
                };
            }
        }
    }

    Extracted::default()
}

/// A JSON error frame, in the shape `createErrorResponse` inspects.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameError {
    pub message: String,
    pub rate_limited: bool,
    pub code: String,
}

/// `createErrorResponse(jsonError)` — the message/rate-limit choice only; the
/// HTTP response itself is the caller's.
pub fn parse_error_frame(payload: &[u8]) -> Option<FrameError> {
    if payload.first() != Some(&b'{') {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(payload).ok()?;
    let error = json.get("error")?;
    let detail = error
        .get("details")
        .and_then(serde_json::Value::as_array)
        .and_then(|d| d.first())
        .and_then(|d| d.get("debug"))
        .and_then(|d| d.get("details"));
    let message = detail
        .and_then(|d| d.get("title"))
        .or_else(|| detail.and_then(|d| d.get("detail")))
        .or_else(|| error.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("API Error")
        .to_string();
    Some(FrameError {
        message,
        rate_limited: error.get("code").and_then(serde_json::Value::as_str)
            == Some("resource_exhausted"),
        code: detail
            .and_then(|d| d.get("error"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown")
            .to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8];
        out.extend((payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn ld(field: u32, data: &[u8]) -> Vec<u8> {
        let mut out = crate::protobuf_encode::encode_varint(((field as u64) << 3) | 2);
        out.extend(crate::protobuf_encode::encode_varint(data.len() as u64));
        out.extend_from_slice(data);
        out
    }

    #[test]
    fn a_frame_round_trips() {
        let bytes = frame(&[1, 2, 3]);
        let (parsed, offset) = read_cursor_frame(&bytes, 0, &|_| None);
        assert_eq!(parsed, Frame::Payload(vec![1, 2, 3]));
        assert_eq!(offset, bytes.len());
    }

    #[test]
    fn a_short_buffer_is_done_not_an_error() {
        let (parsed, offset) = read_cursor_frame(&[0, 0, 0], 0, &|_| None);
        assert_eq!(parsed, Frame::Done);
        assert_eq!(offset, 0);
    }

    #[test]
    fn an_incomplete_frame_is_done() {
        let mut bytes = frame(&[1, 2, 3]);
        bytes.pop();
        assert_eq!(read_cursor_frame(&bytes, 0, &|_| None).0, Frame::Done);
    }

    #[test]
    fn a_gzip_flag_runs_the_decompressor() {
        let mut bytes = vec![0x01];
        bytes.extend((3u32).to_be_bytes());
        bytes.extend_from_slice(&[9, 9, 9]);
        let (parsed, _) = read_cursor_frame(&bytes, 0, &|raw| Some(raw.to_vec()));
        assert_eq!(parsed, Frame::Payload(vec![9, 9, 9]));
        // A decompressor that fails makes the frame a skip.
        assert_eq!(read_cursor_frame(&bytes, 0, &|_| None).0, Frame::Skip);
    }

    #[test]
    fn a_text_response_decodes() {
        let response = ld(F_RESPONSE_TEXT, b"hello");
        let payload = ld(F_RESPONSE, &response);
        let out = decode_payload(&payload);
        assert_eq!(out.text.as_deref(), Some("hello"));
        assert!(out.error.is_none());
    }

    #[test]
    fn a_thinking_response_decodes() {
        let thinking = ld(F_THINKING_TEXT, b"ponder");
        let response = ld(F_THINKING, &thinking);
        let payload = ld(F_RESPONSE, &response);
        let out = decode_payload(&payload);
        assert_eq!(out.thinking.as_deref(), Some("ponder"));
        assert!(out.text.is_none());
    }

    #[test]
    fn a_tool_call_decodes_with_its_nested_name() {
        let nested_tool = {
            let mut t = ld(F_MCP_NESTED_NAME, b"Read");
            t.extend(ld(3, br#"{"path":"a"}"#));
            t
        };
        let mcp = ld(F_MCP_TOOLS_LIST, &nested_tool);
        let mut call = ld(F_TOOL_ID, b"call-1\nmc_model");
        call.extend(ld(F_TOOL_MCP_PARAMS, &mcp));
        call.extend(crate::protobuf_encode::encode_varint_field(
            F_TOOL_IS_LAST,
            1,
        ));
        let payload = ld(F_TOOL_CALL, &call);

        let out = decode_payload(&payload);
        let tool_call = out.tool_call.expect("tool call");
        assert_eq!(tool_call.tool_call_id, "call-1");
        assert_eq!(tool_call.name, "Read");
        assert_eq!(tool_call.raw_args, r#"{"path":"a"}"#);
        assert!(tool_call.is_last);
    }

    #[test]
    fn an_unknown_payload_decodes_to_nothing() {
        assert_eq!(decode_payload(&ld(99, b"x")), Extracted::default());
    }

    #[test]
    fn a_json_error_frame_is_recognised() {
        let payload = br#"{"error":{"message":"boom","code":"resource_exhausted"}}"#;
        let parsed = parse_error_frame(payload).expect("error");
        assert_eq!(parsed.message, "boom");
        assert!(parsed.rate_limited);
        // A non-JSON payload is not an error frame.
        assert!(parse_error_frame(&[0x0a, 0x00]).is_none());
    }

    #[test]
    fn a_nested_detail_message_wins_over_the_top_one() {
        let payload = br#"{"error":{"message":"top","details":[{"debug":{"details":{"title":"deep","error":"rate_limited"}}}]}}"#;
        let parsed = parse_error_frame(payload).expect("error");
        assert_eq!(parsed.message, "deep");
        assert_eq!(parsed.code, "rate_limited");
    }
}
