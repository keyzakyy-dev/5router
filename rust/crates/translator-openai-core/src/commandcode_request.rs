//! Port of `open-sse/translator/request/openai-to-commandcode.js` (ADR-074).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToCommandCodeRequest(model, body, stream, credentials)` | [`openai_to_command_code_request`] |
//! | `toCommandCodeSessionUuid(sessionId)` (`shared/commandCodeHeaders.js`) | [`to_command_code_session_uuid`] |
//!
//! # Injected environment
//!
//! Three values are process state in the source and are therefore parameters
//! here (ADR-008 rule 5):
//!
//! | JS | parameter |
//! |---|---|
//! | `process.cwd()` as `COMMAND_CODE_WORKING_DIR` | `working_dir` |
//! | `process.platform` | `platform` |
//! | `new Date().toISOString().slice(0, 10)` | `date` |
//! | `randomUUID()` inside `toCommandCodeSessionUuid` | `uuid` |
//!
//! # Two different "safe parse" helpers
//!
//! `commandcode` has its own `safeParseJson`, not the translator concern's
//! `safeParseJSON`: it trims, wraps a scalar result as `{value}`, and reports a
//! parse error as `{raw}`. It is ported separately below.

use js_number_core::{js_json_stringify, js_string};
use schema_translator::blocks::{
    CLAUDE_BLOCK_IMAGE, COMMANDCODE_BLOCK_TOOL_CALL, COMMANDCODE_BLOCK_TOOL_RESULT,
    OPENAI_BLOCK_FUNCTION, OPENAI_BLOCK_IMAGE, OPENAI_BLOCK_IMAGE_URL, OPENAI_BLOCK_TEXT,
};
use schema_translator::concerns::image::{encode_data_uri, parse_data_uri};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

/// `COMMAND_CODE_MAX_TOKENS`.
pub const COMMAND_CODE_MAX_TOKENS: i64 = 64000;

/// `toCommandCodeSessionUuid(sessionId)` — a deterministic UUID-shaped id, so a
/// stable session keeps the format upstream accepts.
///
/// `uuid` stands in for `randomUUID()` on the falsy-session path.
pub fn to_command_code_session_uuid(session_id: Option<&Value>, uuid: &str) -> String {
    let session = match session_id.filter(|v| js_truthy(v)) {
        None => return uuid.to_string(),
        Some(value) => js_string(value),
    };
    let digest = Sha256::digest(session.as_bytes());
    let h = hex::encode(digest);

    // `((parseInt(h[16], 16) & 0x3) | 0x8).toString(16)` — one nibble, 8..b.
    let nibble = u8::from_str_radix(&h[16..17], 16).unwrap_or(0);
    let variant = format!("{:x}", (nibble & 0x3) | 0x8);

    // `h[12]` is dropped and replaced by the literal `4`.
    format!(
        "{}-{}-4{}-{}{}-{}",
        &h[0..8],
        &h[8..12],
        &h[13..16],
        variant,
        &h[17..20],
        &h[20..32]
    )
}

/// `flattenText(content)`.
fn flatten_text(content: Option<&Value>) -> String {
    match content {
        // `content == null` covers both `undefined` and `null`.
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| match p {
                Value::String(s) => Some(s.clone()),
                Value::Object(map) => map.get("text").and_then(Value::as_str).map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => js_string(other),
    }
}

/// `toNativeImageBlock(part)`.
fn to_native_image_block(part: &Value) -> Option<Value> {
    let kind = part.get("type").and_then(Value::as_str);

    if kind == Some(OPENAI_BLOCK_IMAGE_URL) {
        let url = match part.get("image_url") {
            Some(Value::String(url)) => Some(url.clone()),
            Some(other) => other.get("url").and_then(Value::as_str).map(str::to_string),
            None => None,
        };
        let (mime_type, base64) = parse_data_uri(url.as_deref())?;
        return Some(json!({
            "type": OPENAI_BLOCK_IMAGE,
            "image": encode_data_uri(&mime_type, &base64),
            "mimeType": mime_type,
            "mediaType": mime_type,
        }));
    }

    if kind == Some(OPENAI_BLOCK_IMAGE) || kind == Some(CLAUDE_BLOCK_IMAGE) {
        if let Some(image) = part.get("image").and_then(Value::as_str) {
            if image.starts_with("data:") {
                let parsed = parse_data_uri(Some(image));
                // `part.mimeType || parsed?.mimeType || "image/png"`
                let mime = part
                    .get("mimeType")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .or_else(|| parsed.map(|(m, _)| Value::String(m)))
                    .unwrap_or_else(|| json!("image/png"));
                return Some(json!({
                    "type": OPENAI_BLOCK_IMAGE,
                    "image": part.get("image").cloned().unwrap_or(Value::Null),
                    "mimeType": mime,
                    "mediaType": mime,
                }));
            }
        }
        let source = part.get("source");
        let is_base64 =
            source.and_then(|s| s.get("type")).and_then(Value::as_str) == Some("base64");
        if is_base64 {
            if let Some(data) = source.and_then(|s| s.get("data")).and_then(Value::as_str) {
                let mime = source
                    .and_then(|s| s.get("media_type"))
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!("image/png"));
                return Some(json!({
                    "type": OPENAI_BLOCK_IMAGE,
                    "image": encode_data_uri(&js_string(&mime), data),
                    "mimeType": mime,
                    "mediaType": mime,
                }));
            }
        }
    }

    None
}

/// `toContentBlocks(content)` — never returns an empty array: CommandCode
/// requires at least one block.
fn to_content_blocks(content: Option<&Value>) -> Vec<Value> {
    let empty_text = || vec![json!({"type": OPENAI_BLOCK_TEXT, "text": ""})];

    match content {
        // `content == null` covers both `undefined` and `null`.
        None | Some(Value::Null) => empty_text(),
        Some(Value::String(text)) => vec![json!({"type": OPENAI_BLOCK_TEXT, "text": text})],
        Some(Value::Array(parts)) => {
            let mut blocks: Vec<Value> = Vec::new();
            for part in parts {
                match part {
                    Value::String(text) => {
                        blocks.push(json!({"type": OPENAI_BLOCK_TEXT, "text": text}))
                    }
                    Value::Object(map) => {
                        let is_text =
                            map.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT);
                        let text = map.get("text").and_then(Value::as_str);
                        if is_text && text.is_some() {
                            blocks.push(json!({
                                "type": OPENAI_BLOCK_TEXT,
                                "text": text.unwrap_or_default(),
                            }));
                        } else if let Some(image) = to_native_image_block(part) {
                            blocks.push(image);
                        } else if let Some(text) = text {
                            blocks.push(json!({"type": OPENAI_BLOCK_TEXT, "text": text}));
                        }
                    }
                    _ => {}
                }
            }
            if blocks.is_empty() {
                empty_text()
            } else {
                blocks
            }
        }
        Some(other) => vec![json!({"type": OPENAI_BLOCK_TEXT, "text": js_string(other)})],
    }
}

/// `safeParseJson(s)` — the CommandCode variant, not the translator concern's.
///
/// `null`/absent and a blank string are `{}`; a non-string passes through; a
/// parsed object or array is returned as-is; any other parsed scalar becomes
/// `{value}`; a parse error becomes `{raw}` with the **untrimmed** input.
fn safe_parse_json(input: Option<&Value>) -> Value {
    let Some(input) = input else {
        return json!({});
    };
    let Some(text) = input.as_str() else {
        return input.clone();
    };
    if text.trim().is_empty() {
        return json!({});
    }
    match serde_json::from_str::<Value>(text.trim()) {
        Ok(parsed @ (Value::Object(_) | Value::Array(_))) => parsed,
        Ok(scalar) => json!({"value": scalar}),
        Err(_) => json!({"raw": text}),
    }
}

/// `convertMessages(messages)` — `{messages, system}`.
fn convert_messages(messages: &[Value]) -> (Vec<Value>, String) {
    let mut out: Vec<Value> = Vec::new();
    let mut system_texts: Vec<String> = Vec::new();

    // `toolCallIdToName` — built across every assistant turn, because a
    // `role:"tool"` reply normally omits the name and CommandCode rejects an
    // empty `toolName`.
    let mut tool_call_id_to_name: Vec<(String, Value)> = Vec::new();
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some(ROLE_ASSISTANT) {
            continue;
        }
        let Some(Value::Array(calls)) = message.get("tool_calls") else {
            continue;
        };
        for call in calls {
            let name = call
                .get("function")
                .and_then(|f| f.get("name"))
                .filter(|v| js_truthy(v))
                .or_else(|| call.get("name").filter(|v| js_truthy(v)));
            let Some(id) = call.get("id").filter(|v| js_truthy(v)) else {
                continue;
            };
            let Some(name) = name else {
                continue;
            };
            let key = js_string(id);
            match tool_call_id_to_name.iter_mut().find(|(k, _)| *k == key) {
                Some(slot) => slot.1 = name.clone(),
                None => tool_call_id_to_name.push((key, name.clone())),
            }
        }
    }

    for message in messages {
        if !js_truthy(message) {
            continue;
        }
        let role = message.get("role").and_then(Value::as_str);

        if role == Some(ROLE_SYSTEM) {
            let text = flatten_text(message.get("content"));
            if !text.is_empty() {
                system_texts.push(text);
            }
            continue;
        }

        if role == Some(ROLE_TOOL) {
            let content = message.get("content");
            let value = match content {
                Some(Value::String(s)) => s.clone(),
                other => flatten_text(other),
            };
            let is_error = message.get("is_error").is_some_and(js_truthy)
                || message.get("status").and_then(Value::as_str) == Some("error");
            let tool_name = message
                .get("name")
                .filter(|v| js_truthy(v))
                .cloned()
                .or_else(|| {
                    message
                        .get("tool_call_id")
                        .filter(|v| js_truthy(v))
                        .and_then(|id| {
                            let key = js_string(id);
                            tool_call_id_to_name
                                .iter()
                                .find(|(k, _)| *k == key)
                                .map(|(_, name)| name.clone())
                        })
                })
                .unwrap_or_else(|| json!("unknown"));
            out.push(json!({
                "role": ROLE_TOOL,
                "content": [{
                    "type": COMMANDCODE_BLOCK_TOOL_RESULT,
                    "toolCallId": match message.get("tool_call_id") {
                        Some(id) => id.clone(),
                        None => json!(""),
                    },
                    "toolName": tool_name,
                    "output": {
                        "type": if is_error { "error-text" } else { "text" },
                        "value": value,
                    },
                }],
            }));
            continue;
        }

        if role == Some(ROLE_ASSISTANT) {
            let mut blocks: Vec<Value> = Vec::new();
            let reasoning = message
                .get("reasoning_content")
                .filter(|v| js_truthy(v))
                .or_else(|| message.get("thought").filter(|v| js_truthy(v)))
                .or_else(|| message.get("reasoning").filter(|v| js_truthy(v)));
            if let Some(Value::String(reasoning)) = reasoning {
                if !reasoning.trim().is_empty() {
                    blocks.push(json!({"type": "reasoning", "text": reasoning}));
                }
            }

            let text = flatten_text(message.get("content"));
            if !text.is_empty() {
                blocks.push(json!({"type": OPENAI_BLOCK_TEXT, "text": text}));
            }

            if let Some(Value::Array(calls)) = message.get("tool_calls") {
                for call in calls {
                    let function = call.get("function");
                    let name = function
                        .and_then(|f| f.get("name"))
                        .filter(|v| js_truthy(v))
                        .or_else(|| call.get("name").filter(|v| js_truthy(v)))
                        .cloned()
                        .unwrap_or_else(|| json!(""));
                    let arguments = function
                        .and_then(|f| f.get("arguments"))
                        .filter(|v| *v != &Value::Null)
                        .or_else(|| call.get("input").filter(|v| *v != &Value::Null));
                    blocks.push(json!({
                        "type": COMMANDCODE_BLOCK_TOOL_CALL,
                        "toolCallId": match call.get("id") {
                            Some(id) => id.clone(),
                            None => json!(""),
                        },
                        "toolName": name,
                        "input": safe_parse_json(arguments),
                    }));
                }
            }

            out.push(json!({
                "role": ROLE_ASSISTANT,
                "content": if blocks.is_empty() {
                    vec![json!({"type": OPENAI_BLOCK_TEXT, "text": ""})]
                } else {
                    blocks
                },
            }));
            continue;
        }

        out.push(json!({
            "role": ROLE_USER,
            "content": to_content_blocks(message.get("content")),
        }));
    }

    (out, system_texts.join("\n\n"))
}

/// One `{name, description, input_schema}` declaration.
///
/// An absent `name` or `description` is JS `undefined` and drops out of the
/// payload; an explicit `null` stays `null`.
fn declaration(name: Option<&Value>, description: Option<&Value>, schema: Value) -> Value {
    let mut out = Map::new();
    if let Some(name) = name {
        out.insert("name".into(), name.clone());
    }
    if let Some(description) = description {
        out.insert("description".into(), description.clone());
    }
    out.insert("input_schema".into(), schema);
    Value::Object(out)
}

/// `convertTools(tools)` — `None` is the source's `undefined` (key absent).
fn convert_tools(tools: Option<&Value>) -> Option<Vec<Value>> {
    let tools = tools.and_then(Value::as_array)?;
    let mut out: Vec<Value> = Vec::new();
    for tool in tools {
        if !js_truthy(tool) {
            continue;
        }
        let kind = tool.get("type").and_then(Value::as_str);
        if kind == Some(OPENAI_BLOCK_FUNCTION) {
            if let Some(function) = tool.get("function").filter(|v| js_truthy(v)) {
                out.push(declaration(
                    function.get("name"),
                    function.get("description"),
                    function
                        .get("parameters")
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object"})),
                ));
                continue;
            }
        }
        let has_schema = tool.get("input_schema").is_some_and(js_truthy)
            || tool.get("parameters").is_some_and(js_truthy);
        if tool.get("name").is_some_and(js_truthy) && has_schema {
            let schema = tool
                .get("input_schema")
                .filter(|v| js_truthy(v))
                .or_else(|| tool.get("parameters"))
                .cloned()
                .unwrap_or(Value::Null);
            out.push(declaration(
                tool.get("name"),
                tool.get("description"),
                schema,
            ));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Process values the source reads as globals.
pub struct CommandCodeEnv<'a> {
    /// `COMMAND_CODE_WORKING_DIR` (`process.cwd()`).
    pub working_dir: &'a str,
    /// `process.platform`.
    pub platform: &'a str,
    /// `new Date().toISOString().slice(0, 10)`.
    pub date: &'a str,
    /// `randomUUID()` for the thread id when no client session is bound.
    pub uuid: &'a str,
}

/// `openaiToCommandCodeRequest(model, body, stream, credentials)`.
///
/// `client_session_id` is `credentials._clientSessionId`.
pub fn openai_to_command_code_request(
    model: &Value,
    body: &Value,
    stream: Option<&Value>,
    client_session_id: Option<&Value>,
    env: &CommandCodeEnv<'_>,
) -> Value {
    let messages = match body.get("messages") {
        Some(Value::Array(messages)) => messages.as_slice(),
        // `convertMessages(messages = [])` — a non-array `messages` is not
        // iterable in the source either (it throws); every caller passes an
        // array, so anything else is treated as empty here.
        _ => &[],
    };
    let (converted, system) = convert_messages(messages);

    let mut params = Map::new();
    params.insert("model".into(), model.clone());
    params.insert("messages".into(), Value::Array(converted));
    params.insert("stream".into(), json!(stream != Some(&json!(false))));
    params.insert(
        "max_tokens".into(),
        body.get("max_tokens")
            .filter(|v| *v != &Value::Null)
            .or_else(|| body.get("max_output_tokens").filter(|v| *v != &Value::Null))
            .cloned()
            .unwrap_or(json!(COMMAND_CODE_MAX_TOKENS)),
    );
    params.insert(
        "temperature".into(),
        body.get("temperature")
            .filter(|v| *v != &Value::Null)
            .cloned()
            .unwrap_or(json!(0.3)),
    );

    if !system.is_empty() {
        params.insert("system".into(), Value::String(system));
    }

    if let Some(tools) = convert_tools(body.get("tools")) {
        params.insert("tools".into(), Value::Array(tools));
    }

    if let Some(top_p) = body.get("top_p").filter(|v| *v != &Value::Null) {
        params.insert("top_p".into(), top_p.clone());
    }

    // `reasoning_effort ?? output_config?.effort ?? (typeof reasoning ===
    // "object" ? reasoning?.effort : null)`, then a string-only guard.
    let reasoning_effort = body
        .get("reasoning_effort")
        .filter(|v| *v != &Value::Null)
        .or_else(|| {
            body.get("output_config")
                .and_then(|c| c.get("effort"))
                .filter(|v| *v != &Value::Null)
        })
        .or_else(|| match body.get("reasoning") {
            // `typeof null === "object"`, so a `null` reasoning reaches
            // `null?.effort` → `undefined`.
            Some(Value::Object(reasoning)) => reasoning.get("effort"),
            _ => None,
        });
    if let Some(Value::String(effort)) = reasoning_effort {
        params.insert("reasoning_effort".into(), Value::String(effort.clone()));
    }

    let mut config = Map::new();
    config.insert("workingDir".into(), Value::String(env.working_dir.into()));
    config.insert("date".into(), Value::String(env.date.into()));
    config.insert("environment".into(), Value::String(env.platform.into()));
    config.insert("structure".into(), Value::Array(Vec::new()));
    config.insert("isGitRepo".into(), json!(false));
    config.insert("currentBranch".into(), json!(""));
    config.insert("mainBranch".into(), json!(""));
    config.insert("gitStatus".into(), json!(""));
    config.insert("recentCommits".into(), Value::Array(Vec::new()));

    let mut out = Map::new();
    out.insert(
        "threadId".into(),
        Value::String(to_command_code_session_uuid(client_session_id, env.uuid)),
    );
    out.insert("memory".into(), Value::Null);
    out.insert("taste".into(), Value::Null);
    out.insert("skills".into(), Value::Null);
    out.insert("permissionMode".into(), json!("standard"));
    out.insert("config".into(), Value::Object(config));
    out.insert("params".into(), Value::Object(params));
    Value::Object(out)
}

/// Kept for symmetry with the other translators' private helpers.
#[allow(dead_code)]
fn body_for_debug(body: &Value) -> String {
    js_json_stringify(body)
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

    fn env() -> CommandCodeEnv<'static> {
        CommandCodeEnv {
            working_dir: "/work",
            platform: "linux",
            date: "2026-11-26",
            uuid: "uuid-fallback",
        }
    }

    fn convert(body: Value) -> Value {
        openai_to_command_code_request(&json!("m"), &body, Some(&json!(true)), None, &env())
    }

    #[test]
    fn session_uuid_matches_the_source_shape() {
        // Measured with the live JS helper:
        //   node -e 'toCommandCodeSessionUuid("abc")'
        // → ba7816bf-8f01-4fea-8141-40de5dae2223
        assert_eq!(
            to_command_code_session_uuid(Some(&json!("abc")), "fallback"),
            "ba7816bf-8f01-4fea-8141-40de5dae2223"
        );
        // Falsy session ids take the uuid.
        for falsy in [json!(null), json!(""), json!(0)] {
            assert_eq!(
                to_command_code_session_uuid(Some(&falsy), "fallback"),
                "fallback"
            );
        }
        assert_eq!(to_command_code_session_uuid(None, "fallback"), "fallback");
    }

    #[test]
    fn static_envelope_fields_and_params_defaults() {
        let out = convert(json!({"messages": []}));
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "threadId",
                "memory",
                "taste",
                "skills",
                "permissionMode",
                "config",
                "params"
            ]
        );
        assert_eq!(out["memory"], Value::Null);
        assert_eq!(out["permissionMode"], json!("standard"));
        assert_eq!(
            out["config"],
            json!({
                "workingDir": "/work", "date": "2026-11-26", "environment": "linux",
                "structure": [], "isGitRepo": false, "currentBranch": "", "mainBranch": "",
                "gitStatus": "", "recentCommits": [],
            })
        );
        assert_eq!(
            out["params"],
            json!({"model": "m", "messages": [], "stream": true,
                "max_tokens": COMMAND_CODE_MAX_TOKENS, "temperature": 0.3})
        );
    }

    #[test]
    fn stream_false_is_the_only_false() {
        let body = json!({"messages": []});
        let off =
            openai_to_command_code_request(&json!("m"), &body, Some(&json!(false)), None, &env());
        assert_eq!(off["params"]["stream"], json!(false));
        let absent = openai_to_command_code_request(&json!("m"), &body, None, None, &env());
        assert_eq!(absent["params"]["stream"], json!(true));
    }

    #[test]
    fn system_turns_join_with_a_blank_line_and_are_not_in_messages() {
        let out = convert(json!({
            "messages": [
                {"role": "system", "content": "a"},
                {"role": "system", "content": [{"type": "text", "text": "b"}, "raw", {"type": "text", "text": 5}]},
                {"role": "system", "content": ""},
                {"role": "user", "content": "hi"},
            ],
        }));
        assert_eq!(out["params"]["system"], json!("a\n\nb\nraw"));
        assert_eq!(out["params"]["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn tool_reply_takes_the_name_from_an_earlier_call_and_marks_errors() {
        let out = convert(json!({
            "messages": [
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
                {"role": "tool", "tool_call_id": "unknown", "status": "error", "content": "boom"},
            ],
        }));
        let messages = out["params"]["messages"].as_array().unwrap();
        assert_eq!(
            messages[1]["content"][0],
            json!({"type": "tool-result", "toolCallId": "c1", "toolName": "f",
                "output": {"type": "text", "value": "ok"}})
        );
        // No earlier call for this id: the name is `unknown` and the output is
        // an error, taken from `status: "error"`.
        assert_eq!(
            messages[2]["content"][0],
            json!({"type": "tool-result", "toolCallId": "unknown", "toolName": "unknown",
                "output": {"type": "error-text", "value": "boom"}})
        );
    }

    #[test]
    fn assistant_blocks_keep_reasoning_text_and_calls_in_order() {
        let out = convert(json!({
            "messages": [
                {"role": "assistant", "reasoning_content": "  hm  ", "content": "answer", "tool_calls": [
                    {"id": "c1", "function": {"name": "f", "arguments": "  {\"a\":1}  "}},
                    {"id": "c2", "function": {"name": "g", "arguments": "5"}},
                    {"id": "c3", "function": {"name": "h", "arguments": "not json"}},
                    {"id": "c4", "function": {"name": "i"}},
                ]},
            ],
        }));
        let blocks = out["params"]["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks[0], json!({"type": "reasoning", "text": "  hm  "}));
        assert_eq!(blocks[1], json!({"type": "text", "text": "answer"}));
        assert_eq!(blocks[2]["input"], json!({"a": 1}));
        // A scalar parse is wrapped as `{value}`.
        assert_eq!(blocks[3]["input"], json!({"value": 5}));
        // A parse error keeps the raw string.
        assert_eq!(blocks[4]["input"], json!({"raw": "not json"}));
        // No arguments at all is `{}`.
        assert_eq!(blocks[5]["input"], json!({}));
    }

    #[test]
    fn tool_choices_include_a_precedence_order() {
        let effort = |body: Value| convert(body)["params"].get("reasoning_effort").cloned();
        assert_eq!(
            effort(json!({"messages": [], "reasoning_effort": "high"})),
            Some(json!("high"))
        );
        assert_eq!(
            effort(json!({"messages": [], "output_config": {"effort": "low"}})),
            Some(json!("low"))
        );
        assert_eq!(
            effort(json!({"messages": [], "reasoning": {"effort": "medium"}})),
            Some(json!("medium"))
        );
        // `output_config` wins over `reasoning`.
        assert_eq!(
            effort(
                json!({"messages": [], "output_config": {"effort": "low"}, "reasoning": {"effort": "medium"}})
            ),
            Some(json!("low"))
        );
        // A non-string effort is dropped.
        assert_eq!(effort(json!({"messages": [], "reasoning_effort": 5})), None);
        assert_eq!(effort(json!({"messages": []})), None);
    }

    #[test]
    fn tools_accept_both_shapes_and_drop_incomplete_ones() {
        let out = convert(json!({
            "messages": [],
            "tools": [
                {"type": "function", "function": {"name": "a", "description": "d", "parameters": {"type": "object"}}},
                {"type": "function", "function": {"name": "b"}},
                {"name": "c", "input_schema": {"type": "object"}},
                {"name": "d", "parameters": {"type": "object"}},
                {"name": "e"},
                null,
            ],
        }));
        // A missing `description` is `undefined` in the source, so the key is
        // dropped rather than written as `null` (the crosscheck caught this).
        assert_eq!(
            out["params"]["tools"],
            json!([
                {"name": "a", "description": "d", "input_schema": {"type": "object"}},
                {"name": "b", "input_schema": {"type": "object"}},
                {"name": "c", "input_schema": {"type": "object"}},
                {"name": "d", "input_schema": {"type": "object"}},
            ])
        );

        // An empty list leaves the key off entirely.
        assert!(convert(json!({"messages": [], "tools": []}))
            .get("params")
            .is_some());
        assert!(convert(json!({"messages": [], "tools": []}))["params"]
            .get("tools")
            .is_none());
    }

    #[test]
    fn images_convert_to_native_blocks_and_text_is_never_empty() {
        let out = convert(json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "see"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                    {"type": "image_url", "image_url": "data:image/webp;base64,QQ=="},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QQ=="}},
                    {"type": "image", "image": "data:image/gif;base64,QQ==", "mimeType": "image/gif"},
                    {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                    "plain string",
                    {"type": "unknown", "text": "fallback text"},
                    {"type": "unknown"},
                ]},
                {"role": "user", "content": null},
                {"role": "user", "content": []},
            ],
        }));
        let messages = out["params"]["messages"].as_array().unwrap();

        let blocks = messages[0]["content"].as_array().unwrap();
        assert_eq!(blocks[0], json!({"type": "text", "text": "see"}));
        assert_eq!(
            blocks[1],
            json!({"type": "image", "image": "data:image/png;base64,QUJD",
                "mimeType": "image/png", "mediaType": "image/png"})
        );
        assert_eq!(blocks[2]["mimeType"], json!("image/webp"));
        assert_eq!(blocks[3]["mimeType"], json!("image/jpeg"));
        assert_eq!(blocks[4]["mimeType"], json!("image/gif"));
        // A remote URL is not a data URI, so it is dropped.
        assert_eq!(blocks.len(), 7);
        assert_eq!(blocks[6], json!({"type": "text", "text": "fallback text"}));

        assert_eq!(
            messages[1]["content"],
            json!([{"type": "text", "text": ""}])
        );
        assert_eq!(
            messages[2]["content"],
            json!([{"type": "text", "text": ""}])
        );
    }

    #[test]
    fn max_tokens_falls_back_through_max_output_tokens() {
        let of = |body: Value| convert(body)["params"]["max_tokens"].clone();
        assert_eq!(of(json!({"messages": [], "max_tokens": 0})), json!(0));
        assert_eq!(
            of(json!({"messages": [], "max_tokens": null, "max_output_tokens": 7})),
            json!(7)
        );
        assert_eq!(
            of(json!({"messages": [], "temperature": null})),
            json!(COMMAND_CODE_MAX_TOKENS)
        );
        assert_eq!(
            convert(json!({"messages": [], "temperature": null}))["params"]["temperature"],
            json!(0.3)
        );
        assert_eq!(
            convert(json!({"messages": [], "top_p": 0.5}))["params"]["top_p"],
            json!(0.5)
        );
        assert!(convert(json!({"messages": [], "top_p": null}))["params"]
            .get("top_p")
            .is_none());
    }
}
