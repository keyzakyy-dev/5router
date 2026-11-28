use serde_json::{json, Map, Value};

use crate::get_capabilities_for_model;
use schema_translator::blocks::{
    CLAUDE_BLOCK_CONTAINER_UPLOAD, CLAUDE_BLOCK_DOCUMENT, CLAUDE_BLOCK_IMAGE,
    CLAUDE_BLOCK_REDACTED_THINKING, CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_THINKING,
    CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_USER};

pub const DEFAULT_THINKING_CLAUDE_SIGNATURE: &str = "EpwGCkYIChgCKkCzVUuRrg7CcglSUWEef4rH6o35g9UYS8ZPe0/VomQTBsFx6sttYNj5l8GqgW6ejuHyYqpFToxIbZl0bw17l5dJEgzCnqDO0Z8fRlMrNgsaDLS1cnCjC53KBqE0CCIwAADQdo1eO+7qPAmo8J4WR3JPmr92S97kmvr5K1iPMiOpkZNj8mEXW8uzBoOJs/9ZKoMFiqHJ3UObwaJDqFOW70E9oCwDoc6jesaWVAEdN5vWfKMpIkjFJjECdjIdkxyJNJ8Ib8yXVal3qwE7uThoPRqSZDdHB5mmwPEjWE/90cSYCbtX2YsJki1265CabBb8/QEkODXg4kgRrL+c8e8rRXz/dr1RswvaPuzEdGKHRNi9UooNUeOK4/ebx1KkP9YZttyohN9GWqlts36kOoW0Cfie/ABDgF9g534BPth/sstxDM6d79QlRmh6NxizyTF74DXJI34u0M4tTRchqE5pAq85SgdJaa+dix1yJPMji8m6nZkwJbscJb9rdc2MKyKWjz8QL2+rTSSuZ2F1k1qSsW0xNcI7qLcI12Vncfn/VqY6YOIZy/saZBR0ezXvN6g+UYbuIdyVg7AyIFZt3nbrO7/kmOEb2VKzygwklHGEIJHfFgMpH3JSrAzbZIowVHOF7VaJ+KXRFDCFin7hHTOiOsdg+1ij1mML9Z/x/9CP4b7OUcaQm1llDZPSHc6rZMNL3DdB+fW5YfmNgKU35S+7AMtA10nVILzDAk1UV4T2K9Do09JlI6rjOs9UuULlIN2Z0eE8YTlANR6uQcw7lMcdfqYE8tke4rDKc2dDiaS5vVe45VewICNpdXGN11yw8QqH7p27CR1HtN30e0tHXOR3bIwWk/Yb6O5fTaKG6Ri8e5ZCPvdD9HqepVi188nM0iTjJqL58F3ni04ECIhcbyaQWnuTes1Kw4CMwiZDLQkk8Hgz7HkUOf1btQTF/0nhD7ry0n0hAEg2PaDM3V6TjOjf4hEldRmeqERcQF1PfgKb6ZM12rlIIfUqKACczWJSzTV158+47HX36o0cgux6nFlv/DE+sEiRVxgB";

const TRAILING_USER_PLACEHOLDER: &str = "Continue.";

pub fn ensure_trailing_user_turn(
    messages: &[Value],
    original_last_role: Option<&str>,
) -> Vec<Value> {
    if original_last_role == Some(ROLE_ASSISTANT) {
        return messages.to_vec();
    }
    let last_role = messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str);
    if last_role != Some(ROLE_ASSISTANT) {
        return messages.to_vec();
    }
    let mut out = messages.to_vec();
    out.push(json!({
        "role": ROLE_USER,
        "content": [{
            "type": CLAUDE_BLOCK_TEXT,
            "text": TRAILING_USER_PLACEHOLDER
        }]
    }));
    out
}

pub fn last_cacheable_tool_index(tools: &[Value]) -> Option<usize> {
    tools
        .iter()
        .rposition(|t| t.get("defer_loading").and_then(Value::as_bool) != Some(true))
}

fn is_contentful_block(block: &Value) -> bool {
    let Some(t) = block.get("type").and_then(Value::as_str) else {
        return false;
    };
    if t == CLAUDE_BLOCK_TEXT {
        return block
            .get("text")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.trim().is_empty());
    }
    matches!(
        t,
        CLAUDE_BLOCK_TOOL_USE
            | CLAUDE_BLOCK_TOOL_RESULT
            | CLAUDE_BLOCK_IMAGE
            | CLAUDE_BLOCK_DOCUMENT
            | CLAUDE_BLOCK_CONTAINER_UPLOAD
    )
}

pub fn has_valid_content(msg: &Value) -> bool {
    match msg.get("content") {
        Some(Value::String(text)) => !text.trim().is_empty(),
        Some(Value::Object(_)) => is_contentful_block(msg.get("content").unwrap()),
        Some(Value::Array(blocks)) => blocks.iter().any(is_contentful_block),
        _ => false,
    }
}

pub fn normalize_message_content(msg: &mut Value) {
    if let Some(content) = msg.get_mut("content") {
        if content.is_object() {
            let mut obj = content.as_object().unwrap().clone();
            obj.shift_remove("cache_control");
            *content = Value::Array(vec![Value::Object(obj)]);
        }
    }
}

pub fn fix_tool_use_ordering(messages: Vec<Value>) -> Vec<Value> {
    if messages.len() <= 1 {
        return messages;
    }

    let mut pass1 = Vec::with_capacity(messages.len());
    for mut msg in messages {
        let is_assistant = msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT);
        if is_assistant {
            if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                let has_tool_use = content
                    .iter()
                    .any(|b| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_USE));
                if has_tool_use {
                    let mut new_content = Vec::new();
                    let mut found_tool_use = false;
                    for block in content.drain(..) {
                        let t = block.get("type").and_then(Value::as_str);
                        if t == Some(CLAUDE_BLOCK_TOOL_USE)
                            || matches!(
                                t,
                                Some(CLAUDE_BLOCK_THINKING) | Some(CLAUDE_BLOCK_REDACTED_THINKING)
                            )
                            || !found_tool_use
                        {
                            if t == Some(CLAUDE_BLOCK_TOOL_USE) {
                                found_tool_use = true;
                            }
                            new_content.push(block);
                        }
                    }
                    *content = new_content;
                }
            }
        }
        pass1.push(msg);
    }

    let mut merged: Vec<Value> = Vec::new();
    for msg in pass1 {
        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
        let last_role = merged
            .last()
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);

        if last_role == Some(role) {
            let last = merged.last_mut().unwrap();
            let last_content = match last.get("content") {
                Some(Value::Array(arr)) => arr.clone(),
                Some(Value::String(s)) => {
                    vec![json!({ "type": CLAUDE_BLOCK_TEXT, "text": s })]
                }
                _ => Vec::new(),
            };
            let msg_content = match msg.get("content") {
                Some(Value::Array(arr)) => arr.clone(),
                Some(Value::String(s)) => {
                    vec![json!({ "type": CLAUDE_BLOCK_TEXT, "text": s })]
                }
                _ => Vec::new(),
            };

            let mut tool_results = Vec::new();
            let mut other_content = Vec::new();

            for b in last_content.into_iter().chain(msg_content) {
                if b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_RESULT) {
                    tool_results.push(b);
                } else {
                    other_content.push(b);
                }
            }

            tool_results.extend(other_content);
            last["content"] = Value::Array(tool_results);
        } else {
            let content = match msg.get("content") {
                Some(Value::Array(arr)) => Value::Array(arr.clone()),
                Some(Value::String(s)) => {
                    json!([{ "type": CLAUDE_BLOCK_TEXT, "text": s }])
                }
                _ => json!([]),
            };
            merged.push(json!({
                "role": role,
                "content": content
            }));
        }
    }

    merged
}

fn handles_thinking_blocks(provider: Option<&str>) -> bool {
    provider == Some("claude")
        || provider.is_some_and(|p| p.starts_with("anthropic-compatible"))
        || provider == Some("deepseek")
}

pub fn is_deepseek_model(model: &str) -> bool {
    let clean = model
        .rfind('(')
        .map(|i| &model[..i])
        .unwrap_or(model)
        .trim();
    let base = clean.rfind('/').map(|i| &clean[i + 1..]).unwrap_or(clean);
    base.to_ascii_lowercase().starts_with("deepseek-")
}

fn build_thinking_placeholder(provider: Option<&str>, unsigned: bool) -> Value {
    let mut block = json!({
        "type": CLAUDE_BLOCK_THINKING,
        "thinking": "."
    });
    if provider != Some("deepseek") && !unsigned {
        block["signature"] = json!(DEFAULT_THINKING_CLAUDE_SIGNATURE);
    }
    block
}

fn strip_cache_prefix(sig: &str) -> &str {
    let trimmed = sig.trim();
    match trimmed.find('#') {
        Some(i) => trimmed[i + 1..].trim(),
        None => trimmed,
    }
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0;
    for &b in input.as_bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

pub fn is_valid_claude_signature(raw_sig: Option<&str>) -> bool {
    let Some(raw) = raw_sig else {
        return false;
    };
    let sig = strip_cache_prefix(raw);
    if sig.is_empty() || sig.len() > 32 * 1024 * 1024 {
        return false;
    }
    match sig.as_bytes().first() {
        Some(b'E') => {
            let decoded = base64_decode(sig);
            decoded.is_some_and(|bytes| bytes.first() == Some(&0x12))
        }
        Some(b'R') => {
            let outer = base64_decode(sig);
            if !outer
                .as_ref()
                .is_some_and(|bytes| bytes.first() == Some(&0x45))
            {
                return false;
            }
            let outer_bytes = outer.unwrap();
            let outer_str = String::from_utf8_lossy(&outer_bytes);
            let inner = base64_decode(&outer_str);
            inner.is_some_and(|bytes| bytes.first() == Some(&0x12))
        }
        _ => false,
    }
}

pub fn hoist_tool_result_images(body: &mut Value) -> bool {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };

    let mut touched = false;
    for msg in messages.iter_mut() {
        if msg.get("role").and_then(Value::as_str) != Some(ROLE_USER) {
            continue;
        }
        let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };

        let mut hoisted = Vec::new();
        for block in content.iter_mut() {
            if block.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_RESULT) {
                continue;
            }
            let tool_use_id = block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let Some(inner_content) = block.get_mut("content").and_then(Value::as_array_mut) else {
                continue;
            };

            let images: Vec<Value> = inner_content
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_IMAGE))
                .cloned()
                .collect();
            if images.is_empty() {
                continue;
            }

            let rest: Vec<Value> = inner_content
                .iter()
                .filter(|c| c.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_IMAGE))
                .cloned()
                .collect();

            hoisted.push(json!({
                "type": CLAUDE_BLOCK_TEXT,
                "text": format!("[Image from tool result {tool_use_id}]")
            }));
            hoisted.extend(images);

            if rest.is_empty() {
                *inner_content = vec![json!({
                    "type": CLAUDE_BLOCK_TEXT,
                    "text": "(image attached below)"
                })];
            } else {
                *inner_content = rest;
            }
        }

        if !hoisted.is_empty() {
            touched = true;
            content.extend(hoisted);
        }
    }

    touched
}

fn count_cache_control_blocks(body: &Value) -> usize {
    let mut n = 0;
    if let Some(sys) = body.get("system").and_then(Value::as_array) {
        for b in sys {
            if b.get("cache_control").is_some() {
                n += 1;
            }
        }
    }
    if let Some(tools) = body.get("tools").and_then(Value::as_array) {
        for t in tools {
            if t.get("cache_control").is_some() {
                n += 1;
            }
        }
    }
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for m in messages {
            if let Some(content) = m.get("content").and_then(Value::as_array) {
                for b in content {
                    if b.get("cache_control").is_some() {
                        n += 1;
                    }
                }
            } else if m
                .get("content")
                .and_then(|c| c.get("cache_control"))
                .is_some()
            {
                n += 1;
            }
        }
    }
    n
}

fn mark_last_cacheable_block(msg: &mut Value) -> bool {
    let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) else {
        return false;
    };
    for block in content.iter_mut().rev() {
        let Some(obj) = block.as_object_mut() else {
            continue;
        };
        let t = obj.get("type").and_then(Value::as_str);
        if matches!(
            t,
            Some(CLAUDE_BLOCK_THINKING) | Some(CLAUDE_BLOCK_REDACTED_THINKING)
        ) {
            continue;
        }
        obj.insert("cache_control".into(), json!({ "type": "ephemeral" }));
        return true;
    }
    false
}

fn mark_final_tool_results(body: &mut Value) -> bool {
    let count = count_cache_control_blocks(body);
    if count >= 4 {
        return false;
    }
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return false;
    };
    let Some(last) = messages.last_mut() else {
        return false;
    };
    if last.get("role").and_then(Value::as_str) != Some(ROLE_USER) {
        return false;
    }
    let Some(content) = last.get("content").and_then(Value::as_array) else {
        return false;
    };
    let has_tool_result = content
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_RESULT));
    if !has_tool_result {
        return false;
    }
    let has_cache_control = content.iter().any(|b| b.get("cache_control").is_some());
    if has_cache_control {
        return false;
    }
    mark_last_cacheable_block(last)
}

pub fn prepare_claude_request<'a>(
    body: &'a mut Value,
    provider: Option<&str>,
    _api_key: Option<&str>,
    _connection_id: Option<&str>,
    _raw_headers: Option<&Value>,
    _session_id: Option<&str>,
) -> &'a mut Value {
    if let Some(p) = provider {
        if let Some(config) = provider_registry::provider_config(p) {
            if config
                .get("quirks")
                .and_then(|q| q.get("dropOutputConfig"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                if let Some(map) = body.as_object_mut() {
                    map.shift_remove("output_config");
                }
            }
        }
    }

    let is_anthropic_serving = provider == Some("claude")
        || provider.is_some_and(|p| p.starts_with("anthropic-compatible-"));
    if !is_anthropic_serving {
        if let Some(map) = body.as_object_mut() {
            map.shift_remove("context_management");
        }
    }

    let model_str = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let model_caps = get_capabilities_for_model(provider, &model_str);

    if let Some(ref off_type) = model_caps.thinking_off_type {
        let is_disabled = body
            .get("thinking")
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str)
            == Some("disabled");
        if is_disabled {
            body["thinking"] = json!({ "type": off_type });
            let effort = body
                .get("output_config")
                .and_then(|oc| oc.get("effort"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if effort.as_deref() == Some("xhigh") || effort.as_deref() == Some("max") {
                if let Some(oc) = body.get_mut("output_config").and_then(Value::as_object_mut) {
                    oc.insert("effort".into(), json!("high"));
                }
            }
        }
    }

    if model_caps.forced_tool_choice == Some(false) {
        let choice_type = body
            .get("tool_choice")
            .and_then(|tc| tc.get("type"))
            .and_then(Value::as_str);
        if choice_type == Some("any") || choice_type == Some("tool") {
            let disable_parallel = body
                .get("tool_choice")
                .and_then(|tc| tc.get("disable_parallel_tool_use"))
                .cloned();
            let mut new_tc = Map::new();
            new_tc.insert("type".into(), json!("auto"));
            if let Some(dp) = disable_parallel {
                new_tc.insert("disable_parallel_tool_use".into(), dp);
            }
            body["tool_choice"] = Value::Object(new_tc);
        }
    }

    if let Some(max_tokens_val) = body.get("max_tokens").and_then(Value::as_i64) {
        let ceiling = if model_caps.max_output > 0 {
            model_caps.max_output
        } else {
            64000
        };
        let mut max_tokens = max_tokens_val;
        if max_tokens > ceiling {
            max_tokens = ceiling;
        }

        let is_enabled = body
            .get("thinking")
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str)
            == Some("enabled");
        let budget_tokens_val = body
            .get("thinking")
            .and_then(|t| t.get("budget_tokens"))
            .and_then(Value::as_i64);

        if is_enabled {
            if let Some(mut budget_tokens) = budget_tokens_val {
                if budget_tokens >= max_tokens {
                    max_tokens = (budget_tokens + 1024).min(ceiling);
                    if budget_tokens >= max_tokens {
                        budget_tokens = (max_tokens - 1024).max(1024);
                        body["thinking"]["budget_tokens"] = json!(budget_tokens);
                    }
                }
            }
        }
        body["max_tokens"] = json!(max_tokens);
    }

    if let Some(system) = body.get_mut("system").and_then(Value::as_array_mut) {
        let len = system.len();
        for (i, block) in system.iter_mut().enumerate() {
            if let Some(map) = block.as_object_mut() {
                map.shift_remove("cache_control");
                if i == len - 1 {
                    map.insert(
                        "cache_control".into(),
                        json!({ "type": "ephemeral", "ttl": "1h" }),
                    );
                }
            }
        }
    }

    let messages_snapshot = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .map(std::mem::take);
    if let Some(mut messages) = messages_snapshot {
        {
            let len = messages.len();
            let original_last_role = messages
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut filtered = Vec::new();

            for (i, msg) in messages.iter_mut().enumerate() {
                normalize_message_content(msg);
                if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                    for block in content.iter_mut() {
                        if let Some(map) = block.as_object_mut() {
                            map.shift_remove("cache_control");
                        }
                    }
                }

                let is_final_assistant =
                    i == len - 1 && msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT);
                if is_final_assistant || has_valid_content(msg) {
                    filtered.push(msg.clone());
                }
            }

            filtered = fix_tool_use_ordering(filtered);
            filtered = ensure_trailing_user_turn(&filtered, original_last_role.as_deref());

            let last_message_is_user = filtered
                .last()
                .and_then(|m| m.get("role"))
                .and_then(Value::as_str)
                == Some(ROLE_USER);

            let deep_seek_served = provider == Some("deepseek")
                || (provider == Some("opencode-go") && is_deepseek_model(&model_str));

            let thinking_enabled = last_message_is_user
                && (body
                    .get("thinking")
                    .and_then(|t| t.get("type"))
                    .and_then(Value::as_str)
                    == Some("enabled")
                    || (deep_seek_served
                        && body
                            .get("thinking")
                            .and_then(|t| t.get("type"))
                            .and_then(Value::as_str)
                            == Some("adaptive")));

            let mut last_assistant_processed = false;
            for msg in filtered.iter_mut().rev() {
                if msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT) {
                    if let Some(content) = msg.get_mut("content").and_then(Value::as_array_mut) {
                        if !last_assistant_processed && !content.is_empty() {
                            for block in content.iter_mut().rev() {
                                let t = block.get("type").and_then(Value::as_str);
                                if !matches!(
                                    t,
                                    Some(CLAUDE_BLOCK_THINKING)
                                        | Some(CLAUDE_BLOCK_REDACTED_THINKING)
                                ) {
                                    if let Some(map) = block.as_object_mut() {
                                        map.insert(
                                            "cache_control".into(),
                                            json!({ "type": "ephemeral" }),
                                        );
                                    }
                                    break;
                                }
                            }
                            last_assistant_processed = true;
                        }

                        if handles_thinking_blocks(provider) || deep_seek_served {
                            let mut has_tool_use = false;
                            let mut has_kept_thinking = false;
                            let is_claude_native = provider == Some("claude");
                            let mut kept = Vec::new();

                            for mut block in content.drain(..) {
                                let t = block.get("type").and_then(Value::as_str);
                                let is_thinking = matches!(
                                    t,
                                    Some(CLAUDE_BLOCK_THINKING)
                                        | Some(CLAUDE_BLOCK_REDACTED_THINKING)
                                );
                                if is_thinking {
                                    let thinking_text =
                                        block.get("thinking").and_then(Value::as_str).unwrap_or("");
                                    if thinking_text.trim().is_empty() {
                                        continue;
                                    }
                                    let sig = block.get("signature").and_then(Value::as_str);
                                    if is_claude_native {
                                        if is_valid_claude_signature(sig) {
                                            has_kept_thinking = true;
                                            kept.push(block);
                                        }
                                    } else if deep_seek_served {
                                        has_kept_thinking = true;
                                        kept.push(block);
                                    } else {
                                        block["signature"] =
                                            json!(DEFAULT_THINKING_CLAUDE_SIGNATURE);
                                        has_kept_thinking = true;
                                        kept.push(block);
                                    }
                                    continue;
                                }
                                if t == Some(CLAUDE_BLOCK_TOOL_USE) {
                                    has_tool_use = true;
                                }
                                kept.push(block);
                            }

                            if thinking_enabled && !has_kept_thinking && has_tool_use {
                                kept.insert(
                                    0,
                                    build_thinking_placeholder(provider, deep_seek_served),
                                );
                            }
                            *content = kept;
                        }
                    }
                }
            }

            messages = filtered;
        }
        if let Some(map) = body.as_object_mut() {
            map.insert("messages".into(), Value::Array(messages));
        }
    }

    if let Some(tools_val) = body.get_mut("tools") {
        if let Some(tools) = tools_val.as_array_mut() {
            if provider != Some("claude") {
                let supported_types = provider
                    .and_then(provider_registry::provider_config)
                    .and_then(|c| c.get("quirks").cloned())
                    .and_then(|q| q.get("claudeSupportedToolTypes").cloned());
                let has_whitelist = supported_types.as_ref().and_then(Value::as_array);

                let mut filtered = Vec::new();
                for tool in tools.drain(..) {
                    let tool_type = tool.get("type").and_then(Value::as_str);
                    let keep = if tool_type.is_none() || tool_type == Some("function") {
                        true
                    } else if let Some(whitelist) = has_whitelist {
                        whitelist.iter().any(|t| t.as_str() == tool_type)
                    } else {
                        false
                    };

                    if !keep {
                        continue;
                    }

                    if let Some(function) = tool.get("function") {
                        filtered.push(json!({
                            "name": function.get("name").cloned().unwrap_or(Value::Null),
                            "description": function.get("description").cloned().unwrap_or_else(|| json!("")),
                            "input_schema": function.get("parameters").cloned().unwrap_or_else(|| json!({ "type": "object", "properties": {} }))
                        }));
                    } else if has_whitelist.is_some() {
                        filtered.push(tool);
                    } else if let Some(mut map) = tool.as_object().cloned() {
                        map.shift_remove("type");
                        filtered.push(Value::Object(map));
                    }
                }
                *tools = filtered;
            }

            if let Some(last_cacheable) = last_cacheable_tool_index(tools) {
                for (i, tool) in tools.iter_mut().enumerate() {
                    if let Some(map) = tool.as_object_mut() {
                        map.shift_remove("cache_control");
                        if i == last_cacheable {
                            map.insert(
                                "cache_control".into(),
                                json!({ "type": "ephemeral", "ttl": "1h" }),
                            );
                        }
                    }
                }
            }

            if tools.is_empty() {
                if let Some(map) = body.as_object_mut() {
                    map.shift_remove("tools");
                    map.shift_remove("tool_choice");
                }
            }
        }
    }

    if provider != Some("claude")
        && !provider.is_some_and(|p| p.starts_with("anthropic-compatible"))
    {
        hoist_tool_result_images(body);
    }

    mark_final_tool_results(body);

    body
}
