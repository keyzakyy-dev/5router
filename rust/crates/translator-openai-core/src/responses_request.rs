//! Port of `open-sse/translator/request/openai-responses.js` (ADR-067) — the two
//! Responses request pairs the dispatch table was missing.
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiResponsesToOpenAIRequest` | [`openai_responses_to_openai_request`] |
//! | `openaiToOpenAIResponsesRequest` | [`openai_to_openai_responses_request`] |
//! | `normalizeResponsesInput` | [`normalize_responses_input`] |
//! | `clampResponsesCallId` | [`clamp_responses_call_id`] |
//! | `coerceResponsesArguments` / `coerceResponsesOutput` | same names |
//!
//! The response halves of these pairs already live in [`super::openai_responses`];
//! only the request side was absent.
//!
//! # Injected clock and counter
//!
//! `clampResponsesCallId` mints `call_${Date.now()}_${seq}` from a **module-level**
//! counter, so it is stateful and non-deterministic in JS. Rust takes the clock as
//! `now_ms` and the counter as `&mut i64`, which reproduces the source's
//! behaviour when the caller threads one counter through a request's items
//! (ADR-008 rule 5).
//!
//! # `_customToolNames`
//!
//! The source records freeform custom tools on the translated body as
//! `result._customToolNames`; `chatCore.js` lifts it into the stream state before
//! dispatch. Rust keeps that wire shape so the translator output stays
//! byte-compatible with the JS body, and the caller strips it.

use js_number_core::{js_json_stringify, js_string};
use schema_translator::blocks::{
    OPENAI_BLOCK_FUNCTION, OPENAI_BLOCK_IMAGE_URL, OPENAI_BLOCK_TEXT,
    RESPONSES_ITEM_ADDITIONAL_TOOLS, RESPONSES_ITEM_CUSTOM_TOOL_CALL,
    RESPONSES_ITEM_CUSTOM_TOOL_CALL_OUTPUT, RESPONSES_ITEM_FUNCTION_CALL,
    RESPONSES_ITEM_FUNCTION_CALL_OUTPUT, RESPONSES_ITEM_INPUT_IMAGE, RESPONSES_ITEM_INPUT_TEXT,
    RESPONSES_ITEM_MESSAGE, RESPONSES_ITEM_OUTPUT_TEXT, RESPONSES_ITEM_REASONING,
    RESPONSES_ITEM_SUMMARY_TEXT,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_DEVELOPER, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};
use utils_core::utf16;

/// `MAX_TOOL_NAME_LEN`.
pub const MAX_TOOL_NAME_LEN: usize = 128;
/// `MAX_RESPONSES_CALL_ID_LEN`.
pub const MAX_RESPONSES_CALL_ID_LEN: usize = 64;

/// `normalizeResponsesInput(input)` — `None` is the source's `null`.
pub fn normalize_responses_input(input: Option<&Value>) -> Option<Value> {
    match input {
        Some(Value::String(s)) => {
            let text = if js_trim(s).is_empty() {
                "..."
            } else {
                s.as_str()
            };
            Some(json!([{
                "type": RESPONSES_ITEM_MESSAGE,
                "role": ROLE_USER,
                "content": [{"type": RESPONSES_ITEM_INPUT_TEXT, "text": text}]
            }]))
        }
        Some(Value::Array(items)) if items.is_empty() => Some(json!([{
            "type": RESPONSES_ITEM_MESSAGE,
            "role": ROLE_USER,
            "content": [{"type": RESPONSES_ITEM_INPUT_TEXT, "text": "..."}]
        }])),
        Some(Value::Array(_)) => input.cloned(),
        _ => None,
    }
}

/// `clampResponsesCallId(id)`.
///
/// A missing or non-string id mints `call_${now_ms}_${seq}` with `seq`
/// pre-incremented; overlong ids are cut to 64 UTF-16 units (`substring`, so a
/// surrogate pair is never split by the count alone — [`utf16`] keeps the cut on
/// a char boundary).
pub fn clamp_responses_call_id(id: Option<&Value>, now_ms: i64, seq: &mut i64) -> String {
    let Some(Value::String(s)) = id.filter(|v| v.as_str().is_some_and(|s| !s.is_empty())) else {
        *seq += 1;
        return format!("call_{now_ms}_{seq}");
    };
    if utf16::len(s) > MAX_RESPONSES_CALL_ID_LEN {
        let end = utf16::unit_to_byte(s, MAX_RESPONSES_CALL_ID_LEN);
        return s[..end].to_string();
    }
    s.clone()
}

/// `coerceResponsesArguments(value)` — single-stringify, never double-encode.
pub fn coerce_responses_arguments(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) if s.is_empty() => "{}".to_string(),
        Some(Value::String(s)) => match serde_json::from_str::<Value>(s) {
            Ok(_) => s.clone(),
            Err(_) => "{}".to_string(),
        },
        Some(other) => js_json_stringify(other),
    }
}

/// `coerceResponsesOutput(value)` — `function_call_output.output` is always a string.
pub fn coerce_responses_output(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        None | Some(Value::Null) => String::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|c| match c.get("text") {
                // `c?.text ?? JSON.stringify(c)` — `??`, so `""` is kept.
                Some(text) => js_string(text),
                None => js_json_stringify(c),
            })
            .collect::<Vec<_>>()
            .join(""),
        Some(other) => js_json_stringify(other),
    }
}

/// `extractInstructionsText(content)`.
fn extract_instructions_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|c| {
                if let Some(text) = c.get("text").and_then(Value::as_str) {
                    text.to_string()
                } else if let Some(text) = c.get("content").and_then(Value::as_str) {
                    text.to_string()
                } else {
                    String::new()
                }
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `normalizeToolParameters(params)`.
fn normalize_tool_parameters(params: Option<&Value>) -> Value {
    let Some(params) = params.filter(|v| js_truthy(v)) else {
        return json!({"type": "object", "properties": {}});
    };
    // `params.type === "object" && !params.properties` — absent, null and any
    // other falsy value all mean "no properties declared".
    if params.get("type").and_then(Value::as_str) == Some("object")
        && !params.get("properties").is_some_and(js_truthy)
    {
        let mut out = params.as_object().cloned().unwrap_or_default();
        out.insert("properties".into(), json!({}));
        return Value::Object(out);
    }
    params.clone()
}

/// `buildReasoningInputItem(msg)` — `None` when the message carries nothing to
/// re-send.
fn build_reasoning_input_item(msg: &Map<String, Value>) -> Option<Value> {
    let encrypted = ["encrypted_content", "reasoning_encrypted_content"]
        .iter()
        .find_map(|key| {
            msg.get(*key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .or_else(|| {
            msg.get("reasoning")
                .and_then(|r| r.get("encrypted_content"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default();

    let summary_text = match msg.get("reasoning_content").and_then(Value::as_str) {
        Some(s) if !js_trim(s).is_empty() => s.to_string(),
        _ => match msg.get("reasoning").and_then(Value::as_str) {
            Some(s) if !js_trim(s).is_empty() => s.to_string(),
            _ => match msg.get("reasoning_details").and_then(Value::as_array) {
                Some(details) => details
                    .iter()
                    .map(|d| {
                        d.get("text")
                            .and_then(Value::as_str)
                            .or_else(|| d.get("content").and_then(Value::as_str))
                            .unwrap_or("")
                            .to_string()
                    })
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => String::new(),
            },
        },
    };

    if encrypted.is_empty() && summary_text.is_empty() {
        return None;
    }
    let mut item = Map::new();
    item.insert("type".into(), json!(RESPONSES_ITEM_REASONING));
    if !summary_text.is_empty() {
        item.insert(
            "summary".into(),
            json!([{"type": RESPONSES_ITEM_SUMMARY_TEXT, "text": summary_text}]),
        );
    }
    if !encrypted.is_empty() {
        item.insert("encrypted_content".into(), json!(encrypted));
    }
    Some(Value::Object(item))
}

/// `attachPendingReasoning(msg)` — moves the buffered reasoning onto `msg`.
fn attach_pending_reasoning(
    msg: &mut Map<String, Value>,
    reasoning: &mut String,
    encrypted: &mut String,
) {
    if !reasoning.is_empty() {
        msg.insert("reasoning_content".into(), json!(reasoning.as_str()));
    }
    if !encrypted.is_empty() {
        msg.insert("encrypted_content".into(), json!(encrypted.as_str()));
    }
    reasoning.clear();
    encrypted.clear();
}

/// `openaiResponsesToOpenAIRequest(model, body, stream, credentials)`.
///
/// `model`, `stream` and `credentials` are unused by the source.
pub fn openai_responses_to_openai_request(
    _model: &Value,
    body: &Value,
    _stream: Option<&Value>,
    _credentials: Option<&Value>,
) -> Value {
    if !body.get("input").is_some_and(js_truthy) {
        return body.clone();
    }
    let Some(body_obj) = body.as_object() else {
        return body.clone();
    };
    let mut result = body_obj.clone();
    result.insert("messages".into(), json!([]));

    let mut messages: Vec<Value> = Vec::new();
    if let Some(instructions) = body.get("instructions").filter(|v| js_truthy(v)) {
        messages.push(json!({"role": ROLE_SYSTEM, "content": instructions}));
    }

    let mut current_assistant: Option<Map<String, Value>> = None;
    let mut pending_reasoning = String::new();
    let mut pending_reasoning_encrypted = String::new();
    let mut additional_tools: Vec<Value> = Vec::new();
    let mut custom_tool_names: Vec<String> = Vec::new();

    let Some(input_items) = normalize_responses_input(body.get("input")) else {
        return body.clone();
    };
    let input_items = input_items.as_array().cloned().unwrap_or_default();

    for item in &input_items {
        let item_type = item
            .get("type")
            .filter(|v| js_truthy(v))
            .and_then(Value::as_str)
            .or_else(|| {
                item.get("role")
                    .filter(|v| js_truthy(v))
                    .map(|_| RESPONSES_ITEM_MESSAGE)
            });

        match item_type {
            Some(RESPONSES_ITEM_MESSAGE) => {
                if let Some(msg) = current_assistant.take() {
                    messages.push(Value::Object(msg));
                }
                let content = match item.get("content") {
                    Some(Value::Array(parts)) => Some(Value::Array(
                        parts
                            .iter()
                            .map(|c| match c.get("type").and_then(Value::as_str) {
                                Some(RESPONSES_ITEM_INPUT_TEXT)
                                | Some(RESPONSES_ITEM_OUTPUT_TEXT) => json!({
                                    "type": OPENAI_BLOCK_TEXT,
                                    "text": c.get("text").cloned().unwrap_or(Value::Null),
                                }),
                                Some(RESPONSES_ITEM_INPUT_IMAGE) => {
                                    let url = c
                                        .get("image_url")
                                        .filter(|v| js_truthy(v))
                                        .or_else(|| c.get("file_id").filter(|v| js_truthy(v)))
                                        .cloned()
                                        .unwrap_or_else(|| json!(""));
                                    json!({
                                        "type": OPENAI_BLOCK_IMAGE_URL,
                                        "image_url": {
                                            "url": url,
                                            "detail": c
                                                .get("detail")
                                                .filter(|v| js_truthy(v))
                                                .cloned()
                                                .unwrap_or_else(|| json!("auto")),
                                        },
                                    })
                                }
                                _ => c.clone(),
                            })
                            .collect(),
                    )),
                    Some(other) => Some(other.clone()),
                    None => None,
                };
                let mut msg = Map::new();
                if let Some(role) = item.get("role") {
                    msg.insert("role".into(), role.clone());
                }
                if let Some(content) = content {
                    msg.insert("content".into(), content);
                }
                if item.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT) {
                    attach_pending_reasoning(
                        &mut msg,
                        &mut pending_reasoning,
                        &mut pending_reasoning_encrypted,
                    );
                } else {
                    pending_reasoning.clear();
                    pending_reasoning_encrypted.clear();
                }
                messages.push(Value::Object(msg));
            }
            Some(RESPONSES_ITEM_FUNCTION_CALL) | Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL) => {
                let is_custom = item_type == Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL);
                if current_assistant.is_none() {
                    let mut msg = Map::new();
                    msg.insert("role".into(), json!(ROLE_ASSISTANT));
                    msg.insert("content".into(), Value::Null);
                    msg.insert("tool_calls".into(), json!([]));
                    attach_pending_reasoning(
                        &mut msg,
                        &mut pending_reasoning,
                        &mut pending_reasoning_encrypted,
                    );
                    current_assistant = Some(msg);
                }
                let Some(name) = item
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|n| !js_trim(n).is_empty())
                else {
                    continue;
                };
                if is_custom && !custom_tool_names.iter().any(|n| n == name) {
                    custom_tool_names.push(name.to_string());
                }
                let arguments = if is_custom {
                    let input = match item.get("input") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => js_json_stringify(other),
                        None => js_json_stringify(&json!("")),
                    };
                    js_json_stringify(&json!({"input": input}))
                } else {
                    match item.get("arguments") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) => js_json_stringify(other),
                        None => js_json_stringify(&json!({})),
                    }
                };
                let mut tool_call = Map::new();
                if let Some(id) = item.get("call_id") {
                    tool_call.insert("id".into(), id.clone());
                }
                tool_call.insert("type".into(), json!(OPENAI_BLOCK_FUNCTION));
                tool_call.insert(
                    "function".into(),
                    json!({"name": name, "arguments": arguments}),
                );
                if let Some(msg) = current_assistant.as_mut() {
                    if let Some(calls) = msg.get_mut("tool_calls").and_then(Value::as_array_mut) {
                        calls.push(Value::Object(tool_call));
                    }
                }
            }
            Some(RESPONSES_ITEM_FUNCTION_CALL_OUTPUT)
            | Some(RESPONSES_ITEM_CUSTOM_TOOL_CALL_OUTPUT) => {
                if let Some(msg) = current_assistant.take() {
                    messages.push(Value::Object(msg));
                }
                let mut tool_msg = Map::new();
                tool_msg.insert("role".into(), json!(ROLE_TOOL));
                if let Some(id) = item.get("call_id") {
                    tool_msg.insert("tool_call_id".into(), id.clone());
                }
                match item.get("output") {
                    Some(Value::String(s)) => {
                        tool_msg.insert("content".into(), json!(s));
                    }
                    Some(other) => {
                        tool_msg.insert("content".into(), json!(js_json_stringify(other)));
                    }
                    None => {}
                }
                messages.push(Value::Object(tool_msg));
            }
            Some(RESPONSES_ITEM_ADDITIONAL_TOOLS) => {
                if let Some(tools) = item.get("tools").and_then(Value::as_array) {
                    additional_tools.extend(tools.iter().cloned());
                }
            }
            Some(RESPONSES_ITEM_REASONING) => {
                let text = extract_reasoning_item_text(item);
                if !text.is_empty() {
                    pending_reasoning = if pending_reasoning.is_empty() {
                        text
                    } else {
                        format!("{pending_reasoning}\n{text}")
                    };
                }
                if let Some(encrypted) = item
                    .get("encrypted_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    pending_reasoning_encrypted = encrypted.to_string();
                }
            }
            _ => {}
        }
    }

    if let Some(msg) = current_assistant.take() {
        messages.push(Value::Object(msg));
    }
    result.insert("messages".into(), Value::Array(messages));

    // Tools: hosted Responses tools carry no name and cannot be declared as
    // functions, so they are dropped; custom tools become one raw `input` string.
    let mut response_tools: Vec<Value> = body
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    response_tools.extend(additional_tools);
    if !response_tools.is_empty() {
        let mut converted: Vec<Value> = Vec::new();
        for tool in response_tools {
            if tool.get("function").is_some_and(js_truthy) {
                converted.push(tool);
                continue;
            }
            let Some(name) = tool
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !js_trim(n).is_empty())
            else {
                continue;
            };
            if tool.get("type").and_then(Value::as_str) == Some("custom") {
                if !custom_tool_names.iter().any(|n| n == name) {
                    custom_tool_names.push(name.to_string());
                }
                let format_hint = [
                    tool.get("format").and_then(|f| f.get("syntax")),
                    tool.get("format").and_then(|f| f.get("definition")),
                ]
                .into_iter()
                .flatten()
                .filter(|v| js_truthy(v))
                .map(js_string)
                .collect::<Vec<_>>()
                .join("\n");
                let description = [description_text(tool.get("description")), format_hint]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                converted.push(json!({
                    "type": OPENAI_BLOCK_FUNCTION,
                    "function": {
                        "name": name,
                        "description": description,
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "input": {
                                    "type": "string",
                                    "description": "Raw freeform input for this custom tool",
                                },
                            },
                            "required": ["input"],
                            "additionalProperties": false,
                        },
                    },
                }));
                continue;
            }
            let mut function = Map::new();
            function.insert("name".into(), json!(name));
            function.insert(
                "description".into(),
                json!(description_text(tool.get("description"))),
            );
            function.insert(
                "parameters".into(),
                normalize_tool_parameters(tool.get("parameters")),
            );
            // `strict: tool.strict` — an absent key stringifies away in JS, so
            // it stays absent here.
            if let Some(strict) = tool.get("strict") {
                function.insert("strict".into(), strict.clone());
            }
            converted.push(json!({"type": OPENAI_BLOCK_FUNCTION, "function": function}));
        }
        result.insert("tools".into(), Value::Array(converted));
    }
    if !custom_tool_names.is_empty() {
        result.insert("_customToolNames".into(), json!(custom_tool_names));
    }

    // `max_output_tokens` → `max_tokens`, never leaking the Responses name upstream.
    if let Some(max_output) = result.get("max_output_tokens").cloned() {
        if !result.contains_key("max_tokens") {
            result.insert("max_tokens".into(), max_output);
        }
        result.shift_remove("max_output_tokens");
    }

    for key in [
        "input",
        "instructions",
        "include",
        "prompt_cache_key",
        "store",
        "client_metadata",
    ] {
        result.shift_remove(key);
    }
    if let Some(effort) = result
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
    {
        result.insert("reasoning_effort".into(), json!(effort));
    }
    result.shift_remove("reasoning");

    Value::Object(result)
}

/// The reasoning item's own text: `summary[].text` first, then `content[].text`.
fn extract_reasoning_item_text(item: &Value) -> String {
    for key in ["summary", "content"] {
        if let Some(parts) = item.get(key).and_then(Value::as_array) {
            let text = parts
                .iter()
                .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

/// `String(tool.description || "")` — a falsy description is the empty string.
fn description_text(value: Option<&Value>) -> String {
    match value.filter(|v| js_truthy(v)) {
        Some(v) => js_string(v),
        None => String::new(),
    }
}

/// `openaiToOpenAIResponsesRequest(model, body, stream, credentials)`.
///
/// The source pins `stream: true` regardless of the requested value; `stream` and
/// `credentials` are accepted for signature parity.
pub fn openai_to_openai_responses_request(
    model: &Value,
    body: &Value,
    _stream: bool,
    now_ms: i64,
) -> Value {
    // A body already in Responses shape (e.g. Cursor CLI on /chat/completions).
    if body.get("input").is_some_and(js_truthy) {
        let mut out = body.as_object().cloned().unwrap_or_default();
        out.insert("model".into(), model.clone());
        out.insert("stream".into(), json!(true));
        if !out.contains_key("max_output_tokens") {
            if let Some(v) = out.get("max_completion_tokens").cloned() {
                out.insert("max_output_tokens".into(), v);
            } else if let Some(v) = out.get("max_tokens").cloned() {
                out.insert("max_output_tokens".into(), v);
            }
        }
        out.shift_remove("max_tokens");
        out.shift_remove("max_completion_tokens");
        return Value::Object(out);
    }

    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    // Inserted before `stream`/`store` so the key order is the source's.
    let mut input: Vec<Value> = Vec::new();
    result.insert("input".into(), Value::Array(Vec::new()));
    result.insert("stream".into(), json!(true));
    result.insert("store".into(), json!(false));

    let mut has_system_message = false;
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    // One counter for the whole turn, as the source's module-level sequence is.
    let mut seq = 0i64;

    for msg in &messages {
        let role = msg.get("role").and_then(Value::as_str);
        if role == Some(ROLE_SYSTEM) || role == Some(ROLE_DEVELOPER) {
            if !has_system_message {
                result.insert(
                    "instructions".into(),
                    json!(extract_instructions_text(msg.get("content"))),
                );
                has_system_message = true;
            }
            continue;
        }

        if role == Some(ROLE_USER) || role == Some(ROLE_ASSISTANT) {
            // store=false continuity: re-emit the reasoning item the client kept.
            if role == Some(ROLE_ASSISTANT) {
                if let Some(obj) = msg.as_object() {
                    if let Some(item) = build_reasoning_input_item(obj) {
                        input.push(item);
                    }
                }
            }

            let content_type = if role == Some(ROLE_USER) {
                RESPONSES_ITEM_INPUT_TEXT
            } else {
                RESPONSES_ITEM_OUTPUT_TEXT
            };
            let content: Vec<Value> = match msg.get("content") {
                Some(Value::String(s)) => {
                    vec![json!({"type": content_type, "text": s})]
                }
                Some(Value::Array(parts)) => parts
                    .iter()
                    .map(|c| match c.get("type").and_then(Value::as_str) {
                        Some(OPENAI_BLOCK_TEXT) => json!({
                            "type": content_type,
                            "text": c.get("text").cloned().unwrap_or(Value::Null),
                        }),
                        Some(OPENAI_BLOCK_IMAGE_URL) => {
                            let url = match c.get("image_url") {
                                Some(Value::String(s)) => json!(s),
                                other => other
                                    .and_then(|v| v.get("url"))
                                    .cloned()
                                    .unwrap_or(Value::Null),
                            };
                            let detail = c
                                .get("image_url")
                                .and_then(|v| v.get("detail"))
                                .filter(|v| js_truthy(v))
                                .cloned()
                                .unwrap_or_else(|| json!("auto"));
                            json!({
                                "type": RESPONSES_ITEM_INPUT_IMAGE,
                                "image_url": url,
                                "detail": detail,
                            })
                        }
                        Some(RESPONSES_ITEM_INPUT_IMAGE) => c.clone(),
                        _ => {
                            // Unknown block types (tool_use, thinking, …) become text.
                            let text = c
                                .get("text")
                                .filter(|v| js_truthy(v))
                                .or_else(|| c.get("content").filter(|v| js_truthy(v)))
                                .cloned();
                            let text = match text {
                                Some(Value::String(s)) => s,
                                Some(other) => js_json_stringify(&other),
                                None => js_json_stringify(c),
                            };
                            json!({"type": content_type, "text": text})
                        }
                    })
                    .collect(),
                _ => Vec::new(),
            };

            // An assistant message with only tool_calls has `content: null`; the
            // call items are pushed separately below.
            if !content.is_empty() {
                input.push(json!({
                    "type": RESPONSES_ITEM_MESSAGE,
                    "role": role.unwrap_or(ROLE_USER),
                    "content": content,
                }));
            }
        }

        if role == Some(ROLE_ASSISTANT) {
            if let Some(tool_calls) = msg.get("tool_calls").and_then(Value::as_array) {
                for tc in tool_calls {
                    let name = tc
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .map(js_trim)
                        .unwrap_or("");
                    if name.is_empty() {
                        continue;
                    }
                    let cut = utf16::unit_to_byte(name, MAX_TOOL_NAME_LEN);
                    input.push(json!({
                        "type": RESPONSES_ITEM_FUNCTION_CALL,
                        "call_id": clamp_responses_call_id(tc.get("id"), now_ms, &mut seq),
                        "name": &name[..cut],
                        "arguments": coerce_responses_arguments(
                            tc.get("function").and_then(|f| f.get("arguments"))
                        ),
                    }));
                }
            }
        }

        if role == Some(ROLE_TOOL) {
            input.push(json!({
                "type": RESPONSES_ITEM_FUNCTION_CALL_OUTPUT,
                "call_id": clamp_responses_call_id(msg.get("tool_call_id"), now_ms, &mut seq),
                "output": coerce_responses_output(msg.get("content")),
            }));
        }
    }

    if !has_system_message {
        result.insert("instructions".into(), json!(""));
    }
    // The key was seeded before `stream`; `insert` on an existing key keeps its
    // position under `preserve_order`, so the wire order stays the source's.
    result.insert("input".into(), Value::Array(input));

    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        let mut converted: Vec<Value> = Vec::new();
        for tool in tools {
            if tool.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_FUNCTION) {
                let name = tool
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
                    .map(js_trim)
                    .unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let mut out = Map::new();
                out.insert("type".into(), json!(OPENAI_BLOCK_FUNCTION));
                out.insert("name".into(), json!(name));
                out.insert(
                    "description".into(),
                    json!(description_text(
                        tool.get("function").and_then(|f| f.get("description"))
                    )),
                );
                out.insert(
                    "parameters".into(),
                    normalize_tool_parameters(
                        tool.get("function").and_then(|f| f.get("parameters")),
                    ),
                );
                // `strict: tool.function.strict` — absent stays absent.
                if let Some(strict) = tool.get("function").and_then(|f| f.get("strict")) {
                    out.insert("strict".into(), strict.clone());
                }
                converted.push(Value::Object(out));
            } else {
                converted.push(tool.clone());
            }
        }
        result.insert("tools".into(), Value::Array(converted));
    }

    if let Some(temperature) = body.get("temperature") {
        result.insert("temperature".into(), temperature.clone());
    }
    if let Some(v) = body.get("max_output_tokens") {
        result.insert("max_output_tokens".into(), v.clone());
    } else if let Some(v) = body.get("max_completion_tokens") {
        result.insert("max_output_tokens".into(), v.clone());
    } else if let Some(v) = body.get("max_tokens") {
        result.insert("max_output_tokens".into(), v.clone());
    }
    if let Some(top_p) = body.get("top_p") {
        result.insert("top_p".into(), top_p.clone());
    }
    if let Some(reasoning) = body.get("reasoning") {
        result.insert("reasoning".into(), reasoning.clone());
    }
    if let Some(effort) = body.get("reasoning_effort") {
        result.insert(
            "reasoning".into(),
            json!({"effort": effort, "summary": "auto"}),
        );
    }
    if let Some(tier) = body.get("service_tier") {
        result.insert("service_tier".into(), tier.clone());
    }
    if let Some(key) = body.get("prompt_cache_key") {
        result.insert("prompt_cache_key".into(), key.clone());
    }

    Value::Object(result)
}

/// `String.prototype.trim()` with the JS whitespace set.
fn js_trim(s: &str) -> &str {
    utils_core::js_trim(s)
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
