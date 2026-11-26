//! Port of `open-sse/translator/request/openai-to-cursor.js` (ADR-073).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToCursorRequest(model, body, stream, credentials)` | [`openai_to_cursor_request`] |
//!
//! Cursor loops when tool outputs arrive as protobuf `tool_results` with a
//! partial schema, so every tool result is flattened into a `<tool_result>`
//! text block inside a user turn. The whole conversation therefore becomes
//! user/assistant text plus the assistant's own `tool_calls`.
//!
//! `model`, `stream` and `credentials` are accepted by the source and never
//! read.

use config_core::defaults::DEFAULT_MIN_TOKENS;
use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE, OPENAI_BLOCK_FUNCTION,
    OPENAI_BLOCK_TEXT,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};

/// `openaiToCursorRequest(model, body, stream, credentials)`.
pub fn openai_to_cursor_request(body: &Value) -> Value {
    // `body.messages || []` — a non-array `messages` iterates as characters in
    // JS, and no character has a `role`, so it contributes nothing.
    let messages = match body.get("messages") {
        Some(Value::Array(messages)) => convert_messages(messages),
        _ => Vec::new(),
    };

    // `const { user, metadata, tool_choice, stream_options, system, ...rest }`
    let mut out = match body {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    for key in [
        "user",
        "metadata",
        "tool_choice",
        "stream_options",
        "system",
    ] {
        // `delete` keeps the other keys in place; `Map::remove` would not.
        out.shift_remove(key);
    }
    out.insert("messages".into(), Value::Array(messages));
    out.insert("max_tokens".into(), json!(DEFAULT_MIN_TOKENS));
    Value::Object(out)
}

/// `extractContent(content)` — a string as-is, or the concatenated `text` of a
/// part array whose `text` is a string.
fn extract_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter(|part| {
                part.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT)
                    && part.get("text").is_some_and(Value::is_string)
            })
            .map(|part| match part.get("text") {
                Some(Value::String(text)) => text.clone(),
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// `sanitizeToolResultText(text)` — drops the control characters that make the
/// backend reject a request.
fn sanitize_tool_result_text(text: &str) -> String {
    text.chars()
        .filter(|c| {
            let code = *c as u32;
            !(code <= 0x08
                || code == 0x0B
                || code == 0x0C
                || (0x0E..=0x1F).contains(&code)
                || code == 0x7F)
        })
        .collect()
}

/// `escapeXml(text)` — `&`, `<` and `>` in the source's replacement order.
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `buildToolResultBlock(toolName, toolCallId, resultText)`.
fn build_tool_result_block(tool_name: &Value, tool_call_id: &str, result_text: &str) -> String {
    let name = if js_truthy(tool_name) {
        js_number_core::js_string(tool_name)
    } else {
        "tool".to_string()
    };
    let clean = sanitize_tool_result_text(result_text);
    [
        "<tool_result>".to_string(),
        format!("<tool_name>{}</tool_name>", escape_xml(&name)),
        format!("<tool_call_id>{}</tool_call_id>", escape_xml(tool_call_id)),
        format!("<result>{}</result>", escape_xml(&clean)),
        "</tool_result>".to_string(),
    ]
    .join("\n")
}

/// `normalizeToolCallId(id)` — the first line of a string id, else `""`.
fn normalize_tool_call_id(id: &str) -> String {
    id.split('\n').next().unwrap_or("").to_string()
}

/// `convertMessages(messages)`.
fn convert_messages(messages: &[Value]) -> Vec<Value> {
    let mut result: Vec<Value> = Vec::new();

    // `toolCallMetaMap` — id → tool name, a `Map` so a repeat overwrites in place.
    let mut tool_call_meta: Vec<(String, String)> = Vec::new();
    let remember = |id: &str, name: &str, map: &mut Vec<(String, String)>| {
        if id.is_empty() {
            return;
        }
        let name = if name.is_empty() { "tool" } else { name };
        for key in [id.to_string(), normalize_tool_call_id(id)] {
            if key.is_empty() {
                continue;
            }
            match map.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = name.to_string(),
                None => map.push((key, name.to_string())),
            }
        }
    };

    for msg in messages {
        if msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT) {
            if let Some(Value::Array(calls)) = msg.get("tool_calls") {
                for call in calls {
                    // `tc.id || ""` and `tc.function?.name || "tool"` — the
                    // fallback is applied inside `rememberToolMeta`.
                    remember(
                        str_or_empty(call.get("id")),
                        call.get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        &mut tool_call_meta,
                    );
                }
            }
            if let Some(Value::Array(parts)) = msg.get("content") {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_USE) {
                        continue;
                    }
                    remember(
                        str_or_empty(part.get("id")),
                        part.get("name").and_then(Value::as_str).unwrap_or_default(),
                        &mut tool_call_meta,
                    );
                }
            }
        }
    }

    let lookup = |map: &Vec<(String, String)>, key: &str| -> Option<String> {
        map.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    };

    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str);

        if role == Some(ROLE_SYSTEM) {
            result.push(json!({
                "role": ROLE_USER,
                "content": format!("[System Instructions]\n{}", extract_content(msg.get("content"))),
            }));
            continue;
        }

        if role == Some(ROLE_TOOL) {
            let tool_content = extract_content(msg.get("content"));
            let tool_call_id = str_or_empty(msg.get("tool_call_id")).to_string();
            let meta_name = lookup(&tool_call_meta, &tool_call_id);
            let tool_name = match msg.get("name").filter(|v| js_truthy(v)) {
                Some(name) => name.clone(),
                None => Value::String(meta_name.unwrap_or_else(|| "tool".into())),
            };
            result.push(json!({
                "role": ROLE_USER,
                "content": build_tool_result_block(&tool_name, &tool_call_id, &tool_content),
            }));
            continue;
        }

        if role != Some(ROLE_USER) && role != Some(ROLE_ASSISTANT) {
            continue;
        }

        if role == Some(ROLE_USER) {
            if let Some(Value::Array(blocks)) = msg.get("content") {
                let mut parts: Vec<String> = Vec::new();
                for block in blocks {
                    if !block.is_object() {
                        continue;
                    }
                    match block.get("type").and_then(Value::as_str) {
                        Some(CLAUDE_BLOCK_TEXT) => {
                            if let Some(text) = block.get("text").and_then(Value::as_str) {
                                parts.push(text.to_string());
                            }
                        }
                        Some(CLAUDE_BLOCK_TOOL_RESULT) => {
                            let tool_call_id = str_or_empty(block.get("tool_use_id")).to_string();
                            let tool_name = lookup(&tool_call_meta, &tool_call_id)
                                .or_else(|| {
                                    lookup(&tool_call_meta, &normalize_tool_call_id(&tool_call_id))
                                })
                                .unwrap_or_else(|| "tool".into());
                            let tool_content = extract_content(block.get("content"));
                            parts.push(build_tool_result_block(
                                &Value::String(tool_name),
                                &tool_call_id,
                                &tool_content,
                            ));
                        }
                        _ => {}
                    }
                }
                // `parts.filter(Boolean).join("\n")` — an empty part is dropped.
                let joined = parts
                    .iter()
                    .filter(|p| !p.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                if !joined.is_empty() {
                    result.push(json!({"role": ROLE_USER, "content": joined}));
                }
                continue;
            }
        }

        let content = extract_content(msg.get("content"));

        if role == Some(ROLE_ASSISTANT) {
            let calls = msg.get("tool_calls").and_then(Value::as_array);
            if calls.is_some_and(|c| !c.is_empty()) {
                let mapped: Vec<Value> = calls
                    .expect("checked above")
                    .iter()
                    .map(|call| {
                        // `const { index, ...rest } = tc || {}` — only `index`
                        // is dropped, and a non-object falls back to `{}`.
                        let mut rest = match call {
                            Value::Object(map) => map.clone(),
                            _ => Map::new(),
                        };
                        rest.shift_remove("index");
                        Value::Object(rest)
                    })
                    .collect();
                let mut assistant = Map::new();
                assistant.insert("role".into(), json!(ROLE_ASSISTANT));
                assistant.insert("content".into(), json!(content));
                assistant.insert("tool_calls".into(), Value::Array(mapped));
                result.push(Value::Object(assistant));
                continue;
            }

            if let Some(Value::Array(blocks)) = msg.get("content") {
                let extracted: Vec<Value> = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_USE))
                    .map(|b| {
                        json!({
                            "id": str_or_empty(b.get("id")),
                            "type": OPENAI_BLOCK_FUNCTION,
                            "function": {
                                "name": match b.get("name") {
                                    Some(Value::String(name)) if !name.is_empty() => name.clone(),
                                    _ => "tool".to_string(),
                                },
                                "arguments": js_number_core::js_json_stringify(
                                    &b.get("input").filter(|v| js_truthy(v)).cloned().unwrap_or_else(|| json!({})),
                                ),
                            },
                        })
                    })
                    .filter(|call| js_truthy(call.get("id").unwrap_or(&Value::Null)))
                    .collect();

                if !extracted.is_empty() {
                    result.push(json!({
                        "role": ROLE_ASSISTANT,
                        "content": content,
                        "tool_calls": extracted,
                    }));
                } else if !content.is_empty() {
                    result.push(json!({"role": ROLE_ASSISTANT, "content": content}));
                }
                continue;
            }
        }

        if !content.is_empty() {
            result.push(json!({
                "role": Value::String(role.unwrap_or_default().to_string()),
                "content": content,
            }));
        }
    }

    result
}

/// `typeof v === "string" ? v : ""`.
fn str_or_empty(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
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

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(body: Value) -> Value {
        openai_to_cursor_request(&body)
    }

    #[test]
    fn removed_fields_keep_the_other_keys_in_place() {
        let out = convert(json!({
            "model": "m",
            "user": "u",
            "metadata": {"a": 1},
            "tool_choice": "auto",
            "stream_options": {"include_usage": true},
            "system": "s",
            "temperature": 0.2,
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 5,
        }));
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["model", "temperature", "messages", "max_tokens"]);
        assert_eq!(out["max_tokens"], json!(DEFAULT_MIN_TOKENS));
    }

    #[test]
    fn every_role_becomes_user_or_assistant_text() {
        let out = convert(json!({
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "image_url", "image_url": {"url": "x"}}]},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"index": 0, "id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
            ],
        }));
        let messages = out["messages"].as_array().unwrap();
        assert_eq!(
            messages[0]["content"],
            json!("[System Instructions]\nbe brief")
        );
        assert_eq!(messages[1]["content"], json!("a"));
        assert_eq!(messages[2]["content"], json!(""));
        // Only `index` is stripped from the call itself.
        assert_eq!(messages[2]["tool_calls"][0]["id"], json!("c1"));
        assert!(messages[2]["tool_calls"][0].get("index").is_none());
        assert_eq!(
            messages[3]["content"],
            json!("<tool_result>\n<tool_name>f</tool_name>\n<tool_call_id>c1</tool_call_id>\n<result>ok</result>\n</tool_result>")
        );
    }

    #[test]
    fn tool_result_blocks_in_a_user_turn_use_the_recorded_name() {
        let out = convert(json!({
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1\nsecond line", "name": "read_file", "input": {"p": "a<b"}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1\nsecond line", "content": "x&y"},
                ]},
            ],
        }));
        let messages = out["messages"].as_array().unwrap();
        // The assistant turn carries the extracted tool call, arguments stringified.
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["arguments"],
            json!("{\"p\":\"a<b\"}")
        );
        // The result block is looked up by the normalized (first-line) id.
        assert_eq!(
            messages[1]["content"],
            json!("<tool_result>\n<tool_name>read_file</tool_name>\n<tool_call_id>t1\nsecond line</tool_call_id>\n<result>x&amp;y</result>\n</tool_result>")
        );
    }

    #[test]
    fn control_characters_are_stripped_and_xml_escaped_in_order() {
        assert_eq!(sanitize_tool_result_text("a\u{0}b\u{1f}c\u{7f}d"), "abcd");
        assert_eq!(
            sanitize_tool_result_text("keep\tnewline\n"),
            "keep\tnewline\n"
        );
        // `&` first, so a literal "&lt;" in the input survives as "&amp;lt;".
        assert_eq!(escape_xml("a & b < c > d"), "a &amp; b &lt; c &gt; d");
        assert_eq!(escape_xml("&lt;"), "&amp;lt;");
    }

    #[test]
    fn a_tool_message_without_a_name_falls_back_to_the_map_then_to_tool() {
        let out = convert(json!({
            "messages": [
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "f"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "name": "explicit<name>", "content": "x"},
                {"role": "tool", "tool_call_id": "unknown", "content": "y"},
            ],
        }));
        let messages = out["messages"].as_array().unwrap();
        assert!(messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("<tool_name>explicit&lt;name&gt;</tool_name>"));
        assert!(messages[2]["content"]
            .as_str()
            .unwrap()
            .contains("<tool_name>tool</tool_name>"));
    }

    #[test]
    fn an_empty_user_turn_is_dropped_and_a_non_array_messages_is_empty() {
        let out = convert(json!({
            "messages": [
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "x"}}]},
                {"role": "user", "content": ""},
            ],
        }));
        assert_eq!(out["messages"], json!([]));

        let string_messages = convert(json!({"messages": "abc"}));
        assert_eq!(string_messages["messages"], json!([]));
    }
}
