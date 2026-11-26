//! Port of `open-sse/translator/request/antigravity-to-openai.js` (ADR-076).
//!
//! | JS | Rust |
//! |---|---|
//! | `antigravityToOpenAIRequest(model, body, stream)` | [`antigravity_to_openai_request`] |
//!
//! The reverse of the Antigravity envelope: a Cloud Code body
//! (`project`, `model`, `request.{contents,systemInstruction,tools,…}`) becomes
//! an OpenAI chat request.
//!
//! # Details that are not obvious from the source
//!
//! * `body.request || body` is **truthiness**, so a truthy non-object `request`
//!   is used as-is and every read on it misses.
//! * `convertContent` has no `continue` between the text, `inlineData`,
//!   `functionCall` and `functionResponse` branches — one part can produce a
//!   text block **and** a tool call. Only the two thought branches skip ahead.
//! * `budgetToEffort(thinkingBudget || 0)` means a falsy budget never yields an
//!   effort; the `|| 0` is kept as written.
//! * A message's `role` is only written when `content.role` exists (JS
//!   `undefined` drops the key from the payload).

use schema_translator::blocks::{OPENAI_BLOCK_FUNCTION, OPENAI_BLOCK_IMAGE_URL, OPENAI_BLOCK_TEXT};
use schema_translator::concerns::max_tokens::adjust_max_tokens_default;
use schema_translator::concerns::message::{collapse_text_parts, CollapsedParts};
use schema_translator::concerns::thinking::budget_to_effort;
use schema_translator::roles::{
    GEMINI_ROLE_MODEL, GEMINI_ROLE_USER, ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER,
};
use serde_json::{json, Map, Value};

/// `antigravityToOpenAIRequest(model, body, stream)`.
pub fn antigravity_to_openai_request(model: &Value, body: &Value, stream: Option<&Value>) -> Value {
    // `body.request || body`
    let req = match body.get("request").filter(|v| js_truthy(v)) {
        Some(request) => request,
        None => body,
    };

    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    result.insert("messages".into(), Value::Array(Vec::new()));
    if let Some(stream) = stream {
        result.insert("stream".into(), stream.clone());
    }

    if let Some(config) = req.get("generationConfig").filter(|v| js_truthy(v)) {
        if let Some(max_output) = config.get("maxOutputTokens").filter(|v| js_truthy(v)) {
            // `adjustMaxTokens({max_tokens, tools: req.tools})` with the module's
            // own default ceiling — not the model's.
            let temp_body = json!({
                "max_tokens": max_output,
                "tools": req.get("tools").cloned().unwrap_or(Value::Null),
            });
            result.insert("max_tokens".into(), adjust_max_tokens_default(&temp_body));
        }
        // `!== undefined` — null and false are kept.
        if let Some(temperature) = config.get("temperature") {
            result.insert("temperature".into(), temperature.clone());
        }
        if let Some(top_p) = config.get("topP") {
            result.insert("top_p".into(), top_p.clone());
        }
        if let Some(top_k) = config.get("topK") {
            result.insert("top_k".into(), top_k.clone());
        }

        if let Some(thinking) = config.get("thinkingConfig").filter(|v| js_truthy(v)) {
            // `thinkingBudget || 0`
            let budget = thinking
                .get("thinkingBudget")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(0));
            if let Some(effort) = budget_to_effort(&budget) {
                result.insert("reasoning_effort".into(), json!(effort));
            }
        }
    }

    let mut messages: Vec<Value> = Vec::new();

    if let Some(system) = req.get("systemInstruction").filter(|v| js_truthy(v)) {
        let text = extract_text(system);
        if !text.is_empty() {
            messages.push(json!({"role": ROLE_SYSTEM, "content": text}));
        }
    }

    if let Some(Value::Array(contents)) = req.get("contents").filter(|v| js_truthy(v)) {
        for content in contents {
            if let Some(converted) = convert_content(content) {
                match converted {
                    Value::Array(items) => messages.extend(items),
                    single => messages.push(single),
                }
            }
        }
    }
    result.insert("messages".into(), Value::Array(messages));

    if let Some(Value::Array(tools)) = req.get("tools").filter(|v| js_truthy(v)) {
        let mut converted: Vec<Value> = Vec::new();
        for tool in tools {
            let Some(Value::Array(declarations)) = tool.get("functionDeclarations") else {
                continue;
            };
            for func in declarations {
                let parameters = match func.get("parameters").map(normalize_schema_types) {
                    Some(schema) if js_truthy(&schema) => schema,
                    _ => json!({"type": "object", "properties": {}}),
                };
                converted.push(json!({
                    "type": OPENAI_BLOCK_FUNCTION,
                    "function": {
                        "name": func.get("name").cloned().unwrap_or(Value::Null),
                        "description": match func.get("description").filter(|v| js_truthy(v)) {
                            Some(description) => description.clone(),
                            None => json!(""),
                        },
                        // `normalizeSchemaTypes(...) || {...}`
                        "parameters": parameters,
                    },
                }));
            }
        }
        result.insert("tools".into(), Value::Array(converted));
    }

    Value::Object(result)
}

/// `normalizeSchemaTypes(schema)` — lowercases `type`, drops `enumDescriptions`,
/// and recurses into `properties`/`items`.
///
/// An **array** is only shallow-copied: the source never recurses into one, so
/// neither does this.
fn normalize_schema_types(schema: &Value) -> Value {
    match schema {
        Value::Array(items) => Value::Array(items.clone()),
        Value::Object(map) => {
            let mut out = map.clone();

            if let Some(Value::String(kind)) = out.get("type") {
                let lowered = kind.to_lowercase();
                out.insert("type".into(), Value::String(lowered));
            }
            // `delete` keeps the remaining keys in place.
            out.shift_remove("enumDescriptions");

            // `if (result.properties)` — truthy, then always replaced by a
            // normalized object (an empty `{}` is truthy too).
            if let Some(properties) = out.get("properties").filter(|v| js_truthy(v)).cloned() {
                let mut normalized = Map::new();
                match &properties {
                    Value::Object(entries) => {
                        for (key, value) in entries {
                            normalized.insert(key.clone(), normalize_schema_types(value));
                        }
                    }
                    // `Object.entries` on a truthy non-object yields index→char
                    // pairs; no real schema does this, but it is what JS does.
                    Value::String(text) => {
                        for (index, ch) in text.chars().enumerate() {
                            normalized.insert(index.to_string(), Value::String(ch.to_string()));
                        }
                    }
                    _ => {}
                }
                out.insert("properties".into(), Value::Object(normalized));
            }

            if let Some(items) = out.get("items").filter(|v| js_truthy(v)).cloned() {
                out.insert("items".into(), normalize_schema_types(&items));
            }

            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// `convertContent(content)` — one message, an array of them, or `None`.
fn convert_content(content: &Value) -> Option<Value> {
    let content_role = content.get("role");
    let role = match content_role.and_then(Value::as_str) {
        Some(GEMINI_ROLE_MODEL) => Some(Value::String(ROLE_ASSISTANT.into())),
        Some(GEMINI_ROLE_USER) => Some(Value::String(ROLE_USER.into())),
        _ => content_role.cloned(),
    };

    let parts = content.get("parts").filter(|v| js_truthy(v))?;
    let Value::Array(parts) = parts else {
        return None;
    };

    let mut text_parts: Vec<Value> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();
    let mut tool_results: Vec<Value> = Vec::new();
    let mut reasoning_content = String::new();

    for part in parts {
        // Thinking content: `part.thought === true && part.text`.
        if part.get("thought") == Some(&Value::Bool(true)) {
            if let Some(text) = part.get("text").filter(|v| js_truthy(v)) {
                reasoning_content.push_str(&js_number_core::js_string(text));
                continue;
            }
        }

        // A signed part carrying text is regular text after the thinking block.
        if part.get("thoughtSignature").is_some_and(js_truthy) && part.get("text").is_some() {
            if let Some(text) = part.get("text").filter(|v| js_truthy(v)) {
                text_parts.push(json!({"type": OPENAI_BLOCK_TEXT, "text": text}));
            }
            continue;
        }

        // `part.text !== undefined && part.text !== ""`
        if let Some(text) = part.get("text").filter(|v| **v != json!("")) {
            text_parts.push(json!({"type": OPENAI_BLOCK_TEXT, "text": text}));
        }

        if let Some(inline) = part.get("inlineData").filter(|v| js_truthy(v)) {
            text_parts.push(json!({
                "type": OPENAI_BLOCK_IMAGE_URL,
                "image_url": {
                    "url": encode_data_uri_js(inline.get("mimeType"), inline.get("data")),
                },
            }));
        }

        if let Some(call) = part.get("functionCall").filter(|v| js_truthy(v)) {
            let id = call
                .get("id")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| {
                    // A template literal stringifies an absent key as
                    // `"undefined"`, so the fallback id is `call_undefined`.
                    json!(format!("call_{}", template_string(call.get("name"))))
                });
            let args = call
                .get("args")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut function = Map::new();
            // `name: part.functionCall.name` — an absent key is `undefined` and
            // drops out of the payload.
            if let Some(name) = call.get("name") {
                function.insert("name".into(), name.clone());
            }
            function.insert(
                "arguments".into(),
                Value::String(js_number_core::js_json_stringify(&args)),
            );
            tool_calls.push(json!({
                "id": id,
                "type": OPENAI_BLOCK_FUNCTION,
                "function": Value::Object(function),
            }));
        }

        if let Some(response) = part.get("functionResponse").filter(|v| js_truthy(v)) {
            let id = response
                .get("id")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| {
                    json!(format!("call_{}", template_string(response.get("name"))))
                });
            // `response?.result || response || {}`
            let payload = response
                .get("response")
                .filter(|v| js_truthy(v))
                .and_then(|r| r.get("result").filter(|v| js_truthy(v)))
                .or_else(|| response.get("response").filter(|v| js_truthy(v)))
                .cloned()
                .unwrap_or_else(|| json!({}));
            tool_results.push(json!({
                "role": ROLE_TOOL,
                "tool_call_id": id,
                "content": js_number_core::js_json_stringify(&payload),
            }));
        }
    }

    let has_extras =
        !tool_calls.is_empty() || !text_parts.is_empty() || !reasoning_content.is_empty();

    if !tool_results.is_empty() {
        if has_extras {
            let mut assistant = Map::new();
            assistant.insert("role".into(), json!(ROLE_ASSISTANT));
            if !text_parts.is_empty() {
                assistant.insert("content".into(), collapse(&text_parts));
            }
            if !reasoning_content.is_empty() {
                assistant.insert(
                    "reasoning_content".into(),
                    Value::String(reasoning_content.clone()),
                );
            }
            if !tool_calls.is_empty() {
                assistant.insert("tool_calls".into(), Value::Array(tool_calls.clone()));
            }
            let mut out = tool_results;
            out.push(Value::Object(assistant));
            return Some(Value::Array(out));
        }
        return Some(Value::Array(tool_results));
    }

    if !tool_calls.is_empty() {
        let mut msg = Map::new();
        msg.insert("role".into(), json!(ROLE_ASSISTANT));
        if !text_parts.is_empty() {
            msg.insert("content".into(), collapse(&text_parts));
        }
        if !reasoning_content.is_empty() {
            msg.insert("reasoning_content".into(), Value::String(reasoning_content));
        }
        msg.insert("tool_calls".into(), Value::Array(tool_calls));
        return Some(Value::Object(msg));
    }

    if !text_parts.is_empty() || !reasoning_content.is_empty() {
        let mut msg = Map::new();
        // `{ role }` — an absent `content.role` is `undefined` and drops out.
        if let Some(role) = role {
            msg.insert("role".into(), role);
        }
        if !text_parts.is_empty() {
            msg.insert("content".into(), collapse(&text_parts));
        }
        if !reasoning_content.is_empty() {
            msg.insert("reasoning_content".into(), Value::String(reasoning_content));
        }
        return Some(Value::Object(msg));
    }

    None
}

/// `collapseTextParts(parts)` with the source's default `opts` (no
/// `preserveCacheControl`).
fn collapse(parts: &[Value]) -> Value {
    match collapse_text_parts(&Value::Array(parts.to_vec()), None) {
        CollapsedParts::Text(Some(value)) => value,
        // `parts[0].text` was `undefined`: the key drops out of the payload, but
        // `collapseTextParts` only collapses a part that has `type: "text"`, and
        // every part built here carries a `text` key, so this is unreachable in
        // practice. `null` is the closest serialisable stand-in.
        CollapsedParts::Text(None) => Value::Null,
        CollapsedParts::Unchanged => Value::Array(parts.to_vec()),
    }
}

/// `` `${value}` `` for an operand that may be missing.
///
/// A template literal stringifies whatever it gets: an absent key is
/// `"undefined"`, an explicit `null` is `"null"`.
fn template_string(value: Option<&Value>) -> String {
    match value {
        Some(value) => js_number_core::js_string(value),
        None => "undefined".to_string(),
    }
}

/// `encodeDataUri(mimeType, data)` where either operand may be missing.
fn encode_data_uri_js(mime_type: Option<&Value>, data: Option<&Value>) -> String {
    schema_translator::concerns::image::encode_data_uri(
        &template_string(mime_type),
        &template_string(data),
    )
}

/// `extractText(instruction)`.
fn extract_text(instruction: &Value) -> String {
    if let Some(text) = instruction.as_str() {
        return text.to_string();
    }
    if let Some(Value::Array(parts)) = instruction.get("parts").filter(|v| js_truthy(v)) {
        return parts
            .iter()
            .map(|part| {
                // `p.text || ""` — a falsy `text` becomes the empty string.
                match part.get("text").filter(|v| js_truthy(v)) {
                    Some(text) => js_number_core::js_string(text),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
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
        antigravity_to_openai_request(&json!("m"), &body, Some(&json!(true)))
    }

    #[test]
    fn key_order_and_stream_are_the_sources() {
        let out = convert(json!({
            "request": {
                "generationConfig": {
                    "maxOutputTokens": 100,
                    "temperature": 0.5,
                    "topP": 1,
                    "topK": 3,
                    "thinkingConfig": {"thinkingBudget": 4096},
                },
                "systemInstruction": {"parts": [{"text": "s"}]},
                "contents": [{"role": "user", "parts": [{"text": "q"}]}],
                "tools": [{"functionDeclarations": [{"name": "f"}]}],
            },
        }));
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "model",
                "messages",
                "stream",
                "max_tokens",
                "temperature",
                "top_p",
                "top_k",
                "reasoning_effort",
                "tools"
            ]
        );
        assert_eq!(out["reasoning_effort"], json!("medium"));
    }

    #[test]
    fn request_falls_back_to_body_on_falsy_values() {
        for body in [
            json!({"request": null, "contents": [{"role": "user", "parts": [{"text": "x"}]}]}),
            json!({"request": 0, "contents": [{"role": "user", "parts": [{"text": "x"}]}]}),
            json!({"request": "", "contents": [{"role": "user", "parts": [{"text": "x"}]}]}),
        ] {
            let out = convert(body);
            assert_eq!(out["messages"][0]["content"], json!("x"));
        }
    }

    #[test]
    fn one_part_can_yield_text_and_a_call() {
        // No `continue` between the branches: both land.
        let out = convert(json!({
            "request": {"contents": [{"role": "model", "parts": [
                {"text": "and call", "functionCall": {"id": "c1", "name": "f", "args": {}}},
            ]}]},
        }));
        let message = &out["messages"][0];
        assert_eq!(message["content"], json!("and call"));
        assert_eq!(message["tool_calls"][0]["id"], json!("c1"));
    }

    #[test]
    fn thinking_branches_skip_the_rest_of_the_part() {
        let out = convert(json!({
            "request": {"contents": [{"role": "model", "parts": [
                {"thought": true, "text": "hidden", "functionCall": {"name": "f"}},
                {"thoughtSignature": "sig", "text": "shown", "functionCall": {"name": "g"}},
            ]}]},
        }));
        let message = &out["messages"][0];
        assert_eq!(message["reasoning_content"], json!("hidden"));
        assert_eq!(message["content"], json!("shown"));
        // Neither branch reached the functionCall code.
        assert!(message.get("tool_calls").is_none());
    }

    #[test]
    fn a_thought_flag_that_is_not_the_boolean_true_is_not_thinking() {
        let out = convert(json!({
            "request": {"contents": [{"role": "model", "parts": [
                {"thought": 1, "text": "plain"},
            ]}]},
        }));
        assert_eq!(out["messages"][0]["content"], json!("plain"));
        assert!(out["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn missing_function_names_fall_back_to_call_undefined() {
        let out = convert(json!({
            "request": {"contents": [
                {"role": "model", "parts": [{"functionCall": {}}]},
                {"role": "user", "parts": [{"functionResponse": {}}]},
            ]},
        }));
        let call = &out["messages"][0]["tool_calls"][0];
        assert_eq!(call["id"], json!("call_undefined"));
        // An absent `name` drops out of the payload entirely.
        assert!(call["function"].get("name").is_none());
        assert_eq!(out["messages"][1]["tool_call_id"], json!("call_undefined"));
    }

    #[test]
    fn tool_results_come_first_and_carry_the_assistant_tail() {
        let out = convert(json!({
            "request": {"contents": [{"role": "user", "parts": [
                {"functionResponse": {"id": "a", "name": "f", "response": {"result": 1}}},
                {"text": "after", "functionCall": {"id": "b", "name": "g"}},
            ]}]},
        }));
        // One tool result plus one assistant message (the call and text share
        // the `after` part).
        let messages = out["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], json!("tool"));
        assert_eq!(messages[0]["content"], json!("1"));
        assert_eq!(messages[1]["role"], json!("assistant"));
        assert_eq!(messages[1]["content"], json!("after"));
        assert_eq!(messages[1]["tool_calls"][0]["id"], json!("b"));
    }

    #[test]
    fn schema_types_lowercase_and_enum_descriptions_vanish() {
        let out = convert(json!({
            "request": {"tools": [{"functionDeclarations": [
                {"name": "f", "parameters": {
                    "type": "OBJECT",
                    "enumDescriptions": ["drop"],
                    "properties": {
                        "a": {"type": "STRING", "enumDescriptions": ["x"]},
                        "b": {"type": "object", "items": {"type": "BOOLEAN", "enumDescriptions": ["y"]}},
                    },
                }},
            ]}]},
        }));
        assert_eq!(
            out["tools"][0]["function"]["parameters"],
            json!({
                "type": "object",
                "properties": {
                    "a": {"type": "string"},
                    "b": {"type": "object", "items": {"type": "boolean"}},
                },
            })
        );
    }

    #[test]
    fn a_missing_or_null_schema_becomes_the_open_object() {
        // An **empty object** is truthy in JS, so `{}` passes through as-is —
        // only a missing or `null` schema hits the fallback.
        let out = convert(json!({
            "request": {"tools": [{"functionDeclarations": [
                {"name": "a"},
                {"name": "b", "parameters": null},
            ]}]},
        }));
        for index in 0..2 {
            assert_eq!(
                out["tools"][index]["function"]["parameters"],
                json!({"type": "object", "properties": {}})
            );
        }
        // `description || ""`
        assert_eq!(out["tools"][0]["function"]["description"], json!(""));

        let empty = convert(json!({
            "request": {"tools": [{"functionDeclarations": [{"name": "c", "parameters": {}}]}]},
        }));
        assert_eq!(empty["tools"][0]["function"]["parameters"], json!({}));
    }

    #[test]
    fn null_generation_config_fields_are_kept_but_zero_budget_is_dropped() {
        let out = convert(json!({
            "request": {"generationConfig": {
                "temperature": null,
                "topP": null,
                "topK": 0,
                "thinkingConfig": {"thinkingBudget": 0},
            }},
        }));
        assert_eq!(out["temperature"], Value::Null);
        assert_eq!(out["top_p"], Value::Null);
        assert_eq!(out["top_k"], json!(0));
        assert!(out.get("reasoning_effort").is_none());
        assert!(out.get("max_tokens").is_none());
    }

    #[test]
    fn max_output_tokens_runs_through_the_tools_floor() {
        // A non-empty `req.tools` lifts 1000 to the 32000 minimum.
        let with_tools = convert(json!({
            "request": {
                "generationConfig": {"maxOutputTokens": 1000},
                "tools": [{"functionDeclarations": [{"name": "f"}]}],
            },
        }));
        assert_eq!(with_tools["max_tokens"], json!(32000));

        let without = convert(json!({
            "request": {"generationConfig": {"maxOutputTokens": 1000}},
        }));
        assert_eq!(without["max_tokens"], json!(1000));
    }

    #[test]
    fn inline_data_images_encode_and_missing_operands_read_undefined() {
        let out = convert(json!({
            "request": {"contents": [{"role": "user", "parts": [
                {"inlineData": {"mimeType": "image/png", "data": "QUJD"}},
                {"inlineData": {"data": "X"}},
            ]}]},
        }));
        let blocks = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(
            blocks[0]["image_url"]["url"],
            json!("data:image/png;base64,QUJD")
        );
        assert_eq!(
            blocks[1]["image_url"]["url"],
            json!("data:undefined;base64,X")
        );
    }

    #[test]
    fn system_instruction_accepts_a_string_and_joins_parts() {
        let as_string = convert(json!({"request": {"systemInstruction": "plain"}}));
        assert_eq!(
            as_string["messages"][0],
            json!({"role": "system", "content": "plain"})
        );

        let parts = convert(json!({
            "request": {"systemInstruction": {"parts": [{"text": "a"}, {"noText": 1}, {"text": ""}, {"text": 5}]}},
        }));
        assert_eq!(parts["messages"][0]["content"], json!("a5"));

        // A system instruction with no usable text adds no message.
        let empty = convert(json!({"request": {"systemInstruction": {"parts": []}}}));
        assert_eq!(empty["messages"], json!([]));
    }

    #[test]
    fn a_role_is_only_written_when_the_content_has_one() {
        let out = convert(json!({
            "request": {"contents": [
                {"parts": [{"text": "no role"}]},
                {"role": "custom", "parts": [{"text": "kept"}]},
            ]},
        }));
        let messages = out["messages"].as_array().unwrap();
        assert!(messages[0].get("role").is_none());
        assert_eq!(messages[1]["role"], json!("custom"));
    }

    #[test]
    fn empty_or_non_array_parts_produce_no_message() {
        let out = convert(json!({
            "request": {"contents": [
                {"role": "user", "parts": []},
                {"role": "user", "parts": "nope"},
                {"role": "user"},
                {"role": "user", "parts": [{"text": ""}]},
            ]},
        }));
        assert_eq!(out["messages"], json!([]));
    }
}
