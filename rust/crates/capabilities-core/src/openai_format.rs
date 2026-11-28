use serde_json::{json, Map, Value};

use schema_translator::blocks::{
    CLAUDE_BLOCK_REDACTED_THINKING, CLAUDE_BLOCK_THINKING, CLAUDE_BLOCK_TOOL_RESULT,
    CLAUDE_BLOCK_TOOL_USE, OPENAI_BLOCK_FUNCTION, OPENAI_BLOCK_TEXT, VALID_OPENAI_CONTENT_TYPES,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_DEVELOPER, ROLE_SYSTEM, ROLE_TOOL};

#[derive(Debug, Default, Clone, Copy)]
pub struct FilterOptions {
    pub preserve_cache_control: bool,
}

fn strip_block(block: &Value, keep_cache: bool) -> Value {
    let Some(map) = block.as_object() else {
        return block.clone();
    };
    let mut out = Map::new();
    for (k, v) in map {
        if k == "signature" {
            continue;
        }
        if k == "cache_control" && !keep_cache {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

fn is_valid_content_block(block: &Value) -> bool {
    let Some(t) = block.get("type").and_then(Value::as_str) else {
        return false;
    };
    VALID_OPENAI_CONTENT_TYPES.contains(&t)
}

fn message_has_meaningful_content(msg: &Value) -> bool {
    let role = msg.get("role").and_then(Value::as_str);
    if role == Some(ROLE_TOOL) {
        return true;
    }
    if role == Some(ROLE_ASSISTANT) && msg.get("tool_calls").is_some() {
        return true;
    }
    match msg.get("content") {
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Array(blocks)) => blocks.iter().any(|b| {
            if b.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT) {
                b.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.trim().is_empty())
            } else {
                b.get("type").is_some()
            }
        }),
        _ => true,
    }
}

pub fn filter_to_openai_format(body: &mut Value, opts: FilterOptions) -> &mut Value {
    let Some(root) = body.as_object_mut() else {
        return body;
    };

    if let Some(Value::Array(messages)) = root.get_mut("messages") {
        let mut mapped = Vec::with_capacity(messages.len());
        for msg in messages.drain(..) {
            let mut obj = match msg {
                Value::Object(map) => map,
                other => {
                    mapped.push(other);
                    continue;
                }
            };

            if obj.get("role").and_then(Value::as_str) == Some(ROLE_DEVELOPER) {
                obj.insert("role".into(), Value::String(ROLE_SYSTEM.to_string()));
            }

            let role = obj.get("role").and_then(Value::as_str);
            let has_tool_calls = obj.get("tool_calls").is_some();
            if role == Some(ROLE_TOOL) || (role == Some(ROLE_ASSISTANT) && has_tool_calls) {
                mapped.push(Value::Object(obj));
                continue;
            }

            if obj.get("content").is_some_and(Value::is_string) {
                mapped.push(Value::Object(obj));
                continue;
            }

            if let Some(Value::Array(content)) = obj.get_mut("content") {
                let mut filtered = Vec::new();
                for block in content.iter() {
                    let block_type = block.get("type").and_then(Value::as_str);
                    if matches!(
                        block_type,
                        Some(CLAUDE_BLOCK_THINKING) | Some(CLAUDE_BLOCK_REDACTED_THINKING)
                    ) {
                        continue;
                    }
                    if is_valid_content_block(block) {
                        filtered.push(strip_block(block, opts.preserve_cache_control));
                    } else if block_type == Some(CLAUDE_BLOCK_TOOL_USE) {
                        continue;
                    } else if block_type == Some(CLAUDE_BLOCK_TOOL_RESULT) {
                        filtered.push(strip_block(block, opts.preserve_cache_control));
                    }
                }

                if filtered.is_empty() {
                    let mut empty_text = Map::new();
                    empty_text.insert("type".into(), Value::String(OPENAI_BLOCK_TEXT.into()));
                    empty_text.insert("text".into(), Value::String(String::new()));
                    filtered.push(Value::Object(empty_text));
                }
                *content = filtered;
            }

            mapped.push(Value::Object(obj));
        }

        mapped.retain(message_has_meaningful_content);
        root.insert("messages".into(), Value::Array(mapped));
    }

    if root
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        root.shift_remove("tools");
    }

    if let Some(Value::Array(tools)) = root.get_mut("tools") {
        if !tools.is_empty() {
            let mut normalized = Vec::new();
            for tool in tools.drain(..) {
                if tool.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_FUNCTION)
                    && tool.get("function").is_some()
                {
                    normalized.push(tool);
                    continue;
                }

                let is_claude = tool.get("name").is_some()
                    && (tool.get("input_schema").is_some() || tool.get("description").is_some());
                if is_claude {
                    let name = tool.get("name").cloned().unwrap_or(Value::Null);
                    let description = tool
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let parameters = tool
                        .get("input_schema")
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));

                    let mut function_map = Map::new();
                    function_map.insert("name".into(), name);
                    function_map.insert("description".into(), Value::String(description));
                    function_map.insert("parameters".into(), parameters);

                    let mut tool_map = Map::new();
                    tool_map.insert(
                        "type".into(),
                        Value::String(OPENAI_BLOCK_FUNCTION.to_string()),
                    );
                    tool_map.insert("function".into(), Value::Object(function_map));
                    normalized.push(Value::Object(tool_map));
                    continue;
                }

                if let Some(declarations) =
                    tool.get("functionDeclarations").and_then(Value::as_array)
                {
                    for decl in declarations {
                        let name = decl.get("name").cloned().unwrap_or(Value::Null);
                        let description = decl
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let parameters = decl
                            .get("parameters")
                            .cloned()
                            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));

                        let mut function_map = Map::new();
                        function_map.insert("name".into(), name);
                        function_map.insert("description".into(), Value::String(description));
                        function_map.insert("parameters".into(), parameters);

                        let mut tool_map = Map::new();
                        tool_map.insert(
                            "type".into(),
                            Value::String(OPENAI_BLOCK_FUNCTION.to_string()),
                        );
                        tool_map.insert("function".into(), Value::Object(function_map));
                        normalized.push(Value::Object(tool_map));
                    }
                    continue;
                }

                normalized.push(tool);
            }
            *tools = normalized;
        }
    }

    if let Some(choice) = root.get("tool_choice").and_then(Value::as_object).cloned() {
        match choice.get("type").and_then(Value::as_str) {
            Some("auto") => {
                root.insert("tool_choice".into(), json!("auto"));
            }
            Some("any") => {
                root.insert("tool_choice".into(), json!("required"));
            }
            Some("tool") => {
                if let Some(name) = choice.get("name").and_then(Value::as_str) {
                    let mut function_map = Map::new();
                    function_map.insert("name".into(), Value::String(name.to_string()));
                    let mut tool_map = Map::new();
                    tool_map.insert(
                        "type".into(),
                        Value::String(OPENAI_BLOCK_FUNCTION.to_string()),
                    );
                    tool_map.insert("function".into(), Value::Object(function_map));
                    root.insert("tool_choice".into(), Value::Object(tool_map));
                }
            }
            _ => {}
        }
    }

    body
}
