//! `open-sse/executors/bedrock.js` — the pure half: URL, body transform, header
//! set, and the EventStream→SSE frame decoder.
//!
//! | JS | Rust |
//! |---|---|
//! | `buildUrl(model, stream, …)` | [`build_url`] |
//! | `transformRequest` | [`transform_request`] |
//! | `buildHeaders` | [`build_headers`] |
//! | the `eventStreamToSse` decode loop | [`BedrockFrameDecoder`] |
//! | `redactSignedHeaders` | [`redact_signed_headers`] |
//!
//! # What is not here
//!
//! The HTTP round trip, the signing call and the SSE response body: those need
//! the request's clock, client and proxy, so they live in `routes/chat`. This
//! crate answers "which URL, which body, which frames" without I/O.
//!
//! # Why the family check is not cosmetic
//!
//! A Bedrock model id from the wrong family sails through the URL builder and
//! then fails mid-stream — after the call has been billed. Rejecting it up front
//! is the source's behaviour and is preserved here.

use base64::Engine as _;
use config_core::aws::{
    BEDROCK_ANTHROPIC_VERSION, BEDROCK_CHUNK_EVENT_NAME, BEDROCK_INVOKE_PATH, BEDROCK_STREAM_PATH,
    BEDROCK_TERMINAL_EVENT_TYPE,
};
use serde_json::{json, Map, Value};

/// Which wire shape this Bedrock provider entry speaks (`config.format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireFormat {
    /// Anthropic Messages verbatim, pinned with `anthropic_version`.
    Claude,
    /// OpenAI Chat Completions (xAI's Grok on Bedrock).
    OpenAi,
}

impl WireFormat {
    /// The registry declares the format; anything unexpected keeps the generic
    /// OpenAI shape, as the source's `|| FORMATS.OPENAI` does.
    pub fn from_config(format: Option<&str>) -> Self {
        match format {
            Some("claude") => WireFormat::Claude,
            _ => WireFormat::OpenAi,
        }
    }

    fn family_matches(self, model: &str) -> bool {
        // `/(^|[./])anthropic\./` and `/(^|[./])xai\./`
        let needle = match self {
            WireFormat::Claude => "anthropic.",
            WireFormat::OpenAi => "xai.",
        };
        model.match_indices(needle).any(|(index, _)| {
            index == 0 || matches!(model.as_bytes().get(index - 1), Some(b'.') | Some(b'/'))
        })
    }

    fn family_hint(self) -> &'static str {
        match self {
            WireFormat::Claude => {
                "an Anthropic model, e.g. \"us.anthropic.claude-sonnet-4-5-20250929-v1:0\""
            }
            WireFormat::OpenAi => "an xAI model, e.g. \"us.xai.grok-4.6\"",
        }
    }
}

/// `buildUrl(model, stream, 0, credentials)` — `None` when the model belongs to
/// another family (the source throws that message).
///
/// The model id is escaped **once** here; SigV4 escapes it a second time for the
/// canonical request, which is what Bedrock expects for a `:0`-suffixed version.
pub fn build_url(
    region: &str,
    model: &str,
    stream: bool,
    wire: WireFormat,
) -> Result<String, String> {
    if !wire.family_matches(model) {
        return Err(format!(
            "Bedrock model {} is not supported by this provider, which expects {}. Model \
             families on Bedrock use different request and response shapes, so each gets its own \
             provider entry rather than failing mid-stream after the call is billed.",
            serde_json::to_string(model).unwrap_or_else(|_| format!("{model:?}")),
            wire.family_hint()
        ));
    }
    let action = if stream {
        BEDROCK_STREAM_PATH
    } else {
        BEDROCK_INVOKE_PATH
    };
    Ok(format!(
        "https://bedrock-runtime.{region}.amazonaws.com/model/{}/{action}",
        aws_core::escape_uri(model)
    ))
}

/// `transformRequest` — Bedrock takes the Anthropic body but rejects `model` and
/// `stream` (the model lives in the URL, streaming is chosen by the endpoint),
/// and requires `anthropic_version` on the Claude wire.
///
/// The version is inserted **after** the spread so a client carrying its own
/// (`2023-06-01`) cannot win — letting it through earns a `ValidationException`.
pub fn transform_request(body: &Value, wire: WireFormat) -> Value {
    let mut rest = body.as_object().cloned().unwrap_or_default();
    rest.remove("model");
    rest.remove("stream");
    if wire == WireFormat::Claude {
        rest.insert("anthropic_version".into(), json!(BEDROCK_ANTHROPIC_VERSION));
    }
    Value::Object(rest)
}

/// `buildHeaders(credentials, stream)`.
pub fn build_headers(stream: bool) -> Vec<(String, String)> {
    vec![
        ("Content-Type".into(), "application/json".into()),
        (
            "Accept".into(),
            if stream {
                "application/vnd.amazon.eventstream".into()
            } else {
                "application/json".into()
            },
        ),
    ]
}

/// `redactSignedHeaders` — the returned headers only feed the request logger,
/// which writes them to disk unmasked. The session token is a credential and the
/// signature can replay this request, so both are redacted; the key id and the
/// signed-header list stay for debugging.
pub fn redact_signed_headers(
    headers: &std::collections::BTreeMap<String, String>,
) -> Map<String, Value> {
    let mut out = Map::new();
    for (name, value) in headers {
        let lower = name.to_ascii_lowercase();
        if lower == "x-amz-security-token" {
            out.insert(name.clone(), json!("<redacted>"));
        } else if lower == "authorization" {
            out.insert(name.clone(), json!(redact_signature(value)));
        } else {
            out.insert(name.clone(), json!(value));
        }
    }
    out
}

/// `Authorization: … Signature=[0-9a-f]+` → `Signature=<redacted>`.
fn redact_signature(value: &str) -> String {
    const MARKER: &str = "Signature=";
    let Some(start) = value.find(MARKER) else {
        return value.to_string();
    };
    let hash_start = start + MARKER.len();
    let hash_end = value[hash_start..]
        .find(|c: char| !c.is_ascii_hexdigit())
        .map_or(value.len(), |offset| hash_start + offset);
    format!("{}<redacted>{}", &value[..hash_start], &value[hash_end..])
}

/// One decoded frame, ready to emit.
#[derive(Debug, Clone, PartialEq)]
pub struct SseFrame {
    /// `Some(type)` names the event (Claude wire only); OpenAI frames are bare
    /// `data:` lines, so an `event:` line there would be junk for its parsers.
    pub event_type: Option<String>,
    pub data: Value,
    /// True when this frame proves the answer completed: `message_stop` on the
    /// Claude wire, a non-null `finish_reason` on the OpenAI one.
    pub terminal: bool,
}

/// Why a stream could not be decoded into frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// A CRC-valid frame whose payload is not the expected chunk.
    MissingPayload,
    /// The payload bytes were not JSON.
    NotJson(String),
    /// Claude wire: the decoded event has no `type`.
    NoEventType,
    /// OpenAI wire: no `choices` array.
    NoChoices,
    /// The stream stopped mid-frame.
    MidFrame,
    /// The stream ended without its terminal marker.
    NoTerminal,
}

impl DecodeError {
    /// The frame the source emits for this failure (`api_error` with a message).
    pub fn frame(&self, wire: WireFormat) -> SseFrame {
        let message = self.message(wire);
        let data = if wire == WireFormat::Claude {
            json!({ "type": "error", "error": { "type": "api_error", "message": message } })
        } else {
            json!({ "error": { "type": "api_error", "message": message, "code": "api_error" } })
        };
        SseFrame {
            event_type: Some("error".into()),
            data,
            terminal: true,
        }
    }

    pub fn message(&self, wire: WireFormat) -> String {
        match self {
            DecodeError::MissingPayload => {
                "Bedrock chunk frame carried no payload bytes".to_string()
            }
            DecodeError::NotJson(detail) => {
                format!("Bedrock chunk was not valid JSON ({detail})")
            }
            DecodeError::NoEventType => {
                "Bedrock chunk decoded to an event with no type".to_string()
            }
            DecodeError::NoChoices => "Bedrock chunk decoded without a `choices` array".to_string(),
            DecodeError::MidFrame => "Bedrock stream ended mid-frame".to_string(),
            DecodeError::NoTerminal => match wire {
                WireFormat::Claude => {
                    format!("Bedrock stream ended before {BEDROCK_TERMINAL_EVENT_TYPE}")
                }
                WireFormat::OpenAi => {
                    "Bedrock stream ended before any choice reported a finish_reason".to_string()
                }
            },
        }
    }
}

/// The incremental decoder for one response body.
///
/// Mirrors `eventStreamToSse`'s `drainFrames`: bytes are appended to a buffer,
/// and every complete, CRC-valid frame becomes an [`SseFrame`]. A frame that is
/// not the expected chunk shape is an error, never silently dropped — dropping it
/// would lose content.
#[derive(Debug)]
pub struct BedrockFrameDecoder {
    buffer: Vec<u8>,
    saw_terminal: bool,
    wire: WireFormat,
}

impl BedrockFrameDecoder {
    pub fn new(wire: WireFormat) -> Self {
        BedrockFrameDecoder {
            buffer: Vec::new(),
            saw_terminal: false,
            wire,
        }
    }

    /// Append bytes and return every frame they complete.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseFrame> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        while let Some((frame_bytes, consumed)) = self.next_frame() {
            match self.decode_frame(&frame_bytes) {
                Ok(Some(frame)) => {
                    if frame.terminal {
                        self.saw_terminal = true;
                    }
                    frames.push(frame);
                }
                Ok(None) => {}
                Err(error) => {
                    frames.push(error.frame(self.wire));
                    self.buffer.clear();
                    return frames;
                }
            }
            self.buffer.drain(..consumed);
        }
        frames
    }

    /// `drainFrames`'s trailing checks, once the body ended.
    ///
    /// Trailing bytes that never formed a frame, or a stream that stopped before
    /// its terminal marker, both mean the answer is incomplete — saying so beats
    /// presenting a truncated response as finished.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        if !self.buffer.is_empty() {
            frames.push(DecodeError::MidFrame.frame(self.wire));
        } else if !self.saw_terminal && !self.saw_error() {
            frames.push(DecodeError::NoTerminal.frame(self.wire));
        }
        self.buffer.clear();
        frames
    }

    /// Whether the stream already carried an error frame (so `finish` does not
    /// add a second one).
    fn saw_error(&self) -> bool {
        self.saw_terminal
    }

    pub fn saw_terminal(&self) -> bool {
        self.saw_terminal
    }

    /// One complete frame at the front of the buffer, and the bytes it occupies.
    ///
    /// The AWS EventStream prelude is `total_len(4) total_len_crc(4) headers_len(4)
    /// prelude_crc(4)`, big-endian; `total_len` includes the 4-byte message CRC at
    /// the end. An incomplete frame returns `None` and stays buffered.
    fn next_frame(&self) -> Option<(Vec<u8>, usize)> {
        if self.buffer.len() < 12 {
            return None;
        }
        let total = u32::from_be_bytes(self.buffer[0..4].try_into().ok()?) as usize;
        if total < 16 || self.buffer.len() < total {
            return None;
        }
        Some((self.buffer[..total].to_vec(), total))
    }

    /// One frame → its SSE frame. `Ok(None)` drops a non-chunk event (the source
    /// ignores anything that is not `chunk`).
    fn decode_frame(&self, bytes: &[u8]) -> Result<Option<SseFrame>, DecodeError> {
        let parsed =
            aws_core::parse_event_frame(bytes, Default::default()).map_err(DecodeError::NotJson)?;
        let is_chunk = parsed.headers.iter().any(|(name, value)| {
            name == ":event-type" && matches!(value, aws_core::HeaderValue::String(s) if s == BEDROCK_CHUNK_EVENT_NAME)
        });
        if !is_chunk {
            return Ok(None);
        }
        let Some(Value::Object(payload)) = parsed.payload else {
            return Err(DecodeError::MissingPayload);
        };
        let Some(encoded) = payload.get("bytes").and_then(Value::as_str) else {
            return Err(DecodeError::MissingPayload);
        };
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|e| DecodeError::NotJson(e.to_string()))?;
        let text = String::from_utf8_lossy(&decoded);
        let inner: Value =
            serde_json::from_str(&text).map_err(|e| DecodeError::NotJson(e.to_string()))?;

        match self.wire {
            WireFormat::Claude => {
                let Some(event_type) = inner.get("type").and_then(Value::as_str) else {
                    return Err(DecodeError::NoEventType);
                };
                Ok(Some(SseFrame {
                    terminal: event_type == BEDROCK_TERMINAL_EVENT_TYPE,
                    event_type: Some(event_type.to_string()),
                    data: inner,
                }))
            }
            WireFormat::OpenAi => {
                let Some(choices) = inner.get("choices").and_then(Value::as_array) else {
                    return Err(DecodeError::NoChoices);
                };
                let terminal = choices
                    .iter()
                    .any(|c| c.get("finish_reason").is_some_and(|f| !f.is_null()));
                Ok(Some(SseFrame {
                    event_type: None,
                    data: inner,
                    terminal,
                }))
            }
        }
    }
}

/// Whether one decoded frame carries usable client content — the Claude
/// `content_block_delta` with text/thinking/tool input, or an OpenAI delta.
///
/// Used to decide `Attempt::Empty` the way the generic stream path does: a 2xx
/// that produced no delta is not a success.
pub fn frame_carries_content(data: &Value) -> bool {
    match data.get("type").and_then(Value::as_str) {
        Some("content_block_delta") => data
            .get("delta")
            .and_then(|d| {
                d.get("text")
                    .or_else(|| d.get("thinking"))
                    .or_else(|| d.get("partial_json"))
            })
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty()),
        Some("content_block_start") => data
            .pointer("/content_block/type")
            .and_then(Value::as_str)
            .is_some_and(|ty| ty == "tool_use"),
        None => data
            .get("choices")
            .and_then(Value::as_array)
            .is_some_and(|choices| {
                choices.iter().any(|choice| {
                    let delta = choice
                        .get("delta")
                        .or_else(|| choice.get("message"))
                        .unwrap_or(&Value::Null);
                    ["content", "reasoning_content", "tool_calls"]
                        .iter()
                        .any(|key| delta.get(*key).is_some_and(|v| !v.is_null()))
                })
            }),
        _ => false,
    }
}

/// `emit(...)` — the exact SSE text for one frame.
pub fn frame_to_sse(frame: &SseFrame) -> String {
    let data = serde_json::to_string(&frame.data).unwrap_or_else(|_| "null".into());
    match &frame.event_type {
        Some(event_type) => format!("event: {event_type}\ndata: {data}\n\n"),
        None => format!("data: {data}\n\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_claude_wire_needs_an_anthropic_model_id() {
        let url = build_url(
            "us-east-1",
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            true,
            WireFormat::Claude,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/invoke-with-response-stream"
        );
        // The xAI family is rejected on the Claude entry, before billing.
        let err = build_url("us-east-1", "us.xai.grok-4.6", true, WireFormat::Claude).unwrap_err();
        assert!(err.contains("not supported"));
    }

    #[test]
    fn the_openai_wire_needs_an_xai_model_id() {
        let url = build_url("eu-west-1", "us.xai.grok-4.6", false, WireFormat::OpenAi).unwrap();
        assert_eq!(
            url,
            "https://bedrock-runtime.eu-west-1.amazonaws.com/model/us.xai.grok-4.6/invoke"
        );
        assert!(build_url(
            "us-east-1",
            "us.anthropic.claude-x",
            false,
            WireFormat::OpenAi
        )
        .is_err());
    }

    #[test]
    fn the_family_pattern_requires_a_boundary() {
        // `(^|[./])anthropic\.` — "myanthropic.x" must not match.
        assert!(WireFormat::Claude.family_matches("anthropic.claude"));
        assert!(WireFormat::Claude.family_matches("us.anthropic.claude"));
        assert!(WireFormat::Claude.family_matches("us/anthropic.claude"));
        assert!(!WireFormat::Claude.family_matches("myanthropic.claude"));
        assert!(!WireFormat::Claude.family_matches("anthropicx.claude"));
    }

    #[test]
    fn the_body_drops_model_and_stream_and_pins_the_version() {
        let body = json!({
            "model": "us.anthropic.claude",
            "stream": true,
            "anthropic_version": "2023-06-01",
            "messages": []
        });
        let out = transform_request(&body, WireFormat::Claude);
        assert!(out.get("model").is_none());
        assert!(out.get("stream").is_none());
        // The pin wins over the client's own version.
        assert_eq!(out["anthropic_version"], json!(BEDROCK_ANTHROPIC_VERSION));

        // The OpenAI wire adds none, but does not strip a client's own (the
        // source returns `rest` unchanged for that branch).
        let out = transform_request(&body, WireFormat::OpenAi);
        assert_eq!(out["anthropic_version"], json!("2023-06-01"));
        let bare = json!({ "model": "x", "messages": [] });
        assert!(transform_request(&bare, WireFormat::OpenAi)
            .get("anthropic_version")
            .is_none());
    }

    #[test]
    fn headers_pick_the_accept_by_streaming() {
        let stream = build_headers(true);
        assert!(stream
            .iter()
            .any(|(n, v)| n == "Accept" && v == "application/vnd.amazon.eventstream"));
        let plain = build_headers(false);
        assert!(plain
            .iter()
            .any(|(n, v)| n == "Accept" && v == "application/json"));
    }

    #[test]
    fn signed_headers_are_redacted_for_the_log() {
        let mut headers = std::collections::BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            "AWS4-HMAC-SHA256 Credential=AKIA/20260101/us-east-1/bedrock/aws4_request, \
             SignedHeaders=host, Signature=deadbeef1234"
                .to_string(),
        );
        headers.insert("x-amz-security-token".to_string(), "secret".to_string());
        headers.insert("X-Amz-Date".to_string(), "20260101T000000Z".to_string());
        let out = redact_signed_headers(&headers);
        assert_eq!(out["x-amz-security-token"], json!("<redacted>"));
        assert_eq!(
            out["Authorization"],
            json!(
                "AWS4-HMAC-SHA256 Credential=AKIA/20260101/us-east-1/bedrock/aws4_request, \
                 SignedHeaders=host, Signature=<redacted>"
            )
        );
        // Non-secret headers stay readable.
        assert_eq!(out["X-Amz-Date"], json!("20260101T000000Z"));
    }

    /// One frame carrying a base64 Anthropic event, as Bedrock sends it.
    fn chunk_frame(event: Value) -> Vec<u8> {
        let inner = serde_json::to_string(&event).unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
        aws_core::encode_event_frame(
            &[
                (":event-type", BEDROCK_CHUNK_EVENT_NAME),
                (":content-type", "application/json"),
            ],
            Some(&json!({ "bytes": encoded })),
        )
    }

    #[test]
    fn a_claude_stream_decodes_named_events_until_message_stop() {
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        let mut frames = Vec::new();
        for event in [
            json!({ "type": "message_start", "message": {} }),
            json!({ "type": "content_block_delta", "delta": { "text": "hi" } }),
            json!({ "type": "message_stop" }),
        ] {
            frames.extend(decoder.push(&chunk_frame(event)));
        }
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].event_type.as_deref(), Some("message_start"));
        assert!(!frames[0].terminal);
        assert!(frames[2].terminal);
        assert!(decoder.saw_terminal());
        assert!(
            decoder.finish().is_empty(),
            "a complete stream adds nothing"
        );
        // The Claude wire names each event.
        assert!(frame_to_sse(&frames[1]).starts_with("event: content_block_delta\ndata: "));
    }

    #[test]
    fn an_openai_stream_is_bare_data_until_a_finish_reason() {
        let mut decoder = BedrockFrameDecoder::new(WireFormat::OpenAi);
        let mut frames = Vec::new();
        for event in [
            json!({ "choices": [{ "delta": { "content": "hi" }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
        ] {
            frames.extend(decoder.push(&chunk_frame(event)));
        }
        assert_eq!(frames.len(), 2);
        assert!(frames[0].event_type.is_none());
        assert!(frames[1].terminal);
        // No `event:` line on the OpenAI wire.
        assert!(frame_to_sse(&frames[0]).starts_with("data: "));
    }

    #[test]
    fn a_frame_split_across_reads_is_reassembled() {
        let frame = chunk_frame(json!({ "type": "message_stop" }));
        let (first, second) = frame.split_at(frame.len() / 2);
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        assert!(decoder.push(first).is_empty());
        let frames = decoder.push(second);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].terminal);
    }

    #[test]
    fn a_non_chunk_event_is_ignored() {
        // Only `chunk` carries content; anything else is dropped, not failed.
        let frame = aws_core::encode_event_frame(
            &[(":event-type", "initial-response")],
            Some(&json!({ "x": 1 })),
        );
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        assert!(decoder.push(&frame).is_empty());
    }

    #[test]
    fn a_truncated_stream_reports_incompleteness() {
        // A complete frame, then a half frame: the answer is incomplete.
        let frame = chunk_frame(json!({ "type": "message_start" }));
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        let mut frames = decoder.push(&frame);
        frames.extend(decoder.push(&frame[..8]));
        assert_eq!(frames.len(), 1);
        let finish = decoder.finish();
        assert_eq!(finish.len(), 1);
        assert_eq!(finish[0].data["error"]["type"], json!("api_error"));
        assert!(finish[0].data["error"]["message"]
            .as_str()
            .unwrap()
            .contains("mid-frame"));
    }

    #[test]
    fn a_stream_without_its_terminal_event_is_an_error() {
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        decoder.push(&chunk_frame(json!({ "type": "message_start" })));
        let finish = decoder.finish();
        assert_eq!(finish.len(), 1);
        assert!(finish[0].data["error"]["message"]
            .as_str()
            .unwrap()
            .contains("message_stop"));
    }

    #[test]
    fn a_chunk_without_bytes_is_an_error_not_a_drop() {
        let frame = aws_core::encode_event_frame(
            &[(":event-type", BEDROCK_CHUNK_EVENT_NAME)],
            Some(&json!({ "other": 1 })),
        );
        let mut decoder = BedrockFrameDecoder::new(WireFormat::Claude);
        let frames = decoder.push(&frame);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].data["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no payload bytes"));
    }
}
