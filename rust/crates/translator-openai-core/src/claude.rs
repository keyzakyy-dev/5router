//! Port of the Claude ↔ OpenAI translator pair (ADR-066).
//!
//! | JS | Rust |
//! |---|---|
//! | `request/claude-to-openai.js` `claudeToOpenAIRequest` | [`claude_to_openai_request`] |
//! | `response/claude-to-openai.js` `claudeToOpenAIResponse` | [`claude_to_openai_response`] |
//!
//! Both are stateful in the source only through `Date.now()` and, on the
//! response side, a per-stream object with two `Map`s (`toolCalls` keyed by the
//! Claude block index, `toolNameMap` for OAuth-cloaked names). The clock and the
//! state are injected; the maps live in [`ClaudeResponseState`].
//!
//! Key order is part of the contract in three places, all reproduced:
//! `state.usage` (`prompt_tokens`, `completion_tokens`, `total_tokens`,
//! `input_tokens`, `output_tokens`, then the two conditional cache keys), the
//! request object's optional fields, and `message_stop`'s chunk-then-`usage`
//! spread.

use finish_reason_core::to_openai_finish;
use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::image::encode_data_uri;
use schema_translator::concerns::max_tokens::adjust_max_tokens_default;
use schema_translator::concerns::message::{
    collapse_text_parts, strip_anthropic_billing_header, CollapsedParts,
};
use schema_translator::concerns::reasoning::reasoning_delta;
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};
use usage_core::to_openai_usage;

const OPENAI_BLOCK_TEXT: &str = "text";
const OPENAI_BLOCK_IMAGE_URL: &str = "image_url";
const OPENAI_BLOCK_FUNCTION: &str = "function";
const CLAUDE_BLOCK_TEXT: &str = "text";
const CLAUDE_BLOCK_IMAGE: &str = "image";
const CLAUDE_BLOCK_TOOL_USE: &str = "tool_use";
const CLAUDE_BLOCK_TOOL_RESULT: &str = "tool_result";
const CLAUDE_BLOCK_SERVER_TOOL_USE: &str = "server_tool_use";

/// `opts` for both directions. The request side reads `preserveCacheControl`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeTranslateOptions {
    pub preserve_cache_control: bool,
}

// ---------------------------------------------------------------------------
// request: claude → openai
// ---------------------------------------------------------------------------

/// `claudeToOpenAIRequest(model, body, stream, credentials, opts)`.
///
/// `credentials` is unused by the source body (it destructures nothing), so it
/// is absent here. `stream` is written unconditionally — `None` is JS
/// `undefined`, which drops the key from the serialised request.
pub fn claude_to_openai_request(
    model: &Value,
    body: &Value,
    stream: Option<&Value>,
    opts: ClaudeTranslateOptions,
) -> Value {
    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    // `messages` is placed second, before `stream`, and filled later. The
    // placeholder is overwritten at the end: `serde_json`'s map keeps the
    // position of an existing key on insert, so the byte order stays the
    // source's (`model`, `messages`, `stream`, …).
    result.insert("messages".into(), Value::Array(Vec::new()));
    let mut messages_out: Vec<Value> = Vec::new();
    if let Some(stream) = stream {
        result.insert("stream".into(), stream.clone());
    }

    // `if (body.max_tokens)` — falsy (including 0) skips the whole branch.
    if body.get("max_tokens").is_some_and(js_truthy) {
        result.insert("max_tokens".into(), adjust_max_tokens_default(body));
    }
    if let Some(temperature) = body.get("temperature") {
        result.insert("temperature".into(), temperature.clone());
    }

    if let Some(system) = body.get("system").filter(|v| js_truthy(v)) {
        let system_content = build_system_content(system, opts);
        let non_empty = match &system_content {
            Value::Array(parts) => !parts.is_empty(),
            other => js_truthy(other),
        };
        if non_empty {
            let mut msg = Map::new();
            msg.insert("role".into(), json!(ROLE_SYSTEM));
            msg.insert("content".into(), system_content);
            messages_out.push(Value::Object(msg));
        }
    }

    if let Some(Value::Array(messages)) = body.get("messages") {
        for msg in messages {
            match convert_claude_message(msg, opts) {
                // `convertClaudeMessage` returns one message, an array of them,
                // or null.
                Some(Value::Array(parts)) => messages_out.extend(parts),
                Some(single) => messages_out.push(single),
                None => {}
            }
        }
    }
    // Runs on the whole list, after every message is converted.
    fix_missing_tool_responses_openai(&mut messages_out);
    result.insert("messages".into(), Value::Array(messages_out));

    if let Some(Value::Array(tools)) = body.get("tools").filter(|v| js_truthy(v)) {
        let converted: Vec<Value> = tools
            .iter()
            .map(|tool| {
                let description = tool
                    .get("description")
                    .filter(|v| js_truthy(v))
                    .map(js_number_core::js_string)
                    .unwrap_or_default();
                let parameters = tool
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                json!({
                    "type": OPENAI_BLOCK_FUNCTION,
                    "function": {
                        "name": tool.get("name").cloned().unwrap_or(Value::Null),
                        "description": description,
                        "parameters": parameters,
                    },
                })
            })
            .collect();
        result.insert("tools".into(), Value::Array(converted));
    }

    if let Some(choice) = body.get("tool_choice").filter(|v| js_truthy(v)) {
        result.insert("tool_choice".into(), convert_tool_choice(choice));
    }

    // The three-way reasoning_effort fallback is an `else if` chain in source.
    if let Some(v) = body.get("reasoning_effort") {
        result.insert("reasoning_effort".into(), v.clone());
    } else if let Some(v) = body.get("output_config").and_then(|c| c.get("effort")) {
        result.insert("reasoning_effort".into(), v.clone());
    } else if let Some(v) = body.get("reasoning").and_then(|r| r.get("effort")) {
        result.insert("reasoning_effort".into(), v.clone());
    }

    if let Some(reasoning) = body.get("reasoning") {
        result.insert("reasoning".into(), reasoning.clone());
    }

    Value::Object(result)
}

/// The system-message content, including the `preserveCacheControl` variant.
fn build_system_content(system: &Value, opts: ClaudeTranslateOptions) -> Value {
    let preserve_cc = opts.preserve_cache_control;
    let blocks = match system {
        Value::Array(blocks) => Some(blocks),
        _ => None,
    };

    let mut system_content = match blocks {
        Some(blocks) => {
            let parts: Vec<String> = blocks
                .iter()
                .map(|s| strip_anthropic_billing_header(&text_of(s)))
                .filter(|s| !s.is_empty())
                .collect();
            Value::String(parts.join("\n"))
        }
        None => Value::String(strip_anthropic_billing_header(&js_number_core::js_string(
            system,
        ))),
    };

    let has_cache_control =
        blocks.is_some_and(|b| b.iter().any(|s| js_truthy_field(s, "cache_control")));
    if preserve_cc && has_cache_control {
        let blocks = blocks.expect("checked by has_cache_control");
        let mut system_parts: Vec<Value> = Vec::new();
        for block in blocks {
            let text = strip_anthropic_billing_header(&text_of(block));
            if !text.is_empty() {
                let mut part = Map::new();
                part.insert("type".into(), json!(OPENAI_BLOCK_TEXT));
                part.insert("text".into(), Value::String(text));
                if let Some(cc) = block.get("cache_control").filter(|v| js_truthy(v)) {
                    part.insert("cache_control".into(), cc.clone());
                }
                system_parts.push(Value::Object(part));
            } else if js_truthy_field(block, "cache_control") && !system_parts.is_empty() {
                // A billing-only block must not lose its prefix cache boundary:
                // it moves onto the previous part.
                let last = system_parts.last_mut().expect("non-empty");
                if let Some(cc) = block.get("cache_control") {
                    last.as_object_mut()
                        .expect("object")
                        .insert("cache_control".into(), cc.clone());
                }
            }
        }
        let any_cc = system_parts
            .iter()
            .any(|s| js_truthy_field(s, "cache_control"));
        system_content = if any_cc {
            Value::Array(system_parts)
        } else {
            Value::String(
                system_parts
                    .iter()
                    .map(|s| js_number_core::js_string(s.get("text").unwrap_or(&Value::Null)))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        };
    }

    system_content
}

/// `s.text || ""` — a non-string falls back to `""` because `||` on a number is
/// truthy but `stripAnthropicBillingHeader` rejects non-strings anyway.
fn text_of(s: &Value) -> String {
    match s.get("text") {
        Some(Value::String(t)) => t.clone(),
        _ => String::new(),
    }
}

fn js_truthy_field(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(js_truthy)
}

/// `fixMissingToolResponsesOpenAI(messages)` — inserts a placeholder tool
/// reply for each `tool_calls` id with no **immediately following** `tool` reply.
///
/// The scan is on contiguous tool replies only (a non-tool message ends the
/// run), and `i` advances past the inserted block.
fn fix_missing_tool_responses_openai(messages: &mut Vec<Value>) {
    let mut i = 0usize;
    while i < messages.len() {
        let (call_ids, is_assistant_with_calls) = {
            let msg = &messages[i];
            let role_ok = msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT);
            let calls = msg.get("tool_calls").and_then(Value::as_array);
            match (role_ok, calls) {
                (true, Some(calls)) if !calls.is_empty() => (
                    calls
                        .iter()
                        .map(|tc| tc.get("id").cloned().unwrap_or(Value::Null))
                        .collect::<Vec<_>>(),
                    true,
                ),
                _ => (Vec::new(), false),
            }
        };

        if is_assistant_with_calls {
            let mut responded: Vec<Value> = Vec::new();
            let mut insert_position = i + 1;
            let mut j = i + 1;
            while j < messages.len() {
                let next = &messages[j];
                let is_tool_reply = next.get("role").and_then(Value::as_str) == Some(ROLE_TOOL)
                    && next.get("tool_call_id").is_some_and(js_truthy);
                if !is_tool_reply {
                    break;
                }
                if let Some(id) = next.get("tool_call_id") {
                    responded.push(id.clone());
                }
                insert_position = j + 1;
                j += 1;
            }

            let missing: Vec<Value> = call_ids
                .into_iter()
                .filter(|id| !responded.contains(id))
                .collect();
            if !missing.is_empty() {
                let missing_responses: Vec<Value> = missing
                    .iter()
                    .map(|id| {
                        json!({
                            "role": ROLE_TOOL,
                            "tool_call_id": id,
                            "content": "[No response received]",
                        })
                    })
                    .collect();
                let count = missing_responses.len();
                messages.splice(insert_position..insert_position, missing_responses);
                i = insert_position + count - 1;
            }
        }
        i += 1;
    }
}

/// `systemReminderText(content)` — a mid-conversation system turn becomes a
/// user turn wrapped in `<instructions>`.
fn system_reminder_text(content: &Value) -> String {
    let parts: Vec<String> = match content {
        Value::Array(blocks) => blocks
            .iter()
            .filter(|c| c.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TEXT))
            .map(text_of)
            .collect(),
        Value::String(s) => vec![s.clone()],
        _ => vec![String::new()],
    };
    let text = parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return String::new();
    }
    format!("<instructions>\n{text}\n</instructions>")
}

/// `convertClaudeMessage(msg, opts)` — one message, an array, or `None`.
fn convert_claude_message(msg: &Value, opts: ClaudeTranslateOptions) -> Option<Value> {
    // A bare-object content is normalised to a one-element array **before** the
    // role branch, because `systemReminderText` only reads arrays and strings.
    let content = match msg.get("content") {
        Some(Value::Object(_)) => {
            let mut normalized = msg.clone();
            normalized.as_object_mut().expect("object").insert(
                "content".into(),
                Value::Array(vec![msg.get("content").expect("matched").clone()]),
            );
            normalized.get("content").cloned().expect("inserted")
        }
        other => other.cloned().unwrap_or(Value::Null),
    };

    if msg.get("role").and_then(Value::as_str) == Some(ROLE_SYSTEM) {
        let text = system_reminder_text(&content);
        return (!text.is_empty()).then(|| json!({"role": ROLE_USER, "content": text}));
    }

    let role = match msg.get("role").and_then(Value::as_str) {
        Some(ROLE_USER) | Some(ROLE_TOOL) => ROLE_USER,
        _ => ROLE_ASSISTANT,
    };

    if let Value::String(s) = &content {
        return Some(json!({"role": role, "content": s}));
    }

    let Value::Array(blocks) = &content else {
        return None;
    };

    let mut parts: Vec<Value> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut tool_results: Vec<Value> = Vec::new();

    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some(CLAUDE_BLOCK_TEXT) => {
                let mut part = Map::new();
                part.insert("type".into(), json!(OPENAI_BLOCK_TEXT));
                part.insert(
                    "text".into(),
                    block.get("text").cloned().unwrap_or(Value::Null),
                );
                if opts.preserve_cache_control {
                    if let Some(cc) = block.get("cache_control").filter(|v| js_truthy(v)) {
                        part.insert("cache_control".into(), cc.clone());
                    }
                }
                parts.push(Value::Object(part));
            }
            Some(CLAUDE_BLOCK_IMAGE) => {
                let source = block.get("source");
                if source.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("base64") {
                    let media_type = source
                        .and_then(|s| s.get("media_type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let data = source
                        .and_then(|s| s.get("data"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    parts.push(json!({
                        "type": OPENAI_BLOCK_IMAGE_URL,
                        "image_url": { "url": encode_data_uri(media_type, data) },
                    }));
                }
            }
            Some(CLAUDE_BLOCK_TOOL_USE) => {
                let input = block
                    .get("input")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                tool_calls.push(json!({
                    "id": block.get("id").cloned().unwrap_or(Value::Null),
                    "type": OPENAI_BLOCK_FUNCTION,
                    "function": {
                        "name": block.get("name").cloned().unwrap_or(Value::Null),
                        "arguments": js_number_core::js_json_stringify(&input),
                    },
                }));
            }
            Some(CLAUDE_BLOCK_TOOL_RESULT) => {
                let result = &block.get("content").cloned().unwrap_or(Value::Null);
                let mut result_images: Vec<Value> = Vec::new();
                let result_content = match result {
                    Value::String(s) => s.clone(),
                    Value::Array(items) => {
                        for c in items {
                            let is_image =
                                c.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_IMAGE);
                            let is_base64 = c
                                .get("source")
                                .and_then(|s| s.get("type"))
                                .and_then(Value::as_str)
                                == Some("base64");
                            if is_image && is_base64 {
                                let source = c.get("source").expect("checked");
                                result_images.push(json!({
                                    "type": OPENAI_BLOCK_IMAGE_URL,
                                    "image_url": {
                                        "url": encode_data_uri(
                                            source.get("media_type").and_then(Value::as_str).unwrap_or(""),
                                            source.get("data").and_then(Value::as_str).unwrap_or(""),
                                        ),
                                    },
                                }));
                            }
                        }
                        let text_only: Vec<String> = items
                            .iter()
                            .filter(|c| {
                                c.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TEXT)
                            })
                            .map(|c| {
                                js_number_core::js_string(c.get("text").unwrap_or(&Value::Null))
                            })
                            .collect();
                        let joined = text_only.join("\n");
                        if joined.is_empty() {
                            if result_images.is_empty() {
                                js_number_core::js_json_stringify(result)
                            } else {
                                String::new()
                            }
                        } else {
                            joined
                        }
                    }
                    Value::Null => String::new(),
                    other if js_truthy(other) => js_number_core::js_json_stringify(other),
                    _ => String::new(),
                };

                tool_results.push(json!({
                    "role": ROLE_TOOL,
                    "tool_call_id": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                    "content": result_content,
                }));

                // The OpenAI tool role is text-only: any image a tool returned is
                // handed to the model in the user turn that follows, tagged with
                // the call it came from.
                if !result_images.is_empty() {
                    let id =
                        js_number_core::js_string(block.get("tool_use_id").unwrap_or(&Value::Null));
                    parts.push(json!({
                        "type": OPENAI_BLOCK_TEXT,
                        "text": format!("[Image from tool result {id}]"),
                    }));
                    parts.extend(result_images);
                }
            }
            _ => {}
        }
    }

    if !tool_results.is_empty() {
        if !parts.is_empty() {
            let mut out = tool_results;
            out.push(json!({
                "role": ROLE_USER,
                "content": collapse(&parts, opts),
            }));
            return Some(Value::Array(out));
        }
        return Some(Value::Array(tool_results));
    }

    if !tool_calls.is_empty() {
        let mut result = Map::new();
        result.insert("role".into(), json!(ROLE_ASSISTANT));
        if !parts.is_empty() {
            result.insert("content".into(), collapse(&parts, opts));
        }
        result.insert("tool_calls".into(), Value::Array(tool_calls));
        return Some(Value::Object(result));
    }

    if !parts.is_empty() {
        return Some(json!({
            "role": role,
            "content": collapse(&parts, opts),
        }));
    }

    if blocks.is_empty() {
        return Some(json!({"role": role, "content": ""}));
    }

    None
}

/// `collapseTextParts(parts, opts)` — a lone text part becomes its `text`,
/// otherwise the array is returned as-is.
///
/// `Text(None)` (a part with no `text` key) serialises as `null`, which is what
/// the source's `undefined` becomes once assigned to `content`.
fn collapse(parts: &[Value], opts: ClaudeTranslateOptions) -> Value {
    let preserve = opts.preserve_cache_control.then_some(&Value::Bool(true));
    match collapse_text_parts(&Value::Array(parts.to_vec()), preserve) {
        CollapsedParts::Text(Some(v)) => v,
        CollapsedParts::Text(None) => Value::Null,
        CollapsedParts::Unchanged => Value::Array(parts.to_vec()),
    }
}

/// `convertToolChoice(choice)`.
fn convert_tool_choice(choice: &Value) -> Value {
    if !js_truthy(choice) {
        return json!("auto");
    }
    if let Value::String(s) = choice {
        return Value::String(s.clone());
    }
    match choice.get("type").and_then(Value::as_str) {
        Some("auto") => json!("auto"),
        Some("any") => json!("required"),
        Some("tool") => json!({
            "type": OPENAI_BLOCK_FUNCTION,
            "function": { "name": choice.get("name").cloned().unwrap_or(Value::Null) },
        }),
        _ => json!("auto"),
    }
}

// ---------------------------------------------------------------------------
// response: claude → openai
// ---------------------------------------------------------------------------

/// One tool call the response side is accumulating.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAIToolCall {
    pub index: i64,
    pub id: Value,
    pub name: Value,
    pub arguments: String,
}

/// `state` for one Claude → OpenAI response stream.
#[derive(Debug, Default, Clone)]
pub struct ClaudeResponseState {
    pub message_id: Option<Value>,
    pub model: Option<Value>,
    pub tool_call_index: i64,
    /// `state.usage`, kept as a `Map` so its key order is the source's.
    pub usage: Option<Map<String, Value>>,
    /// `state.toolCalls`, keyed by the Claude block index.
    pub tool_calls: Vec<(Value, OpenAIToolCall)>,
    pub text_block_started: bool,
    pub thinking_block_started: bool,
    /// `state.serverToolBlockIndex` — `-1`/absent is `None`.
    pub server_tool_block_index: Option<i64>,
    pub finish_reason: Option<Value>,
    pub finish_reason_sent: bool,
    /// `state.toolNameMap` — OAuth-cloaked tool names, restored on the way out.
    pub tool_name_map: Option<Vec<(String, Value)>>,
}

/// `claudeToOpenAIResponse(chunk, state)`.
pub fn claude_to_openai_response(
    chunk: &Value,
    state: &mut ClaudeResponseState,
    now_ms: i64,
) -> Option<Vec<Value>> {
    if !js_truthy(chunk) {
        return None;
    }

    let mut results: Vec<Value> = Vec::new();
    let event = chunk.get("type").and_then(Value::as_str).unwrap_or("");

    match event {
        "message_start" => {
            let message = chunk.get("message");
            state.message_id = Some(
                message
                    .and_then(|m| m.get("id"))
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(format!("msg_{now_ms}"))),
            );
            state.model = message.and_then(|m| m.get("model")).cloned();
            state.tool_call_index = 0;

            if let Some(start_usage @ Value::Object(_)) = message.and_then(|m| m.get("usage")) {
                let input_tokens = number_or_zero(start_usage.get("input_tokens"));
                let cache_read = number_or_zero(start_usage.get("cache_read_input_tokens"));
                let cache_creation = number_or_zero(start_usage.get("cache_creation_input_tokens"));
                let prompt = input_tokens + cache_read + cache_creation;

                let mut usage = Map::new();
                usage.insert("prompt_tokens".into(), json!(prompt));
                usage.insert("completion_tokens".into(), json!(0));
                usage.insert("total_tokens".into(), json!(prompt));
                usage.insert("input_tokens".into(), json!(input_tokens));
                usage.insert("output_tokens".into(), json!(0));
                if cache_read > 0.0 {
                    usage.insert("cache_read_input_tokens".into(), json!(cache_read));
                }
                if cache_creation > 0.0 {
                    usage.insert("cache_creation_input_tokens".into(), json!(cache_creation));
                }
                state.usage = Some(usage);
            }
            results.push(create_chunk(
                state,
                &json!({"role": ROLE_ASSISTANT}),
                None,
                now_ms,
            ));
        }
        "content_block_start" => {
            let block = chunk.get("content_block");
            if block.and_then(|b| b.get("type")).and_then(Value::as_str)
                == Some(CLAUDE_BLOCK_SERVER_TOOL_USE)
            {
                state.server_tool_block_index = chunk.get("index").and_then(Value::as_i64);
                return non_empty(results);
            }
            let block_type = block.and_then(|b| b.get("type")).and_then(Value::as_str);
            if block_type == Some(CLAUDE_BLOCK_TEXT) {
                state.text_block_started = true;
            } else if block_type == Some(CLAUDE_BLOCK_TOOL_USE) {
                let index = state.tool_call_index;
                state.tool_call_index += 1;
                let raw_name = block
                    .and_then(|b| b.get("name"))
                    .cloned()
                    .unwrap_or(Value::Null);
                let name = state
                    .tool_name_map
                    .as_ref()
                    .and_then(|map| {
                        raw_name
                            .as_str()
                            .and_then(|n| map.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()))
                    })
                    .unwrap_or(raw_name);
                let call = OpenAIToolCall {
                    index,
                    id: block
                        .and_then(|b| b.get("id"))
                        .cloned()
                        .unwrap_or(Value::Null),
                    name,
                    arguments: String::new(),
                };
                state.tool_calls.push((
                    chunk.get("index").cloned().unwrap_or(Value::Null),
                    call.clone(),
                ));
                results.push(create_chunk(
                    state,
                    &json!({"tool_calls": [tool_call_delta(&call, Some(""))]}),
                    None,
                    now_ms,
                ));
            }
        }
        "content_block_delta" => {
            if chunk.get("index").and_then(Value::as_i64) == state.server_tool_block_index {
                return non_empty(results);
            }
            let delta = chunk.get("delta");
            let delta_type = delta.and_then(|d| d.get("type")).and_then(Value::as_str);
            match delta_type {
                Some("text_delta") => {
                    if let Some(text) = delta.and_then(|d| d.get("text")).filter(|v| js_truthy(v)) {
                        results.push(create_chunk(state, &json!({"content": text}), None, now_ms));
                    }
                }
                Some("thinking_delta") => {
                    if let Some(thinking) = delta
                        .and_then(|d| d.get("thinking"))
                        .filter(|v| js_truthy(v))
                    {
                        results.push(create_chunk(
                            state,
                            &reasoning_delta(&js_number_core::js_string(thinking), None),
                            None,
                            now_ms,
                        ));
                    }
                }
                Some("input_json_delta") => {
                    if let Some(partial) = delta
                        .and_then(|d| d.get("partial_json"))
                        .filter(|v| js_truthy(v))
                    {
                        let block_index = chunk.get("index").cloned().unwrap_or(Value::Null);
                        if let Some((_, call)) =
                            state.tool_calls.iter_mut().find(|(k, _)| *k == block_index)
                        {
                            call.arguments.push_str(&js_number_core::js_string(partial));
                            let arguments = partial.clone();
                            let frame = json!({
                                "tool_calls": [{
                                    "index": call.index,
                                    "id": call.id,
                                    "function": { "arguments": arguments },
                                }],
                            });
                            results.push(create_chunk(state, &frame, None, now_ms));
                        }
                    }
                }
                _ => {}
            }
        }
        "content_block_stop" => {
            if chunk.get("index").and_then(Value::as_i64) == state.server_tool_block_index {
                state.server_tool_block_index = Some(-1);
                return non_empty(results);
            }
            state.text_block_started = false;
            state.thinking_block_started = false;
        }
        "message_delta" => {
            if let Some(usage @ Value::Object(_)) = chunk.get("usage") {
                let prev = state.usage.clone().unwrap_or_default();
                let input_tokens = number_or_prev(usage.get("input_tokens"), &prev, "input_tokens");
                let output_tokens = number_or_zero(usage.get("output_tokens"));
                let cache_read = number_or_prev(
                    usage.get("cache_read_input_tokens"),
                    &prev,
                    "cache_read_input_tokens",
                );
                let cache_creation = number_or_prev(
                    usage.get("cache_creation_input_tokens"),
                    &prev,
                    "cache_creation_input_tokens",
                );
                let prompt = input_tokens + cache_read + cache_creation;

                let mut merged = Map::new();
                merged.insert("prompt_tokens".into(), json!(prompt));
                merged.insert("completion_tokens".into(), json!(output_tokens));
                merged.insert("total_tokens".into(), json!(prompt + output_tokens));
                merged.insert("input_tokens".into(), json!(input_tokens));
                merged.insert("output_tokens".into(), json!(output_tokens));
                if cache_read > 0.0 {
                    merged.insert("cache_read_input_tokens".into(), json!(cache_read));
                }
                if cache_creation > 0.0 {
                    merged.insert("cache_creation_input_tokens".into(), json!(cache_creation));
                }
                state.usage = Some(merged);
            }

            let stop_reason = chunk
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .filter(|v| js_truthy(v));
            if let Some(stop_reason) = stop_reason {
                state.finish_reason = to_openai_finish(Some(stop_reason), &json!("claude"));
                // A refusal carries no content blocks at all; surface Anthropic's
                // explanation so the client shows why the turn is empty.
                let refusal_note = if stop_reason.as_str() == Some("refusal") {
                    chunk
                        .get("delta")
                        .and_then(|d| d.get("stop_details"))
                        .and_then(|d| d.get("explanation"))
                        .filter(|v| js_truthy(v))
                        .cloned()
                } else {
                    None
                };
                if let Some(note) = refusal_note {
                    results.push(create_chunk(state, &json!({"content": note}), None, now_ms));
                }
                let final_chunk =
                    create_chunk(state, &json!({}), state.finish_reason.as_ref(), now_ms);

                let mut final_chunk = final_chunk;
                if let Some(usage) = &state.usage {
                    // Built from the merged state, not the delta chunk alone.
                    let mut raw = Map::new();
                    raw.insert("input_tokens".into(), json!(num(usage, "input_tokens")));
                    raw.insert("output_tokens".into(), json!(num(usage, "output_tokens")));
                    if let Some(v) = usage.get("cache_read_input_tokens") {
                        raw.insert("cache_read_input_tokens".into(), v.clone());
                    }
                    if let Some(v) = usage.get("cache_creation_input_tokens") {
                        raw.insert("cache_creation_input_tokens".into(), v.clone());
                    }
                    final_chunk
                        .as_object_mut()
                        .expect("chunk is an object")
                        .insert(
                            "usage".into(),
                            to_openai_usage(&Value::Object(raw), "claude").unwrap_or(Value::Null),
                        );
                }

                results.push(final_chunk);
                state.finish_reason_sent = true;
            }
        }
        // The guard is the source's `if (!state.finishReasonSent)`.
        "message_stop" if !state.finish_reason_sent => {
            {
                let finish_reason = state
                    .finish_reason
                    .clone()
                    .filter(js_truthy)
                    .unwrap_or_else(|| {
                        json!(if state.tool_calls.is_empty() {
                            "stop"
                        } else {
                            "tool_calls"
                        })
                    });
                let mut chunk = create_chunk(state, &json!({}), Some(&finish_reason), now_ms);
                if let Some(usage) = &state.usage {
                    let mut usage_obj = Map::new();
                    usage_obj.insert("prompt_tokens".into(), json!(num(usage, "input_tokens")));
                    usage_obj.insert(
                        "completion_tokens".into(),
                        json!(num(usage, "output_tokens")),
                    );
                    usage_obj.insert(
                        "total_tokens".into(),
                        json!(num(usage, "input_tokens") + num(usage, "output_tokens")),
                    );
                    // `{ ...createChunk(...), ...usageObj }` — `usage` lands last.
                    chunk
                        .as_object_mut()
                        .expect("chunk is an object")
                        .insert("usage".into(), Value::Object(usage_obj));
                }
                results.push(chunk);
                state.finish_reason_sent = true;
            }
        }
        _ => {}
    }

    non_empty(results)
}

/// `return results.length > 0 ? results : null`.
fn non_empty(results: Vec<Value>) -> Option<Vec<Value>> {
    (!results.is_empty()).then_some(results)
}

/// `createChunk(state, delta, finishReason)` — `Date.now()` is read **per chunk**
/// in the source, so `now_ms` is passed down rather than hoisted.
fn create_chunk(
    state: &ClaudeResponseState,
    delta: &Value,
    finish_reason: Option<&Value>,
    now_ms: i64,
) -> Value {
    let id = format!(
        "chatcmpl-{}",
        state
            .message_id
            .as_ref()
            .map(js_number_core::js_string)
            .unwrap_or_default()
    );
    let created = Value::from(now_ms.div_euclid(1000));
    build_chunk(
        ChunkMeta {
            id: &Value::String(id),
            created: &created,
            model: state.model.as_ref().unwrap_or(&Value::Null),
        },
        delta,
        finish_reason,
    )
}

/// The `tool_calls[0]` shape a `content_block_start` emits.
fn tool_call_delta(call: &OpenAIToolCall, arguments: Option<&str>) -> Value {
    let mut obj = Map::new();
    obj.insert("index".into(), json!(call.index));
    obj.insert("id".into(), call.id.clone());
    obj.insert("type".into(), json!(OPENAI_BLOCK_FUNCTION));
    let mut function = Map::new();
    function.insert("name".into(), call.name.clone());
    function.insert("arguments".into(), json!(arguments.unwrap_or("")));
    obj.insert("function".into(), Value::Object(function));
    Value::Object(obj)
}

/// `typeof v === "number" ? v : 0`.
fn number_or_zero(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).unwrap_or(0.0)
}

/// `typeof v === "number" ? v : (prev[k] || 0)`.
fn number_or_prev(v: Option<&Value>, prev: &Map<String, Value>, key: &str) -> f64 {
    match v.and_then(Value::as_f64) {
        Some(n) => n,
        None => num(prev, key),
    }
}

/// `m[k] || 0` for the usage map.
fn num(m: &Map<String, Value>, key: &str) -> f64 {
    m.get(key)
        .and_then(Value::as_f64)
        .filter(|n| *n != 0.0)
        .unwrap_or(0.0)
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
