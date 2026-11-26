//! Port of `open-sse/translator/request/openai-to-claude.js` (ADR-071).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToClaudeRequest(model, body, stream)` | [`openai_to_claude_request`] |
//! | `openaiToClaudeRequestForAntigravity(model, body, stream)` | [`openai_to_claude_request_for_antigravity`] |
//!
//! # What the source's `undefined` means here
//!
//! Several blocks are built with a value read straight off the input — `id`,
//! `tool_use_id`, `input`, `name`. When that key is **absent** the JavaScript
//! object holds `undefined`, and `JSON.stringify` then drops the key entirely;
//! an explicit `null` stays as `null`. The port keeps that distinction: a block
//! field is only inserted when the source key exists.
//!
//! # `_toolNameMap`
//!
//! A JS `Map` (insertion order). The Rust body carries it as
//! `_toolNameMap: [[prefixedName, originalName], …]`; a missing `originalName`
//! is `null`, which is what `JSON.stringify` shows for `undefined`. Callers
//! delete the key before the upstream request, exactly as in the source.
//!
//! # Aliasing
//!
//! `CLAUDE_OAUTH_TOOL_PREFIX` is `""`, so the name rewriting in
//! [`openai_to_claude_request_for_antigravity`] is a copy with identical
//! content. The source also mutates `body.tools[*]` when a built-in tool is
//! passed through (it gets `cache_control` on the same object); this port
//! clones, so `body` is left untouched. Documented in the ADR.

use config_core::capabilities::resolve_capabilities;
use config_core::defaults::DEFAULT_MAX_TOKENS;
use config_core::instructions::CLAUDE_SYSTEM_PROMPT;
use js_number_core::{js_json_stringify_indent, js_string};
use schema_translator::blocks::{
    CLAUDE_BLOCK_DOCUMENT, CLAUDE_BLOCK_IMAGE, CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_THINKING,
    CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE, OPENAI_BLOCK_FILE, OPENAI_BLOCK_FUNCTION,
    OPENAI_BLOCK_IMAGE, OPENAI_BLOCK_IMAGE_URL, OPENAI_BLOCK_TEXT,
};
use schema_translator::concerns::gemini_format::extract_text_content;
use schema_translator::concerns::image::parse_data_uri;
use schema_translator::concerns::json::safe_parse_json;
use schema_translator::concerns::max_tokens::adjust_max_tokens;
use schema_translator::concerns::message::strip_anthropic_billing_header_value;
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};

/// `CLAUDE_OAUTH_TOOL_PREFIX` — empty, matching real Claude Code (a prefix is a
/// detectable fingerprint difference).
pub const CLAUDE_OAUTH_TOOL_PREFIX: &str = "";

/// The block types that may carry `cache_control` on the last assistant turn.
const CACHE_CONTROL_BLOCK_TYPES: [&str; 4] = [
    CLAUDE_BLOCK_TEXT,
    CLAUDE_BLOCK_TOOL_USE,
    CLAUDE_BLOCK_TOOL_RESULT,
    CLAUDE_BLOCK_IMAGE,
];

/// The only `tool_choice.type` values Claude accepts.
const CLAUDE_TOOL_CHOICE_TYPES: [&str; 4] = ["auto", "any", "tool", "none"];

/// `openaiToClaudeRequest(model, body, stream)`.
///
/// `stream` is written unconditionally by the source; `None` is JS `undefined`
/// and the key is absent from the serialised body.
pub fn openai_to_claude_request(model: &Value, body: &Value, stream: Option<&Value>) -> Value {
    // Capitalized name → original name, insertion-ordered like the JS `Map`.
    let mut tool_name_map: Vec<(String, Value)> = Vec::new();

    // `getCapabilitiesForModel(null, model).maxOutput || undefined`
    let model_ceiling = capability_ceiling(model);

    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    result.insert("max_tokens".into(), adjust_max_tokens(body, model_ceiling));
    if let Some(stream) = stream {
        result.insert("stream".into(), stream.clone());
    }
    if let Some(temperature) = body.get("temperature") {
        result.insert("temperature".into(), temperature.clone());
    }

    let mut messages_out: Vec<Value> = Vec::new();
    let mut system_parts: Vec<Value> = Vec::new();

    if let Some(Value::Array(messages)) = body.get("messages") {
        // System turns are lifted out before the merge loop sees the rest.
        for msg in messages {
            if msg.get("role").and_then(Value::as_str) != Some(ROLE_SYSTEM) {
                continue;
            }
            let text_parts: Vec<Value> = match msg.get("content") {
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT))
                    .map(|p| p.get("text").cloned().unwrap_or(Value::Null))
                    .collect(),
                other => vec![other.cloned().unwrap_or(Value::Null)],
            };
            for part in text_parts {
                let stripped = strip_anthropic_billing_header_value(&part);
                if !stripped.is_empty() {
                    system_parts.push(Value::String(stripped));
                }
            }
        }

        let non_system: Vec<&Value> = messages
            .iter()
            .filter(|m| m.get("role").and_then(Value::as_str) != Some(ROLE_SYSTEM))
            .collect();

        // `tool_result` must sit in its own user message immediately after the
        // `tool_use` that produced it, so it is flushed out of the running turn.
        let mut current_role: Option<&'static str> = None;
        let mut current_parts: Vec<Value> = Vec::new();

        for msg in non_system {
            let new_role = match msg.get("role").and_then(Value::as_str) {
                Some(ROLE_USER) | Some(ROLE_TOOL) => ROLE_USER,
                _ => ROLE_ASSISTANT,
            };
            let blocks = get_content_blocks_from_message(msg);
            let has_tool_use = blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_USE));
            let has_tool_result = blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_RESULT));

            if has_tool_result {
                let tool_result_blocks: Vec<Value> = blocks
                    .iter()
                    .filter(|b| {
                        b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_RESULT)
                    })
                    .cloned()
                    .collect();
                let other_blocks: Vec<Value> = blocks
                    .iter()
                    .filter(|b| {
                        b.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_RESULT)
                    })
                    .cloned()
                    .collect();

                flush_message(&mut messages_out, &current_role, &mut current_parts);

                if !tool_result_blocks.is_empty() {
                    messages_out.push(json!({"role": ROLE_USER, "content": tool_result_blocks}));
                }
                if !other_blocks.is_empty() {
                    current_role = Some(new_role);
                    current_parts.extend(other_blocks);
                }
                continue;
            }

            if current_role != Some(new_role) {
                flush_message(&mut messages_out, &current_role, &mut current_parts);
                current_role = Some(new_role);
            }

            current_parts.extend(blocks);

            if has_tool_use {
                flush_message(&mut messages_out, &current_role, &mut current_parts);
            }
        }

        flush_message(&mut messages_out, &current_role, &mut current_parts);

        // Cache the last assistant turn: mark its last cacheable block.
        for message in messages_out.iter_mut().rev() {
            let is_assistant = message.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT);
            let block_count = message
                .get("content")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            if !is_assistant || block_count == 0 {
                continue;
            }
            let Some(Value::Array(blocks)) = message.get_mut("content") else {
                continue;
            };
            for block in blocks.iter_mut().rev() {
                let kind = block.get("type").and_then(Value::as_str);
                if kind.is_none_or(|k| !CACHE_CONTROL_BLOCK_TYPES.contains(&k)) {
                    continue;
                }
                if let Some(obj) = block.as_object_mut() {
                    obj.insert("cache_control".into(), json!({"type": "ephemeral"}));
                }
                break;
            }
            break;
        }
    }

    result.insert("messages".into(), Value::Array(messages_out));

    // `response_format` becomes extra system instructions, never a body field
    // Claude accepts.
    if let Some(response_format) = body.get("response_format").filter(|v| js_truthy(v)) {
        let format_type = response_format.get("type").and_then(Value::as_str);
        if format_type == Some("json_schema") {
            if let Some(schema) = response_format
                .get("json_schema")
                .and_then(|s| s.get("schema"))
                .filter(|v| js_truthy(v))
            {
                let schema_json = js_json_stringify_indent(schema, 2);
                system_parts.push(Value::String(format!(
                    "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{schema_json}\n```\nRespond ONLY with the JSON object, no other text."
                )));
            }
        } else if format_type == Some("json_object") {
            system_parts.push(Value::String(
                "You must respond with valid JSON. Respond ONLY with a JSON object, no other text."
                    .to_string(),
            ));
        }
    }

    let claude_code_prompt = json!({"type": CLAUDE_BLOCK_TEXT, "text": CLAUDE_SYSTEM_PROMPT});
    result.insert(
        "system".into(),
        if system_parts.is_empty() {
            Value::Array(vec![claude_code_prompt])
        } else {
            let joined = system_parts
                .iter()
                .map(js_string)
                .collect::<Vec<_>>()
                .join("\n");
            Value::Array(vec![
                claude_code_prompt,
                json!({
                    "type": CLAUDE_BLOCK_TEXT,
                    "text": joined,
                    "cache_control": {"type": "ephemeral", "ttl": "1h"},
                }),
            ])
        },
    );

    if let Some(Value::Array(tools)) = body.get("tools").filter(|v| js_truthy(v)) {
        let mut converted: Vec<Value> = Vec::new();
        for tool in tools {
            // Built-in tools (web_search_20250305 and friends) pass through.
            let tool_type = tool.get("type");
            if let Some(kind) = tool_type.filter(|v| js_truthy(v)) {
                if kind.as_str() != Some(OPENAI_BLOCK_FUNCTION) {
                    converted.push(tool.clone());
                    continue;
                }
            }

            // `tool.function ?? tool` — nullish, so an explicit `null` falls
            // through to the bare-function (legacy) shape.
            let tool_data = match tool.get("function") {
                Some(Value::Null) | None => tool,
                Some(function) => function,
            };
            let original_name = tool_data
                .get("name")
                .cloned()
                .unwrap_or_else(|| Value::String("undefined".into()));
            let tool_name = format!("{CLAUDE_OAUTH_TOOL_PREFIX}{}", js_string(&original_name));
            // `Map.set` on a repeated prefixed name overwrites in place, so the
            // entry appears once and keeps its first position.
            match tool_name_map.iter_mut().find(|(k, _)| k == &tool_name) {
                Some(slot) => slot.1 = original_name,
                None => tool_name_map.push((tool_name.clone(), original_name)),
            }

            let description = tool_data
                .get("description")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| Value::String(String::new()));
            let input_schema = tool_data
                .get("parameters")
                .filter(|v| js_truthy(v))
                .or_else(|| tool_data.get("input_schema").filter(|v| js_truthy(v)))
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}, "required": []}));

            let mut decl = Map::new();
            decl.insert("name".into(), Value::String(tool_name));
            decl.insert("description".into(), description);
            decl.insert("input_schema".into(), input_schema);
            converted.push(Value::Object(decl));
        }

        if let Some(last) = converted.last_mut().and_then(Value::as_object_mut) {
            last.insert(
                "cache_control".into(),
                json!({"type": "ephemeral", "ttl": "1h"}),
            );
        }
        result.insert("tools".into(), Value::Array(converted));
    }

    if let Some(choice) = body.get("tool_choice").filter(|v| js_truthy(v)) {
        result.insert("tool_choice".into(), convert_openai_tool_choice(choice));
    }

    if !tool_name_map.is_empty() {
        result.insert(
            "_toolNameMap".into(),
            Value::Array(
                tool_name_map
                    .into_iter()
                    .map(|(k, v)| json!([k, v]))
                    .collect(),
            ),
        );
    }

    Value::Object(result)
}

/// `flushCurrentMessage()` — the running turn, only when it has both a role and
/// at least one block.
fn flush_message(messages: &mut Vec<Value>, role: &Option<&'static str>, parts: &mut Vec<Value>) {
    if role.is_some() && !parts.is_empty() {
        messages.push(json!({"role": role.unwrap(), "content": std::mem::take(parts)}));
    }
}

/// `getCapabilitiesForModel(null, model).maxOutput || undefined`.
///
/// A non-string model is a `TypeError` in the source (`model.includes`); every
/// caller passes a string, so a non-string here falls back to the default
/// ceiling instead of panicking.
fn capability_ceiling(model: &Value) -> i64 {
    let Some(model) = model.as_str() else {
        return DEFAULT_MAX_TOKENS;
    };
    let caps = resolve_capabilities(None, Some(model), None);
    if caps.max_output != 0 {
        caps.max_output
    } else {
        DEFAULT_MAX_TOKENS
    }
}

/// `openaiToClaudeRequestForAntigravity(model, body, stream)` — the same request
/// without the Claude Code system prompt and with the (empty) tool prefix
/// stripped.
pub fn openai_to_claude_request_for_antigravity(
    model: &Value,
    body: &Value,
    stream: Option<&Value>,
) -> Value {
    let mut result = openai_to_claude_request(model, body, stream);

    let Some(obj) = result.as_object_mut() else {
        return result;
    };

    if let Some(Value::Array(system)) = obj.get("system") {
        let kept: Vec<Value> = system
            .iter()
            .filter(|block| match block.get("text").and_then(Value::as_str) {
                Some(text) => !text.contains("You are Claude Code"),
                None => true,
            })
            .cloned()
            .collect();
        if kept.is_empty() {
            // `delete result.system` keeps every other key in place; `Map::remove`
            // is `swap_remove` and would pull the last key into this slot.
            obj.shift_remove("system");
        } else {
            obj.insert("system".into(), Value::Array(kept));
        }
    }

    if let Some(Value::Array(tools)) = obj.get("tools") {
        let mapped: Vec<Value> = tools
            .iter()
            .map(|tool| {
                let name = tool.get("name").and_then(Value::as_str).unwrap_or_default();
                if !name.is_empty() && name.starts_with(CLAUDE_OAUTH_TOOL_PREFIX) {
                    let mut copy = tool.clone();
                    if let Some(map) = copy.as_object_mut() {
                        map.insert(
                            "name".into(),
                            Value::String(name[CLAUDE_OAUTH_TOOL_PREFIX.len()..].to_string()),
                        );
                    }
                    copy
                } else {
                    tool.clone()
                }
            })
            .collect();
        obj.insert("tools".into(), Value::Array(mapped));
    }

    if let Some(Value::Array(messages)) = obj.get("messages") {
        let mapped: Vec<Value> = messages
            .iter()
            .map(|msg| {
                let Some(Value::Array(blocks)) = msg.get("content") else {
                    return msg.clone();
                };
                let updated: Vec<Value> = blocks
                    .iter()
                    .map(|block| {
                        let is_tool_use = block.get("type").and_then(Value::as_str)
                            == Some(CLAUDE_BLOCK_TOOL_USE);
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if is_tool_use
                            && !name.is_empty()
                            && name.starts_with(CLAUDE_OAUTH_TOOL_PREFIX)
                        {
                            let mut copy = block.clone();
                            if let Some(map) = copy.as_object_mut() {
                                map.insert(
                                    "name".into(),
                                    Value::String(
                                        name[CLAUDE_OAUTH_TOOL_PREFIX.len()..].to_string(),
                                    ),
                                );
                            }
                            copy
                        } else {
                            block.clone()
                        }
                    })
                    .collect();
                let mut copy = msg.clone();
                if let Some(map) = copy.as_object_mut() {
                    map.insert("content".into(), Value::Array(updated));
                }
                copy
            })
            .collect();
        obj.insert("messages".into(), Value::Array(mapped));
    }

    result
}

/// `convertOpenAIToolChoice(choice)`.
fn convert_openai_tool_choice(choice: &Value) -> Value {
    if !js_truthy(choice) {
        return json!({"type": "auto"});
    }
    if let Some(text) = choice.as_str() {
        return if text == "required" {
            json!({"type": "any"})
        } else {
            // `"auto"`, `"none"` and anything unexpected all become `auto`.
            json!({"type": "auto"})
        };
    }
    if let Value::Object(map) = choice {
        if let Some(name) = map
            .get("function")
            .and_then(|f| f.get("name"))
            .filter(|v| js_truthy(v))
        {
            return json!({"type": "tool", "name": name});
        }
        if let Some(kind) = map.get("type").and_then(Value::as_str) {
            if CLAUDE_TOOL_CHOICE_TYPES.contains(&kind) {
                return choice.clone();
            }
        }
    }
    json!({"type": "auto"})
}

/// `convertToolResultContent(content)`.
///
/// A tool message may carry OpenAI `text` + `image_url` parts; Claude's
/// `tool_result` content accepts image blocks but not `image_url`. Strings and
/// anything unconvertible pass through untouched.
fn convert_tool_result_content(content: Option<&Value>) -> Option<Value> {
    let content = content?;
    let Value::Array(parts) = content else {
        return Some(content.clone());
    };

    let mut out: Vec<Value> = Vec::new();
    for part in parts {
        let kind = part.get("type").and_then(Value::as_str);
        if kind == Some(OPENAI_BLOCK_TEXT) {
            if let Some(text) = part.get("text").filter(|v| js_truthy(v)) {
                out.push(json!({"type": CLAUDE_BLOCK_TEXT, "text": text}));
            }
        } else if kind == Some(OPENAI_BLOCK_IMAGE_URL) {
            if let Some(url) = part
                .get("image_url")
                .filter(|v| js_truthy(v))
                .and_then(|i| i.get("url"))
                .filter(|v| js_truthy(v))
            {
                if let Some(image) = image_block_from_url(url) {
                    out.push(image);
                }
            }
        } else if kind == Some(CLAUDE_BLOCK_IMAGE) {
            if let Some(source) = part.get("source").filter(|v| js_truthy(v)) {
                out.push(json!({"type": CLAUDE_BLOCK_IMAGE, "source": source}));
            }
        }
    }

    // Nothing convertible: keep the original payload rather than send an empty
    // result.
    Some(if out.is_empty() {
        content.clone()
    } else {
        Value::Array(out)
    })
}

/// `image_url.url` → a Claude image block, or `None` when unsupported.
fn image_block_from_url(url: &Value) -> Option<Value> {
    let url = url.as_str()?;
    if let Some((mime_type, base64)) = parse_data_uri(Some(url)) {
        return Some(json!({
            "type": CLAUDE_BLOCK_IMAGE,
            "source": {"type": "base64", "media_type": mime_type, "data": base64},
        }));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(json!({
            "type": CLAUDE_BLOCK_IMAGE,
            "source": {"type": "url", "url": url},
        }));
    }
    None
}

/// `buildToolResultBlock(toolUseId, content, source)`.
///
/// `is_error` is always emitted: Zed's Anthropic wire types require a
/// non-optional bool on every `tool_result`.
fn build_tool_result_block(
    tool_use_id: Option<&Value>,
    content: Option<Value>,
    source: &Value,
) -> Value {
    let mut block = Map::new();
    block.insert(
        "type".into(),
        Value::String(CLAUDE_BLOCK_TOOL_RESULT.into()),
    );
    if let Some(id) = tool_use_id {
        block.insert("tool_use_id".into(), id.clone());
    }
    // An absent `content` is JS `undefined` and drops out of the payload.
    if let Some(content) = content {
        block.insert("content".into(), content);
    }
    block.insert(
        "is_error".into(),
        Value::Bool(resolve_tool_result_is_error(source)),
    );
    Value::Object(block)
}

/// `resolveToolResultIsError(source)`.
fn resolve_tool_result_is_error(source: &Value) -> bool {
    if !source.is_object() {
        return false;
    }
    if source.get("is_error") == Some(&Value::Bool(true)) {
        return true;
    }
    source.get("status").and_then(Value::as_str) == Some("error")
}

/// `getContentBlocksFromMessage(msg, toolNameMap)`.
fn get_content_blocks_from_message(msg: &Value) -> Vec<Value> {
    let mut blocks: Vec<Value> = Vec::new();
    let role = msg.get("role").and_then(Value::as_str);

    if role == Some(ROLE_TOOL) {
        blocks.push(build_tool_result_block(
            msg.get("tool_call_id"),
            convert_tool_result_content(msg.get("content")),
            msg,
        ));
    } else if role == Some(ROLE_USER) {
        match msg.get("content") {
            Some(Value::String(text)) => {
                if !text.is_empty() {
                    blocks.push(json!({"type": CLAUDE_BLOCK_TEXT, "text": text}));
                }
            }
            Some(Value::Array(parts)) => {
                for part in parts {
                    let kind = part.get("type").and_then(Value::as_str);
                    if kind == Some(OPENAI_BLOCK_TEXT) {
                        if let Some(text) = part.get("text").filter(|v| js_truthy(v)) {
                            blocks.push(json!({"type": CLAUDE_BLOCK_TEXT, "text": text}));
                        }
                    } else if kind == Some(CLAUDE_BLOCK_TOOL_RESULT) {
                        blocks.push(build_tool_result_block(
                            part.get("tool_use_id"),
                            part.get("content").cloned(),
                            part,
                        ));
                    } else if kind == Some(OPENAI_BLOCK_IMAGE_URL) {
                        if let Some(url) = part
                            .get("image_url")
                            .filter(|v| js_truthy(v))
                            .and_then(|i| i.get("url"))
                        {
                            if let Some(image) = image_block_from_url(url) {
                                blocks.push(image);
                            }
                        }
                    } else if kind == Some(OPENAI_BLOCK_IMAGE) {
                        if let Some(source) = part.get("source").filter(|v| js_truthy(v)) {
                            blocks.push(json!({"type": CLAUDE_BLOCK_IMAGE, "source": source}));
                        }
                    } else if kind == Some(OPENAI_BLOCK_FILE) {
                        // OpenAI file block → Claude document, PDF only: Claude
                        // rejects every other mime here.
                        if let Some(file) = part.get("file").filter(|v| js_truthy(v)) {
                            let file_data = file.get("file_data").unwrap_or(&Value::Null);
                            if let Some((mime_type, base64)) = parse_data_uri(file_data.as_str()) {
                                if mime_type == "application/pdf" {
                                    blocks.push(json!({
                                        "type": CLAUDE_BLOCK_DOCUMENT,
                                        "source": {
                                            "type": "base64",
                                            "media_type": mime_type,
                                            "data": base64,
                                        },
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    } else if role == Some(ROLE_ASSISTANT) {
        match msg.get("content") {
            Some(Value::Array(parts)) => {
                for part in parts {
                    let kind = part.get("type").and_then(Value::as_str);
                    if kind == Some(OPENAI_BLOCK_TEXT) {
                        if let Some(text) = part.get("text").filter(|v| js_truthy(v)) {
                            blocks.push(json!({"type": CLAUDE_BLOCK_TEXT, "text": text}));
                        }
                    } else if kind == Some(CLAUDE_BLOCK_TOOL_USE) {
                        // Name already carries the prefix from the declarations.
                        let mut block = Map::new();
                        block.insert("type".into(), Value::String(CLAUDE_BLOCK_TOOL_USE.into()));
                        insert_if_present(&mut block, "id", part.get("id"));
                        insert_if_present(&mut block, "name", part.get("name"));
                        insert_if_present(&mut block, "input", part.get("input"));
                        blocks.push(Value::Object(block));
                    } else if kind == Some(CLAUDE_BLOCK_THINKING) {
                        // Thinking blocks may not carry `cache_control`: copy
                        // without it, keeping the remaining key order.
                        let mut copy = part.clone();
                        if let Some(map) = copy.as_object_mut() {
                            map.shift_remove("cache_control");
                        }
                        blocks.push(copy);
                    }
                }
            }
            Some(content) if js_truthy(content) => {
                let text = match content {
                    Value::String(s) => Some(s.clone()),
                    other => Some(extract_text_content(other, "\n")),
                };
                if let Some(text) = text.filter(|t| !t.is_empty()) {
                    blocks.push(json!({"type": CLAUDE_BLOCK_TEXT, "text": text}));
                }
            }
            _ => {}
        }

        if let Some(Value::Array(tool_calls)) = msg.get("tool_calls") {
            for call in tool_calls {
                if call.get("type").and_then(Value::as_str) != Some(OPENAI_BLOCK_FUNCTION) {
                    continue;
                }
                let function = call.get("function");
                let name = function
                    .and_then(|f| f.get("name"))
                    .cloned()
                    .unwrap_or_else(|| Value::String("undefined".into()));
                let arguments = function
                    .and_then(|f| f.get("arguments"))
                    .cloned()
                    .unwrap_or(Value::Null);

                let mut block = Map::new();
                block.insert("type".into(), Value::String(CLAUDE_BLOCK_TOOL_USE.into()));
                insert_if_present(&mut block, "id", call.get("id"));
                block.insert(
                    "name".into(),
                    Value::String(format!("{CLAUDE_OAUTH_TOOL_PREFIX}{}", js_string(&name))),
                );
                block.insert("input".into(), safe_parse_json(&arguments, &arguments));
                blocks.push(Value::Object(block));
            }
        }
    }

    blocks
}

/// Insert only when the source key exists — an absent key is JS `undefined`,
/// which `JSON.stringify` drops.
fn insert_if_present(map: &mut Map<String, Value>, key: &str, value: Option<&Value>) {
    if let Some(value) = value {
        map.insert(key.to_string(), value.clone());
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(body: Value) -> Value {
        openai_to_claude_request(&json!("claude-sonnet-4.5"), &body, Some(&json!(false)))
    }

    fn blocks_of(result: &Value, index: usize) -> &Vec<Value> {
        result["messages"][index]["content"]
            .as_array()
            .expect("content array")
    }

    #[test]
    fn system_is_the_claude_code_prompt_alone_when_nothing_else() {
        let out = convert(json!({"messages": [{"role": "user", "content": "hi"}]}));
        assert_eq!(
            out["system"],
            json!([{"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."}])
        );
    }

    #[test]
    fn billing_header_is_stripped_and_empty_blocks_dropped() {
        let header = "x-anthropic-billing-header: cc_version=2.1.322;";
        let out = convert(json!({
            "messages": [
                {"role": "system", "content": header},
                {"role": "system", "content": format!("{header}\nKeep it short.")},
                {"role": "user", "content": "hi"},
            ],
        }));
        assert_eq!(out["system"][1]["text"], json!("Keep it short."));
        assert_eq!(
            out["system"][1]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(out["system"].as_array().map(Vec::len), Some(2));

        // A billing-only system turn leaves the single-prompt shape.
        let only = convert(json!({
            "messages": [
                {"role": "system", "content": [{"type": "text", "text": header}]},
                {"role": "user", "content": "hi"},
            ],
        }));
        assert_eq!(
            only["system"],
            json!([{"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."}])
        );
    }

    #[test]
    fn tool_choice_never_leaks_an_invalid_type() {
        let body = |tc: Value| {
            json!({
                "messages": [{"role": "user", "content": "x"}],
                "tools": [{"type": "function", "function": {"name": "f"}}],
                "tool_choice": tc,
            })
        };
        assert_eq!(
            convert(body(json!({"type": "function", "function": {"name": "f"}})))["tool_choice"],
            json!({"type": "tool", "name": "f"})
        );
        assert_eq!(
            convert(body(json!("required")))["tool_choice"],
            json!({"type": "any"})
        );
        assert_eq!(
            convert(body(json!("none")))["tool_choice"],
            json!({"type": "auto"})
        );
        assert_eq!(
            convert(body(json!({"type": "tool", "name": "f"})))["tool_choice"],
            json!({"type": "tool", "name": "f"})
        );
        assert_eq!(
            convert(body(json!({"type": "function", "function": {}})))["tool_choice"],
            json!({"type": "auto"})
        );
        assert_eq!(
            convert(body(json!({"type": "bogus"})))["tool_choice"],
            json!({"type": "auto"})
        );
        assert!(convert(json!({"messages": []}))
            .get("tool_choice")
            .is_none());
    }

    #[test]
    fn bare_function_tool_keeps_its_name() {
        let out = convert(json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"function": {"name": "echo", "parameters": {"type": "object"}}}],
        }));
        assert_eq!(out["tools"][0]["name"], json!("echo"));
        assert_eq!(out["tools"][0]["input_schema"], json!({"type": "object"}));
        assert!(out["tools"][0].get("type").is_none());
        assert_eq!(
            out["tools"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );
        assert_eq!(out["_toolNameMap"], json!([["echo", "echo"]]));
    }

    #[test]
    fn built_in_tools_pass_through() {
        let out = convert(json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "web_search_20250305", "name": "web_search"}],
        }));
        assert_eq!(out["tools"][0]["type"], json!("web_search_20250305"));
        assert!(out["_toolNameMap"].is_null());
    }

    #[test]
    fn tool_message_images_become_claude_image_blocks() {
        let out = convert(json!({
            "messages": [
                {"role": "user", "content": "look"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "t1", "function": {"name": "v", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "t1", "content": [
                    {"type": "text", "text": "shot"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                    {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                ]},
            ],
        }));
        let tool_blocks = blocks_of(&out, 2);
        assert_eq!(tool_blocks[0]["type"], json!("tool_result"));
        assert_eq!(tool_blocks[0]["is_error"], json!(false));
        assert_eq!(
            tool_blocks[0]["content"],
            json!([
                {"type": "text", "text": "shot"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}},
                {"type": "image", "source": {"type": "url", "url": "https://x/y.png"}},
            ])
        );
        // The assistant turn flushed on its tool_use, so the tool result follows it.
        assert_eq!(out["messages"][1]["role"], json!("assistant"));
        assert_eq!(blocks_of(&out, 1)[0]["type"], json!("tool_use"));
        assert_eq!(blocks_of(&out, 1)[0]["input"], json!({}));
    }

    #[test]
    fn is_error_follows_the_source_object() {
        let build = |extra: Value| {
            let mut msg = json!({"role": "tool", "tool_call_id": "t1", "content": "boom"});
            msg.as_object_mut()
                .unwrap()
                .extend(extra.as_object().cloned().unwrap_or_default());
            let block = build_tool_result_block(msg.get("tool_call_id"), Some(json!("boom")), &msg);
            block["is_error"].clone()
        };
        assert_eq!(build(json!({})), json!(false));
        assert_eq!(build(json!({"is_error": true})), json!(true));
        assert_eq!(build(json!({"status": "error"})), json!(true));
        assert_eq!(
            build(json!({"is_error": false, "status": "error"})),
            json!(true)
        );
    }

    #[test]
    fn cache_control_lands_on_the_last_cacheable_block_of_the_last_assistant() {
        let out = convert(json!({
            "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "h", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "a"},
                ]},
                {"role": "user", "content": "again"},
            ],
        }));
        let blocks = blocks_of(&out, 1);
        assert_eq!(blocks[0]["type"], json!("thinking"));
        assert!(blocks[0].get("cache_control").is_none());
        assert_eq!(blocks[1]["cache_control"], json!({"type": "ephemeral"}));
    }

    #[test]
    fn pdf_file_becomes_a_document_and_other_mimes_are_dropped() {
        let pdf = convert(json!({
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "read"},
                {"type": "file", "file": {"filename": "d.pdf", "file_data": "data:application/pdf;base64,JVBERi0xLjE="}},
            ]}],
        }));
        let blocks = blocks_of(&pdf, 0);
        assert_eq!(blocks[1]["type"], json!("document"));
        assert_eq!(blocks[1]["source"]["media_type"], json!("application/pdf"));

        let png = convert(json!({
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "read"},
                {"type": "file", "file": {"file_data": "data:image/png;base64,QUJD"}},
            ]}],
        }));
        assert_eq!(blocks_of(&png, 0).len(), 1);
    }

    #[test]
    fn json_schema_response_format_becomes_pretty_printed_system_text() {
        let out = convert(json!({
            "messages": [{"role": "user", "content": "q"}],
            "response_format": {
                "type": "json_schema",
                "json_schema": {"schema": {"type": "object", "properties": {"a": {"type": "number"}}}},
            },
        }));
        let text = out["system"][1]["text"].as_str().expect("text");
        assert!(text.contains("```json\n{\n  \"type\": \"object\",\n  \"properties\": {\n    \"a\": {\n      \"type\": \"number\"\n    }\n  }\n}\n```"));
        assert!(text.ends_with("Respond ONLY with the JSON object, no other text."));
    }

    #[test]
    fn json_object_response_format_adds_the_short_instruction() {
        let out = convert(json!({
            "messages": [{"role": "user", "content": "q"}],
            "response_format": {"type": "json_object"},
        }));
        assert_eq!(
            out["system"][1]["text"],
            json!(
                "You must respond with valid JSON. Respond ONLY with a JSON object, no other text."
            )
        );
    }

    #[test]
    fn model_ceiling_caps_max_tokens() {
        // A model outside every table keeps the 64000 default ceiling.
        let out = convert(json!({"messages": [], "max_tokens": 999999}));
        assert_eq!(out["max_tokens"], json!(64000));
    }

    #[test]
    fn consecutive_same_role_turns_merge_and_tool_use_flushes() {
        let out = convert(json!({
            "messages": [
                {"role": "user", "content": "a"},
                {"role": "user", "content": "b"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "t1", "function": {"name": "f", "arguments": "{\"k\":1}"}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                    {"type": "text", "text": "and then"},
                ]},
            ],
        }));
        let roles: Vec<&str> = out["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        // user(a+b) | assistant(tool_use) | user(tool_result) | user("and then")
        assert_eq!(roles, ["user", "assistant", "user", "user"]);
        assert_eq!(blocks_of(&out, 0).len(), 2);
        assert_eq!(blocks_of(&out, 1)[0]["input"], json!({"k": 1}));
        assert_eq!(blocks_of(&out, 3)[0]["text"], json!("and then"));
    }

    #[test]
    fn antigravity_drops_the_claude_code_prompt() {
        let body = json!({
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "hi"},
            ],
        });
        let out =
            openai_to_claude_request_for_antigravity(&json!("claude-x"), &body, Some(&json!(true)));
        assert_eq!(
            out["system"],
            json!([{"type": "text", "text": "be brief", "cache_control": {"type": "ephemeral", "ttl": "1h"}}])
        );

        let bare = openai_to_claude_request_for_antigravity(
            &json!("claude-x"),
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            None,
        );
        assert!(bare.get("system").is_none());
    }
}
