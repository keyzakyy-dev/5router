//! Port of `KiroExecutor.transformEventStreamToSSE`.
//!
//! The source is a `ReadableStream` whose `start()` pulls byte chunks from the
//! upstream response. Everything that decides *what to emit* is pure: frame
//! parsing (`aws-core`), event dispatch, tool buffering, stop disposition and the
//! completion chunk. Only `reader.read()` is I/O.
//!
//! So this port keeps the state machine and takes bytes as parameters:
//! [`TransformState::push_bytes`] for each upstream chunk and
//! [`TransformState::finish`] at EOF. The caller pumps the transport.
//!
//! # Emission parity
//!
//! The JS pushes into a `ReadableStream` controller; here the same strings are
//! returned as `Vec<String>`. Byte-for-byte they match `encoder.encode(...)`:
//! `data: {json}\n\n`, the keep-alive comments, and the error frame.
//!
//! # Send-boundary helpers
//!
//! Two symptoms of the JS controller are reproduced deliberately:
//! - a heartbeat comment (`: kiro-validation`) is emitted by the *caller* (the
//!   integrity gate owns the timer), never here;
//! - a `: kiro-upstream\n\n` comment is emitted after any chunk that validated
//!   at least one frame but produced no delta — see [`TransformOutput::idle_comment`].

/// `eventCounts` — insertion-ordered, like the JS object it mirrors. A
/// `BTreeMap` would reorder the keys and change the serialised diagnostics.
#[derive(Debug, Default, Clone)]
pub struct EventCounts(Vec<(String, u32)>);

impl EventCounts {
    fn bump(&mut self, key: &str) {
        match self.0.iter_mut().find(|(name, _)| name == key) {
            Some((_, count)) => *count += 1,
            None => self.0.push((key.to_string(), 1)),
        }
    }
}

use serde_json::{json, Map, Value};

use crate::stop::{
    merge_stop_reason, normalize_stop_reason, stop_disposition, KIRO_TRUNCATION_STOP_REASONS,
};

/// `KIRO_REPAIR_BUFFER_MAX_BYTES / 2` — the default per-turn tool-input bound.
pub const DEFAULT_MAX_TOOL_BYTES: u64 = 4 * 1024 * 1024;

/// `AWS_EVENTSTREAM.maxMessageBytes`.
pub const EVENTSTREAM_MAX_MESSAGE_BYTES: u32 = 24 * 1024 * 1024;

/// `AWS_EVENTSTREAM.maxHeadersBytes`.
pub const EVENTSTREAM_MAX_HEADERS_BYTES: u32 = 128 * 1024;

/// The `: kiro-upstream` keep-alive written when a chunk carried frames but no
/// delta.
pub const IDLE_COMMENT: &str = ": kiro-upstream\n\n";

/// `KIRO_EVENT_TYPES` — counted verbatim; anything else lands under `other`.
pub const KIRO_EVENT_TYPES: [&str; 10] = [
    "assistantResponseEvent",
    "reasoningContentEvent",
    "codeEvent",
    "toolUseEvent",
    "messageStopEvent",
    "metadataEvent",
    "MetadataEvent",
    "contextUsageEvent",
    "meteringEvent",
    "metricsEvent",
];

/// Options the source reads off `options`.
#[derive(Debug, Clone, Copy)]
pub struct TransformOptions {
    /// `options.maxToolBytes` — the buffered tool-input bound.
    pub max_tool_bytes: u64,
    /// `options.maxRawBytes` — the raw EventStream buffer bound.
    pub max_raw_bytes: u32,
}

impl Default for TransformOptions {
    fn default() -> Self {
        Self {
            max_tool_bytes: DEFAULT_MAX_TOOL_BYTES,
            max_raw_bytes: EVENTSTREAM_MAX_MESSAGE_BYTES,
        }
    }
}

/// One buffered tool call, keyed by id.
#[derive(Debug, Default)]
struct ToolBuffer {
    name: String,
    input_kind: Option<&'static str>,
    input_chunks: Vec<String>,
    input_object: Option<Value>,
    input_bytes: u64,
}

/// A thrown `Error` inside the source's closures.
#[derive(Debug)]
enum Thrown {
    /// `assertToolBufferBound` / the fragment-type guards. `code` may be
    /// `KIRO_BUFFER_EXCEEDED`, which is terminal; every other throw keeps the
    /// buffered tools and continues.
    Message(String, bool),
}

impl Thrown {
    fn plain(message: impl Into<String>) -> Self {
        Thrown::Message(message.into(), false)
    }
    fn buffer_exceeded(message: impl Into<String>) -> Self {
        Thrown::Message(message.into(), true)
    }
    fn is_buffer_exceeded(&self) -> bool {
        matches!(self, Thrown::Message(_, true))
    }
}

/// What the transformer decides after a chunk or at EOF.
#[derive(Debug, Default)]
pub struct TransformOutput {
    /// SSE strings to enqueue, in order.
    pub events: Vec<String>,
    /// The chunk validated at least one frame and emitted no delta — the caller
    /// writes [`IDLE_COMMENT`] once per such chunk, exactly as the JS does.
    pub idle_comment: bool,
    /// The state machine reached a terminal state; stop reading upstream.
    pub finished: bool,
    /// `options.onTerminalState(detail)` fired with this value.
    pub terminal_state: Option<Value>,
}

/// Diagnostics the source hands to `onTerminalState`.
pub struct Diagnostics {
    pub terminal_provenance: String,
    pub transport_state: String,
    pub stop_reason: Option<String>,
    pub stop_disposition: String,
    pub response_state: String,
    pub event_counts: EventCounts,
    pub incomplete_frame_bytes: usize,
}

impl Diagnostics {
    fn to_json(&self) -> Value {
        let mut counts = Map::new();
        for (key, value) in &self.event_counts.0 {
            counts.insert(key.clone(), json!(value));
        }
        json!({
            "terminal_provenance": self.terminal_provenance,
            "transport_state": self.transport_state,
            "stop_reason": self.stop_reason,
            "stop_disposition": self.stop_disposition,
            "response_state": self.response_state,
            "event_counts": Value::Object(counts),
            "incomplete_frame_bytes": self.incomplete_frame_bytes,
        })
    }
}

/// Everything the source keeps in its `state` object.
pub struct TransformState {
    buffer: Vec<u8>,
    chunk_index: u64,
    tool_counter: u64,
    tools: Vec<(String, ToolBuffer)>,
    buffered_tool_bytes: u64,
    has_text: bool,
    has_reasoning: bool,
    has_code: bool,
    has_tool_calls: bool,
    saw_tool_use: bool,
    explicit_stop: bool,
    stop_reason: Option<String>,
    terminal_provenance: Option<String>,
    transport_state: String,
    total_content_length: u64,
    context_usage_percentage: f64,
    has_context_usage: bool,
    has_metering: bool,
    usage: Option<Map<String, Value>>,
    in_thinking: bool,
    tool_validation_error: Option<String>,
    validated_frames: u64,
    finished: bool,
    /// Set alongside `tool_validation_error`; the source logs it.
    dropped_tools: u64,
    event_counts: EventCounts,
    /// `responseId` — `chatcmpl-{Date.now()}`.
    response_id: String,
    /// `created` — `Math.floor(Date.now() / 1000)`.
    created: i64,
    /// The client-facing model name, echoed in every chunk.
    model: String,
    /// The capability-derived context window, used to derive prompt tokens.
    context_window: i64,
    options: TransformOptions,
    /// The terminal diagnostics captured by the last `finish`/`fail`. The JS
    /// version passes it through `options.onTerminalState`; the caller reads it
    /// here instead of registering a callback.
    last_terminal: Option<Value>,
}

fn json_compact(value: &Value) -> String {
    js_number_core::js_json_stringify(value)
}

impl TransformState {
    /// Build the state the source constructs at the top of
    /// `transformEventStreamToSSE`.
    ///
    /// `model` is the client-facing name (echoed in chunks); `context_window`
    /// comes from `getCapabilitiesForModel("kiro", resolveKiroModel(model).upstream)`
    /// with the source's `|| 200000` fallback.
    pub fn new(response_id: String, created: i64, model: String, context_window: i64) -> Self {
        Self::with_options(
            response_id,
            created,
            model,
            context_window,
            TransformOptions::default(),
        )
    }

    pub fn with_options(
        response_id: String,
        created: i64,
        model: String,
        context_window: i64,
        options: TransformOptions,
    ) -> Self {
        Self {
            buffer: Vec::new(),
            chunk_index: 0,
            tool_counter: 0,
            tools: Vec::new(),
            buffered_tool_bytes: 0,
            has_text: false,
            has_reasoning: false,
            has_code: false,
            has_tool_calls: false,
            saw_tool_use: false,
            explicit_stop: false,
            stop_reason: None,
            terminal_provenance: None,
            transport_state: "consuming_response".to_string(),
            total_content_length: 0,
            context_usage_percentage: 0.0,
            has_context_usage: false,
            has_metering: false,
            usage: None,
            in_thinking: false,
            tool_validation_error: None,
            validated_frames: 0,
            finished: false,
            dropped_tools: 0,
            event_counts: EventCounts::default(),
            response_id,
            created,
            model,
            context_window,
            options,
            last_terminal: None,
        }
    }

    /// The diagnostics from the last terminal transition, if any.
    pub fn last_terminal_state(&self) -> Option<&Value> {
        self.last_terminal.as_ref()
    }

    /// True once the machine reached a terminal state.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// How many unusable tool calls were dropped across the turn.
    pub fn dropped_tools(&self) -> u64 {
        self.dropped_tools
    }

    /// `state.usage` as the source would serialise it.
    pub fn usage(&self) -> Option<Value> {
        self.usage.clone().map(Value::Object)
    }

    fn response_state(&self) -> &'static str {
        if self.has_tool_calls {
            "valid_tool"
        } else if self.has_text || self.has_reasoning || self.has_code {
            "text_reasoning"
        } else if self.explicit_stop {
            "explicit_stop"
        } else {
            "no_semantic_output"
        }
    }

    /// `diagnostics(overrides)`.
    fn diagnostics(&self, overrides: TerminalOverrides) -> Diagnostics {
        Diagnostics {
            terminal_provenance: overrides
                .terminal_provenance
                .clone()
                .or_else(|| self.terminal_provenance.clone())
                .unwrap_or_else(|| "clean_eventstream_eof".to_string()),
            transport_state: overrides
                .transport_state
                .clone()
                .unwrap_or_else(|| self.transport_state.clone()),
            stop_reason: self.stop_reason.clone(),
            stop_disposition: overrides.stop_disposition.clone().unwrap_or_else(|| {
                stop_disposition(self.stop_reason.as_deref(), self.has_tool_calls).to_string()
            }),
            response_state: self.response_state().to_string(),
            event_counts: self.event_counts.clone(),
            incomplete_frame_bytes: self.buffer.len(),
        }
    }

    /// `sseChunk(delta, finishReason, usage)`.
    fn sse_chunk(
        &self,
        delta: Value,
        finish_reason: Option<&str>,
        usage: Option<&Value>,
    ) -> String {
        let mut choice = Map::new();
        choice.insert("index".into(), json!(0));
        choice.insert("delta".into(), delta);
        choice.insert(
            "finish_reason".into(),
            finish_reason.map_or(Value::Null, |r| Value::String(r.to_string())),
        );

        let mut chunk = Map::new();
        chunk.insert("id".into(), Value::String(self.response_id.clone()));
        chunk.insert("object".into(), json!("chat.completion.chunk"));
        chunk.insert("created".into(), json!(self.created));
        chunk.insert("model".into(), Value::String(self.model.clone()));
        chunk.insert("choices".into(), Value::Array(vec![Value::Object(choice)]));
        if let Some(usage) = usage {
            chunk.insert("usage".into(), usage.clone());
        }
        format!("data: {}\n\n", json_compact(&Value::Object(chunk)))
    }

    /// `emitDelta(controller, delta)`; the first chunk gains `role: "assistant"`.
    fn emit_delta(&mut self, events: &mut Vec<String>, delta: Map<String, Value>) {
        let delta = if self.chunk_index == 0 {
            let mut with_role = Map::new();
            with_role.insert("role".into(), json!("assistant"));
            for (key, value) in delta {
                with_role.insert(key, value);
            }
            with_role
        } else {
            delta
        };
        self.chunk_index += 1;
        events.push(self.sse_chunk(Value::Object(delta), None, None));
    }

    /// `fail(controller, provenance, code, message, extra)`.
    fn fail(
        &mut self,
        out: &mut TransformOutput,
        provenance: &str,
        code: &str,
        message: &str,
        extra: TerminalOverrides,
    ) {
        self.finished = true;
        out.finished = true;
        self.terminal_provenance = Some(provenance.to_string());
        self.transport_state = extra
            .transport_state
            .clone()
            .unwrap_or_else(|| "corrupt_frame".to_string());
        let mut detail = self.diagnostics(TerminalOverrides {
            stop_disposition: Some(
                extra
                    .stop_disposition
                    .clone()
                    .unwrap_or_else(|| "terminal_incomplete".to_string()),
            ),
            ..Default::default()
        });
        detail.terminal_provenance = provenance.to_string();
        detail.transport_state = self.transport_state.clone();
        let json_detail = detail.to_json();
        self.last_terminal = Some(json_detail.clone());
        out.terminal_state = Some(json_detail.clone());
        out.events
            .push(encode_sse_error(code, message, Some(&json_detail)));
    }

    fn tool_index(&self, id: &str) -> Option<usize> {
        self.tools.iter().position(|(key, _)| key == id)
    }

    fn assert_tool_buffer_bound(&self) -> Result<(), Thrown> {
        if self.buffered_tool_bytes <= self.options.max_tool_bytes {
            return Ok(());
        }
        Err(Thrown::buffer_exceeded(
            "Kiro buffered tool input exceeded the integrity memory bound",
        ))
    }

    /// `appendToolInput(tool, input)`.
    fn append_tool_input(&mut self, index: usize, input: Option<&Value>) -> Result<(), Thrown> {
        let Some(input) = input else { return Ok(()) };
        let tool = &mut self.tools[index].1;
        match input {
            Value::String(text) => {
                if tool.input_kind.is_some_and(|kind| kind != "string") {
                    return Err(Thrown::plain("Kiro tool input changed fragment type"));
                }
                tool.input_kind = Some("string");
                tool.input_chunks.push(text.clone());
                let bytes = text.len() as u64;
                self.buffered_tool_bytes += bytes;
            }
            Value::Object(map) => {
                if tool.input_kind.is_some_and(|kind| kind != "object") {
                    return Err(Thrown::plain("Kiro tool input changed fragment type"));
                }
                tool.input_kind = Some("object");
                self.buffered_tool_bytes -= tool.input_bytes;
                let value = Value::Object(map.clone());
                let bytes = json_compact(&value).len() as u64;
                tool.input_object = Some(value);
                tool.input_bytes = bytes;
                self.buffered_tool_bytes += bytes;
            }
            _ => return Err(Thrown::plain("Kiro tool input must be a JSON object")),
        }
        self.assert_tool_buffer_bound()
    }

    /// `parsedToolInput(tool)`.
    fn parsed_tool_input(tool: &ToolBuffer) -> Result<Value, Thrown> {
        match tool.input_kind {
            None => Err(Thrown::plain("Kiro tool call is missing input")),
            Some("object") => Ok(tool.input_object.clone().unwrap_or_else(|| json!({}))),
            _ => {
                let joined = tool.input_chunks.join("");
                match serde_json::from_str::<Value>(&joined) {
                    Ok(value) if value.is_object() => Ok(value),
                    Ok(_) => Err(Thrown::plain(
                        "Kiro tool input must be valid object JSON (not an object)",
                    )),
                    Err(error) => Err(Thrown::plain(format!(
                        "Kiro tool input must be valid object JSON ({error})"
                    ))),
                }
            }
        }
    }

    /// `emitTools(controller)`. Validation is per tool: a bad one is dropped and
    /// counted, never fatal on its own.
    fn emit_tools(&mut self, out: &mut TransformOutput) -> Result<(), Thrown> {
        let tools = std::mem::take(&mut self.tools);
        for (id, tool) in tools {
            let validated = (|| -> Result<Value, Thrown> {
                let input = Self::parsed_tool_input(&tool)?;
                if tool.name == "tool_call" {
                    let ok = input
                        .get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|name| !name.trim().is_empty());
                    if !ok {
                        return Err(Thrown::plain(
                            "Invalid Kiro tool_call payload: missing nested MCP tool name",
                        ));
                    }
                    if input.get("arguments").is_none() {
                        return Err(Thrown::plain(
                            "Invalid Kiro tool_call payload: missing nested MCP tool arguments",
                        ));
                    }
                }
                Ok(input)
            })();

            let input = match validated {
                Ok(input) => input,
                Err(Thrown::Message(message, _)) => {
                    self.dropped_tools += 1;
                    if self.tool_validation_error.is_none() {
                        self.tool_validation_error = Some(message);
                    }
                    continue;
                }
            };

            let index = self.tool_counter;
            self.tool_counter += 1;
            let mut start = Map::new();
            start.insert("index".into(), json!(index));
            start.insert("id".into(), Value::String(id.clone()));
            start.insert("type".into(), json!("function"));
            let mut function = Map::new();
            function.insert("name".into(), Value::String(tool.name.clone()));
            function.insert("arguments".into(), json!(""));
            start.insert("function".into(), Value::Object(function));
            self.emit_delta(
                &mut out.events,
                [("tool_calls".to_string(), json!([Value::Object(start)]))]
                    .into_iter()
                    .collect(),
            );

            let serialized = json_compact(&input);
            let mut args_function = Map::new();
            args_function.insert("arguments".into(), Value::String(serialized.clone()));
            let mut args_call = Map::new();
            args_call.insert("index".into(), json!(index));
            args_call.insert("function".into(), Value::Object(args_function));
            self.emit_delta(
                &mut out.events,
                [("tool_calls".to_string(), json!([Value::Object(args_call)]))]
                    .into_iter()
                    .collect(),
            );

            self.total_content_length +=
                (tool.name.chars().count() + serialized.chars().count()) as u64;
            self.has_tool_calls = true;
        }

        self.tools.clear();
        self.buffered_tool_bytes = 0;
        if self.stop_reason.as_deref() == Some("tool_use")
            && !self.has_tool_calls
            && !self.has_text
            && !self.has_reasoning
            && !self.has_code
        {
            return Err(Thrown::plain(
                "Kiro tool_use stop reason did not include a complete tool call",
            ));
        }
        Ok(())
    }

    /// `processEvent(event, controller)`. `Ok(false)` means: stop, terminal.
    fn process_event(
        &mut self,
        event: &aws_core::event_stream::EventFrame,
        out: &mut TransformOutput,
    ) -> Result<bool, Thrown> {
        use aws_core::event_stream::HeaderValue;

        let header = |name: &str| -> Option<&HeaderValue> { event.headers.get(name) };
        let header_str = |name: &str| -> Option<&str> {
            match header(name) {
                Some(HeaderValue::String(s)) => Some(s.as_str()),
                _ => None,
            }
        };

        let message_type = header_str(":message-type");
        if message_type == Some("error") || message_type == Some("exception") {
            let payload = event.payload.as_ref();
            let message = payload
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!(
                        "Kiro upstream sent an EventStream {}",
                        message_type.unwrap_or_default()
                    )
                });
            self.fail(
                out,
                "upstream_eventstream_error",
                "kiro_upstream_eventstream_error",
                &message,
                TerminalOverrides {
                    transport_state: Some("upstream_error".to_string()),
                    ..Default::default()
                },
            );
            return Ok(false);
        }

        let event_type = header_str(":event-type").unwrap_or("");
        let key = if KIRO_EVENT_TYPES.contains(&event_type) {
            event_type.to_string()
        } else {
            "other".to_string()
        };
        self.event_counts.bump(&key);

        let payload = event.payload.clone().unwrap_or(Value::Null);
        match event_type {
            "assistantResponseEvent" => {
                if let Some(content) = payload.get("content").and_then(Value::as_str) {
                    let mut content = content.to_string();
                    if self.in_thinking {
                        match content.find("</thinking>") {
                            None => content = String::new(),
                            Some(end) => {
                                self.in_thinking = false;
                                let rest = strip_one_leading_newline(&content[end + 11..]);
                                content = rest.to_string();
                            }
                        }
                    } else if let Some(start) = content.find("<thinking>") {
                        let after = &content[start + 10..];
                        match after.find("</thinking>") {
                            None => {
                                self.in_thinking = true;
                                content = content[..start].to_string();
                            }
                            Some(rel_end) => {
                                let end = start + 10 + rel_end;
                                let rest = strip_one_leading_newline(&content[end + 11..]);
                                content = format!("{}{}", &content[..start], rest);
                            }
                        }
                    }
                    if !content.is_empty() || !self.has_reasoning {
                        if !content.is_empty() {
                            self.has_text = true;
                        }
                        self.total_content_length += content.chars().count() as u64;
                        self.emit_delta(
                            &mut out.events,
                            [("content".to_string(), Value::String(content))]
                                .into_iter()
                                .collect(),
                        );
                    }
                }
            }
            "reasoningContentEvent" => {
                let value = payload
                    .get("reasoningContentEvent")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let content = match &value {
                    Value::String(text) => text.clone(),
                    other => other
                        .get("text")
                        .or_else(|| other.get("content"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                };
                if !content.is_empty() {
                    self.has_reasoning = true;
                    self.total_content_length += content.chars().count() as u64;
                    self.emit_delta(
                        &mut out.events,
                        [("reasoning_content".to_string(), Value::String(content))]
                            .into_iter()
                            .collect(),
                    );
                }
            }
            "codeEvent" => {
                if let Some(content) = payload.get("content").and_then(Value::as_str) {
                    self.has_code = true;
                    self.total_content_length += content.chars().count() as u64;
                    self.emit_delta(
                        &mut out.events,
                        [("content".to_string(), Value::String(content.to_string()))]
                            .into_iter()
                            .collect(),
                    );
                }
            }
            "toolUseEvent" => {
                self.saw_tool_use = true;
                let values: Vec<Value> = match &payload {
                    Value::Array(items) => items.clone(),
                    other => vec![other.clone()],
                };
                if values.is_empty() || values[0].is_null() {
                    return Err(Thrown::plain("Kiro toolUseEvent is empty"));
                }
                for value in values {
                    let name = value
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|n| n.trim().to_string())
                        .unwrap_or_default();
                    if name.is_empty() {
                        return Err(Thrown::plain("Kiro toolUseEvent is missing a tool name"));
                    }
                    let id = match value.get("toolUseId") {
                        None | Some(Value::Null) => {
                            format!("call_{}_{}", self.created, self.tools.len() + 1)
                        }
                        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
                        _ => {
                            return Err(Thrown::plain("Kiro toolUseEvent has an invalid toolUseId"))
                        }
                    };
                    match self.tool_index(&id) {
                        None => {
                            self.buffered_tool_bytes += (id.len() + name.len() + 32) as u64;
                            self.tools.push((
                                id.clone(),
                                ToolBuffer {
                                    name,
                                    ..Default::default()
                                },
                            ));
                            self.assert_tool_buffer_bound()?;
                        }
                        Some(index) => {
                            if self.tools[index].1.name != name {
                                return Err(Thrown::plain(
                                    "Kiro tool name changed between fragments",
                                ));
                            }
                        }
                    }
                    let index = self.tool_index(&id).expect("inserted or found just above");
                    self.append_tool_input(index, value.get("input"))?;
                }
            }
            "messageStopEvent" => {
                self.explicit_stop = true;
                let normalized = normalize_stop_reason(
                    payload
                        .get("stopReason")
                        .or_else(|| payload.get("stop_reason")),
                );
                let reason = normalized.unwrap_or_else(|| {
                    if self.saw_tool_use {
                        "tool_use".to_string()
                    } else {
                        "end_turn".to_string()
                    }
                });
                let merged = merge_stop_reason(self.stop_reason.as_deref(), Some(&reason));
                if merged != self.stop_reason {
                    self.terminal_provenance = Some("message_stop_event".to_string());
                }
                self.stop_reason = merged;
            }
            "metadataEvent" | "MetadataEvent" => {
                let metadata = payload
                    .get("metadataEvent")
                    .or_else(|| payload.get("metadata"))
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let normalized = normalize_stop_reason(
                    metadata
                        .get("stopReason")
                        .or_else(|| metadata.get("stop_reason")),
                );
                if let Some(reason) = normalized {
                    self.explicit_stop = true;
                    let merged = merge_stop_reason(self.stop_reason.as_deref(), Some(&reason));
                    if merged != self.stop_reason {
                        self.terminal_provenance = Some("metadata_stop_reason".to_string());
                    }
                    self.stop_reason = merged;
                }
            }
            "contextUsageEvent" => {
                if let Some(percentage) = js_number(payload.get("contextUsagePercentage")) {
                    if percentage.is_finite() {
                        self.context_usage_percentage = percentage;
                        self.has_context_usage = true;
                    }
                }
            }
            "meteringEvent" => {
                self.has_metering = true;
                let metering = payload
                    .get("meteringEvent")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                if let Some(credits) = js_number(metering.get("usage")) {
                    if credits.is_finite() {
                        let usage = self.usage.get_or_insert_with(Map::new);
                        usage.insert("kiro_credits".into(), number_to_json(credits));
                        usage.insert(
                            "kiro_credit_unit".into(),
                            metering
                                .get("unit")
                                .and_then(Value::as_str)
                                .map_or_else(|| json!("credit"), |unit| json!(unit)),
                        );
                    }
                }
            }
            "metricsEvent" => {
                let metrics = payload
                    .get("metricsEvent")
                    .cloned()
                    .unwrap_or_else(|| payload.clone());
                let prompt = js_number(metrics.get("inputTokens"))
                    .filter(|n| n.is_finite() && *n != 0.0)
                    .unwrap_or(0.0);
                let completion = js_number(metrics.get("outputTokens"))
                    .filter(|n| n.is_finite() && *n != 0.0)
                    .unwrap_or(0.0);
                if prompt != 0.0 || completion != 0.0 {
                    let usage = self.usage.get_or_insert_with(Map::new);
                    usage.insert("prompt_tokens".into(), number_to_json(prompt));
                    usage.insert("completion_tokens".into(), number_to_json(completion));
                    usage.insert("total_tokens".into(), number_to_json(prompt + completion));
                    let cache_read = js_number(
                        metrics
                            .get("cacheReadInputTokens")
                            .or_else(|| metrics.get("cache_read_input_tokens")),
                    )
                    .filter(|n| n.is_finite() && *n != 0.0)
                    .unwrap_or(0.0);
                    let cache_create = js_number(
                        metrics
                            .get("cacheCreationInputTokens")
                            .or_else(|| metrics.get("cache_creation_input_tokens")),
                    )
                    .filter(|n| n.is_finite() && *n != 0.0)
                    .unwrap_or(0.0);
                    if cache_read != 0.0 {
                        usage.insert("cache_read_input_tokens".into(), number_to_json(cache_read));
                    }
                    if cache_create != 0.0 {
                        usage.insert(
                            "cache_creation_input_tokens".into(),
                            number_to_json(cache_create),
                        );
                    }
                }
            }
            _ => {}
        }
        Ok(true)
    }

    /// `processBytes(chunk, controller)`. `Ok(false)` means: stop, terminal.
    pub fn push_bytes(&mut self, chunk: &[u8], out: &mut TransformOutput) -> bool {
        if self.finished {
            return false;
        }
        let combined = self.buffer.len() + chunk.len();
        if combined > self.options.max_raw_bytes as usize {
            self.fail(
                out,
                "corrupt_eventstream_frame",
                "kiro_missing_terminal",
                "Kiro EventStream buffered bytes exceed the protocol bound",
                TerminalOverrides::default(),
            );
            return false;
        }
        self.buffer.extend_from_slice(chunk);

        let frames_before = self.validated_frames;
        let chunks_before = self.chunk_index;
        while self.buffer.len() >= 12 {
            let prelude_crc = u32::from_be_bytes([
                self.buffer[8],
                self.buffer[9],
                self.buffer[10],
                self.buffer[11],
            ]);
            if prelude_crc != aws_core::event_stream::crc32(&self.buffer[..8]) {
                self.fail(
                    out,
                    "corrupt_eventstream_frame",
                    "kiro_missing_terminal",
                    "Kiro EventStream prelude CRC mismatch",
                    TerminalOverrides::default(),
                );
                return false;
            }
            let total_length = u32::from_be_bytes([
                self.buffer[0],
                self.buffer[1],
                self.buffer[2],
                self.buffer[3],
            ]);
            let headers_length = u32::from_be_bytes([
                self.buffer[4],
                self.buffer[5],
                self.buffer[6],
                self.buffer[7],
            ]);
            if !(16..=EVENTSTREAM_MAX_MESSAGE_BYTES).contains(&total_length)
                || headers_length > EVENTSTREAM_MAX_HEADERS_BYTES
                || headers_length > total_length.saturating_sub(16)
            {
                self.fail(
                    out,
                    "corrupt_eventstream_frame",
                    "kiro_missing_terminal",
                    "Kiro EventStream frame bounds are invalid",
                    TerminalOverrides::default(),
                );
                return false;
            }
            if self.buffer.len() < total_length as usize {
                break;
            }
            let frame: Vec<u8> = self.buffer.drain(..total_length as usize).collect();
            let event = match aws_core::event_stream::parse_event_frame(&frame, Default::default())
            {
                Ok(event) => event,
                Err(message) => {
                    self.fail(
                        out,
                        "corrupt_eventstream_frame",
                        "kiro_missing_terminal",
                        &message,
                        TerminalOverrides::default(),
                    );
                    return false;
                }
            };
            self.transport_state = "valid_complete_frame".to_string();
            self.validated_frames += 1;

            match self.process_event(&event, out) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(thrown) => {
                    if !thrown.is_buffer_exceeded() {
                        let Thrown::Message(message, _) = thrown;
                        if self.tool_validation_error.is_none() {
                            self.tool_validation_error = Some(message);
                        }
                        continue;
                    }
                    let Thrown::Message(message, _) = thrown;
                    self.fail(
                        out,
                        "integrity_buffer_exceeded",
                        "kiro_integrity_buffer_exceeded",
                        &message,
                        TerminalOverrides {
                            transport_state: Some(self.transport_state.clone()),
                            stop_disposition: Some("terminal_incomplete".to_string()),
                            ..Default::default()
                        },
                    );
                    return false;
                }
            }
        }

        // `if (state.validatedFrames > framesBefore && state.chunkIndex === chunksBefore)`
        // — frames were parsed but no delta reached the client in this read.
        out.idle_comment =
            self.validated_frames > frames_before && self.chunk_index == chunks_before;
        true
    }

    /// `finish(controller)`. Always terminal: sets `finished`.
    pub fn finish(&mut self, out: &mut TransformOutput) {
        out.finished = true;
        if self.finished {
            return;
        }
        if !self.buffer.is_empty() {
            self.fail(
                out,
                "incomplete_eventstream_frame",
                "kiro_missing_terminal",
                "Kiro EventStream ended with a truncated frame",
                TerminalOverrides {
                    transport_state: Some("incomplete_frame".to_string()),
                    ..Default::default()
                },
            );
            return;
        }
        self.transport_state = "clean_eof".to_string();

        let declared = stop_disposition(self.stop_reason.as_deref(), self.saw_tool_use);
        let declared_truncated_after_output = declared == "terminal_incomplete"
            && self
                .stop_reason
                .as_deref()
                .is_some_and(|r| KIRO_TRUNCATION_STOP_REASONS.contains(&r))
            && self.chunk_index > 0;

        if !declared_truncated_after_output
            && [
                "retryable_protocol_failure",
                "terminal_incomplete",
                "terminal_refusal",
                "unknown_failure",
            ]
            .contains(&declared)
        {
            let code = disposition_code(declared);
            let provenance = self
                .terminal_provenance
                .clone()
                .unwrap_or_else(|| "metadata_stop_reason".to_string());
            let message = format!(
                "Kiro ended with non-success stop reason: {}",
                self.stop_reason.clone().unwrap_or_default()
            );
            let transport = self.transport_state.clone();
            self.fail(
                out,
                &provenance,
                code,
                &message,
                TerminalOverrides {
                    transport_state: Some(transport),
                    stop_disposition: Some(declared.to_string()),
                    ..Default::default()
                },
            );
            return;
        }

        if let Err(Thrown::Message(message, _)) = self.emit_tools(out) {
            let transport = self.transport_state.clone();
            self.fail(
                out,
                "invalid_tool_call",
                "invalid_kiro_tool_call",
                &message,
                TerminalOverrides {
                    transport_state: Some(transport),
                    stop_disposition: Some("retryable_protocol_failure".to_string()),
                    ..Default::default()
                },
            );
            return;
        }

        if self.tool_validation_error.is_some()
            && !self.has_tool_calls
            && !self.has_text
            && !self.has_reasoning
            && !self.has_code
        {
            let message = self.tool_validation_error.clone().unwrap_or_default();
            let transport = self.transport_state.clone();
            self.fail(
                out,
                "invalid_tool_call",
                "invalid_kiro_tool_call",
                &message,
                TerminalOverrides {
                    transport_state: Some(transport),
                    stop_disposition: Some("retryable_protocol_failure".to_string()),
                    ..Default::default()
                },
            );
            return;
        }

        let has_output =
            self.has_text || self.has_reasoning || self.has_code || self.has_tool_calls;
        if !has_output && !self.explicit_stop {
            let transport = self.transport_state.clone();
            self.fail(
                out,
                "empty_response_eof",
                "kiro_missing_terminal",
                "Kiro EventStream ended without model output",
                TerminalOverrides {
                    transport_state: Some(transport),
                    ..Default::default()
                },
            );
            return;
        }

        let disposition = stop_disposition(self.stop_reason.as_deref(), self.has_tool_calls);
        let truncated_after_output = disposition == "terminal_incomplete"
            && self
                .stop_reason
                .as_deref()
                .is_some_and(|r| KIRO_TRUNCATION_STOP_REASONS.contains(&r))
            && self.chunk_index > 0;

        if !truncated_after_output
            && [
                "retryable_protocol_failure",
                "terminal_incomplete",
                "terminal_refusal",
                "unknown_failure",
            ]
            .contains(&disposition)
        {
            let code = disposition_code(disposition);
            let provenance = self
                .terminal_provenance
                .clone()
                .unwrap_or_else(|| "metadata_stop_reason".to_string());
            let message = format!(
                "Kiro ended with non-success stop reason: {}",
                self.stop_reason.clone().unwrap_or_default()
            );
            let transport = self.transport_state.clone();
            self.fail(
                out,
                &provenance,
                code,
                &message,
                TerminalOverrides {
                    transport_state: Some(transport),
                    stop_disposition: Some(disposition.to_string()),
                    ..Default::default()
                },
            );
            return;
        }

        let usage_total_zero = match self
            .usage
            .as_ref()
            .and_then(|usage| usage.get("total_tokens"))
        {
            Some(value) => js_number(Some(value)).is_none_or(|total| total == 0.0),
            None => true,
        };
        if self.has_metering && self.has_context_usage && usage_total_zero {
            let completion = if self.total_content_length > 0 {
                std::cmp::max(1, self.total_content_length / 4)
            } else {
                0
            };
            let prompt =
                (self.context_usage_percentage * self.context_window as f64 / 100.0).floor() as i64;
            let usage = self.usage.get_or_insert_with(Map::new);
            usage.insert("prompt_tokens".into(), json!(prompt));
            usage.insert("completion_tokens".into(), json!(completion));
            usage.insert("total_tokens".into(), json!(prompt + completion as i64));
        }

        let finish_reason = if truncated_after_output {
            "length"
        } else if self.has_tool_calls {
            "tool_calls"
        } else if disposition == "length" {
            "length"
        } else {
            "stop"
        };

        let final_usage = self.usage.clone().map(Value::Object);
        out.events
            .push(self.sse_chunk(json!({}), Some(finish_reason), final_usage.as_ref()));
        out.events.push(utils_core::sse::SSE_DONE.to_string());
        self.finished = true;

        let reported_disposition = if truncated_after_output {
            "length"
        } else {
            disposition
        };
        let detail = self
            .diagnostics(TerminalOverrides {
                terminal_provenance: Some(
                    self.terminal_provenance
                        .clone()
                        .unwrap_or_else(|| "clean_eventstream_eof".to_string()),
                ),
                transport_state: Some(self.transport_state.clone()),
                stop_disposition: Some(reported_disposition.to_string()),
            })
            .to_json();
        self.last_terminal = Some(detail.clone());
        out.terminal_state = Some(detail);
    }
}

/// `encodeSSEError(code, message, details)`.
pub fn encode_sse_error(code: &str, message: &str, details: Option<&Value>) -> String {
    let mut error = Map::new();
    error.insert("message".into(), Value::String(message.to_string()));
    error.insert("type".into(), json!("upstream_error"));
    error.insert("code".into(), Value::String(code.to_string()));
    if let Some(details) = details.filter(|d| !d.is_null()) {
        error.insert("details".into(), details.clone());
    }
    format!(
        "data: {}\n\n{}",
        json_compact(&json!({ "error": Value::Object(error) })),
        utils_core::sse::SSE_DONE
    )
}

fn disposition_code(disposition: &str) -> &'static str {
    match disposition {
        "retryable_protocol_failure" => "kiro_retryable_protocol_failure",
        "terminal_refusal" => "kiro_terminal_refusal",
        "terminal_incomplete" => "kiro_terminal_incomplete",
        _ => "kiro_unknown_stop_reason",
    }
}

/// `content.slice(n).replace(/^\n/u, "")`.
fn strip_one_leading_newline(value: &str) -> &str {
    value.strip_prefix('\n').unwrap_or(value)
}

/// `Number(value)` — the JS numeric coercion, `None` for `NaN`.
fn js_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Some(0.0)
            } else {
                trimmed.parse::<f64>().ok().filter(|n| n.is_finite())
            }
        }
        Value::Array(items) => {
            if items.is_empty() {
                Some(0.0)
            } else if items.len() == 1 {
                js_number(Some(&items[0]))
            } else {
                None
            }
        }
        Value::Object(_) => None,
    }
}

/// Render a JS number the way `JSON.stringify` would.
fn number_to_json(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
    }
}

/// Fields `fail()`/`finish()` override when building diagnostics.
#[derive(Default)]
struct TerminalOverrides {
    terminal_provenance: Option<String>,
    transport_state: Option<String>,
    stop_disposition: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_core::event_stream::encode_event_frame;

    const RESPONSE_ID: &str = "chatcmpl-1";
    const CREATED: i64 = 1_700_000_000;

    fn run(chunks: &[Vec<u8>]) -> (Vec<String>, TransformOutput) {
        let mut state = TransformState::new(
            RESPONSE_ID.to_string(),
            CREATED,
            "claude-sonnet-4.5".to_string(),
            200_000,
        );
        let mut all = Vec::new();
        for chunk in chunks {
            let mut out = TransformOutput::default();
            let keep_going = state.push_bytes(chunk, &mut out);
            all.extend(out.events.iter().cloned());
            if !keep_going {
                return (all, out);
            }
        }
        let mut out = TransformOutput::default();
        state.finish(&mut out);
        all.extend(out.events.iter().cloned());
        (all, out)
    }

    fn frame(event_type: &str, payload: Value) -> Vec<u8> {
        encode_event_frame(
            &[
                (":message-type", "event"),
                (":event-type", event_type),
                (":content-type", "application/json"),
            ],
            Some(&payload),
        )
    }

    /// Extract each `data:` JSON object, dropping `[DONE]` and comments.
    fn chunks(events: &[String]) -> Vec<Value> {
        let joined = events.join("");
        joined
            .split("\n\n")
            .filter_map(|block| block.strip_prefix("data: "))
            .filter(|data| *data != "[DONE]")
            .map(|data| serde_json::from_str(data).expect("json"))
            .collect()
    }

    #[test]
    fn the_first_delta_carries_the_assistant_role() {
        let (events, _) = run(&[
            frame("assistantResponseEvent", json!({"content": "a"})),
            frame("assistantResponseEvent", json!({"content": "b"})),
            frame("messageStopEvent", json!({"stopReason": "end_turn"})),
        ]);
        let parsed = chunks(&events);
        assert_eq!(parsed[0]["choices"][0]["delta"]["role"], json!("assistant"));
        assert_eq!(parsed[0]["choices"][0]["delta"]["content"], json!("a"));
        assert!(parsed[1]["choices"][0]["delta"].get("role").is_none());
    }

    #[test]
    fn a_frame_read_that_emits_nothing_asks_for_the_idle_comment() {
        let mut state =
            TransformState::new(RESPONSE_ID.to_string(), CREATED, "m".to_string(), 200_000);
        // A metadata frame with no reasons produces no delta.
        let mut out = TransformOutput::default();
        state.push_bytes(
            &frame("contextUsageEvent", json!({"contextUsagePercentage": 1})),
            &mut out,
        );
        assert!(out.events.is_empty());
        assert!(out.idle_comment, "frames validated, no delta");

        // A frame that does emit a delta must not ask for the comment.
        let mut out = TransformOutput::default();
        state.push_bytes(
            &frame("assistantResponseEvent", json!({"content": "x"})),
            &mut out,
        );
        assert!(!out.events.is_empty());
        assert!(!out.idle_comment);
    }

    #[test]
    fn a_fragment_type_switch_is_rejected_but_other_tools_survive() {
        let (events, _) = run(&[
            frame(
                "toolUseEvent",
                json!({"name": "f", "toolUseId": "t1", "input": "{\"a\""}),
            ),
            frame(
                "toolUseEvent",
                json!({"name": "f", "toolUseId": "t1", "input": {"a": 1}}),
            ),
            frame(
                "toolUseEvent",
                json!({"name": "g", "toolUseId": "t2", "input": {"b": 2}}),
            ),
            frame("messageStopEvent", json!({"stopReason": "tool_use"})),
        ]);
        let parsed = chunks(&events);
        let names: Vec<&str> = parsed
            .iter()
            .filter_map(|c| c["choices"][0]["delta"]["tool_calls"][0]["function"]["name"].as_str())
            .collect();
        // t1 is dropped: the type switch throws, and its earlier string
        // fragment is not valid object JSON. Only the untouched call survives.
        // Measured against the live executor (see the fragment-type-switch case
        // in the crosscheck).
        assert_eq!(names, ["g"]);
    }

    #[test]
    fn tool_arguments_are_billed_as_output_bytes() {
        let (events, _) = run(&[
            frame(
                "toolUseEvent",
                json!({"name": "f", "toolUseId": "t1", "input": {"a": 1}}),
            ),
            frame("messageStopEvent", json!({"stopReason": "tool_use"})),
        ]);
        let parsed = chunks(&events);
        let last = parsed.last().expect("completion chunk");
        assert_eq!(last["choices"][0]["finish_reason"], json!("tool_calls"));
        // No metrics, so usage stays absent rather than being invented.
        assert!(last.get("usage").is_none());
    }

    #[test]
    fn metering_plus_context_derives_usage_only_when_metrics_are_absent() {
        let (events, _) = run(&[
            frame("assistantResponseEvent", json!({"content": "abcdefgh"})),
            frame("contextUsageEvent", json!({"contextUsagePercentage": 50})),
            frame("meteringEvent", json!({"usage": 1})),
            frame("messageStopEvent", json!({"stopReason": "end_turn"})),
        ]);
        let last = chunks(&events).pop().expect("completion");
        // prompt = 50% of 200000, completion = max(1, 8 / 4)
        assert_eq!(last["usage"]["prompt_tokens"], json!(100_000));
        assert_eq!(last["usage"]["completion_tokens"], json!(2));
        assert_eq!(last["usage"]["total_tokens"], json!(100_002));
    }

    #[test]
    fn an_error_event_fails_with_the_upstream_provenance() {
        // `:message-type` carries the leading colon; `message-type` does not and
        // is treated as an ordinary event header (measured against the source).
        let (events, out) = run(&[encode_event_frame(
            &[(":message-type", "error"), (":event-type", "error")],
            Some(&json!({"message": "boom"})),
        )]);
        let terminal = out.terminal_state.expect("terminal");
        assert_eq!(
            terminal["terminal_provenance"],
            json!("upstream_eventstream_error")
        );
        assert_eq!(terminal["transport_state"], json!("upstream_error"));
        assert!(events
            .join("")
            .contains("\"code\":\"kiro_upstream_eventstream_error\""));
        // The error frame ends with the shared DONE sentinel.
        assert!(events.join("").ends_with("data: [DONE]\n\n"));
    }

    #[test]
    fn a_truncated_frame_at_eof_is_terminal() {
        let full = frame("assistantResponseEvent", json!({"content": "x"}));
        let (events, out) = run(&[full[..full.len() - 4].to_vec()]);
        let terminal = out.terminal_state.expect("terminal");
        assert_eq!(
            terminal["terminal_provenance"],
            json!("incomplete_eventstream_frame")
        );
        assert_eq!(terminal["transport_state"], json!("incomplete_frame"));
        assert!(events.join("").contains("kiro_missing_terminal"));
    }

    #[test]
    fn finish_is_idempotent() {
        let mut state = TransformState::new(RESPONSE_ID.to_string(), CREATED, "m".to_string(), 1);
        let mut out = TransformOutput::default();
        state.finish(&mut out);
        assert!(state.is_finished());
        let mut again = TransformOutput::default();
        state.finish(&mut again);
        assert!(again.events.is_empty(), "a second finish emits nothing");
    }
}
