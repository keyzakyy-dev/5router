//! Port of `open-sse/executors/codex.js`'s request half (ADR-133).
//!
//! Codex speaks the OpenAI **Responses** dialect and rejects anything outside a
//! fixed allowlist. `transformRequest` is where all of that lives: input
//! normalization, system→developer, stored-item stripping, tool flattening, the
//! Responses-Lite input prefix, effort mapping, and the final allowlist filter.
//!
//! | JS | Rust |
//! |---|---|
//! | `transformRequest` | [`transform_request`] |
//! | `normalizeResponsesInput` | [`normalize_responses_input`] |
//! | `convertSystemToDeveloperRole` | [`convert_system_to_developer_role`] |
//! | `stripStoredItemReferences` | [`strip_stored_item_references`] |
//! | `normalizeCodexTools` | [`normalize_codex_tools`] |
//! | `normalizeReasoningEffort` | [`normalize_reasoning_effort`] |
//! | `isCodexResponsesLiteModel` | [`is_responses_lite_model`] |
//! | `resolveCacheSessionId` | [`cache_session_id`] |
//! | `parseError` (429 `usage_limit_reached`) | [`parse_error`] |
//! | SSE transient-error patterns | [`peek_sse_transient`] |
//!
//! # Why the allowlist is last
//!
//! Reordering it earlier would let a later step reintroduce a field Codex
//! rejects (`routing_unsupported`). The source applies it at the very end and so
//! does this port.
//!
//! # Input is never mutated in place
//!
//! The source mutates `body`; here [`transform_request`] takes the body and
//! returns a new one. Callers must not keep using the input value.

use serde_json::{json, Map, Value};

use config_core::instructions::CODEX_DEFAULT_INSTRUCTIONS;

/// Fields the Codex Responses API accepts. Anything else is stripped.
const RESPONSES_API_ALLOWLIST: [&str; 14] = [
    "model",
    "input",
    "instructions",
    "tools",
    "tool_choice",
    "stream",
    "store",
    "reasoning",
    "service_tier",
    "include",
    "prompt_cache_key",
    "client_metadata",
    "text",
    "parallel_tool_calls",
];

/// Hosted tool types Codex executes server-side.
const HOSTED_TOOL_TYPES: [&str; 10] = [
    "image_generation",
    "web_search",
    "web_search_preview",
    "file_search",
    "computer",
    "computer_use_preview",
    "code_interpreter",
    "mcp",
    "local_shell",
    "tool_search",
];

/// Responses-native freeform tools pass through intact.
const PASSTHROUGH_TOOL_TYPES: [&str; 1] = ["custom"];

/// Effort suffixes a Codex model id may carry.
const EFFORT_LEVELS: [&str; 6] = ["none", "minimal", "low", "medium", "high", "xhigh"];

/// `CODEX_SSE_RETRY_PATTERNS` — same-account retry.
pub const SSE_RETRY_PATTERNS: [&str; 2] = ["server_is_overloaded", "service_unavailable_error"];
/// `CODEX_SSE_ACCOUNT_FALLBACK_PATTERNS` — rotate accounts instead.
pub const SSE_ACCOUNT_FALLBACK_PATTERNS: [&str; 2] =
    ["selected model is at capacity", "model_at_capacity"];
/// `CODEX_SSE_USER_OUTPUT_PATTERNS` — real output; stop peeking.
pub const SSE_USER_OUTPUT_PATTERNS: [&str; 4] = [
    "event: response.output_text.delta",
    "event: response.function_call_arguments.delta",
    "\"type\":\"response.output_text.delta\"",
    "\"type\":\"response.function_call_arguments.delta\"",
];
/// `CODEX_SSE_PEEK_BYTES`.
pub const SSE_PEEK_BYTES: usize = 256 * 1024;
/// `CODEX_MODEL_CAPACITY_MESSAGE`.
pub const MODEL_CAPACITY_MESSAGE: &str =
    "Selected model is at capacity. Please try a different model.";

/// `isCodexResponsesLiteModel(model)` — a model whose `responsesLite` flag is
/// true in `cx`'s table. A trailing `(…)` qualifier is dropped first.
pub fn is_responses_lite_model(model: &str) -> bool {
    let base = strip_trailing_paren_qualifier(model);
    provider_models_core::provider_models("cx")
        .as_array()
        .map(|entries| {
            entries.iter().any(|e| {
                e.get("id").and_then(Value::as_str) == Some(base.as_str())
                    && e.get("responsesLite").and_then(Value::as_bool) == Some(true)
            })
        })
        .unwrap_or(false)
}

/// `/\([^()]+\)\s*$/` applied to the end of the string.
fn strip_trailing_paren_qualifier(model: &str) -> String {
    let trimmed = model.trim_end();
    if !trimmed.ends_with(')') {
        return trimmed.to_string();
    }
    let Some(open) = trimmed.rfind('(') else {
        return trimmed.to_string();
    };
    let inner = &trimmed[open + 1..trimmed.len() - 1];
    if inner.is_empty() || inner.contains(['(', ')']) {
        return trimmed.to_string();
    }
    trimmed[..open].trim_end().to_string()
}

/// `normalizeResponsesInput(input)` — `None` is the source's `null`.
pub fn normalize_responses_input(input: Option<&Value>) -> Option<Value> {
    match input {
        Some(Value::String(s)) => {
            let text = if s.trim().is_empty() {
                "..."
            } else {
                s.as_str()
            };
            Some(json!([{
                "type": "message",
                "role": "user",
                "content": [{"type": "input_text", "text": text}]
            }]))
        }
        Some(Value::Array(items)) if items.is_empty() => Some(json!([{
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": "..."}]
        }])),
        Some(Value::Array(_)) => input.cloned(),
        _ => None,
    }
}

/// `convertSystemToDeveloperRole(body)` — keeps system prompts in the cacheable
/// prefix.
pub fn convert_system_to_developer_role(input: &mut Value) {
    let Some(items) = input.as_array_mut() else {
        return;
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        if obj.get("role").and_then(Value::as_str) == Some("system")
            && obj
                .get("type")
                .map(|t| matches!(t.as_str(), None | Some("message")))
                .unwrap_or(true)
        {
            obj.insert("role".into(), json!("developer"));
        }
    }
}

/// `/^(rs|fc|resp|msg)_/`.
fn is_server_id(text: &str) -> bool {
    ["rs_", "fc_", "resp_", "msg_"]
        .iter()
        .any(|p| text.starts_with(p))
}

/// `stripStoredItemReferences(body, preserveLitePrefix)`.
pub fn strip_stored_item_references(input: &mut Value, preserve_lite_prefix: bool) {
    let Some(items) = input.as_array_mut() else {
        return;
    };
    items.retain_mut(|item| {
        if let Some(text) = item.as_str() {
            return !is_server_id(text);
        }
        if let Some(obj) = item.as_object_mut() {
            if obj.get("type").and_then(Value::as_str) == Some("item_reference") {
                return false;
            }
            let id = obj.get("id").and_then(Value::as_str).unwrap_or("");
            if is_server_id(id) {
                let keep = preserve_lite_prefix
                    && obj.get("role").and_then(Value::as_str) == Some("developer")
                    && id.starts_with("msg_");
                if !keep {
                    obj.remove("id");
                }
            }
        }
        true
    });
}

/// `normalizeCodexTools(body)` — flattens the chat-completions tool shape into
/// the Responses flat shape, drops unsupported types, and removes a
/// `tool_choice` naming a tool that no longer exists.
pub fn normalize_codex_tools(tools: &mut Value, tool_choice: Option<&mut Value>) -> usize {
    let Some(list) = tools.as_array_mut() else {
        return 0;
    };
    let mut valid_names: Vec<String> = Vec::new();
    let mut removed_patterns = 0usize;

    list.retain_mut(|tool| {
        let Some(obj) = tool.as_object_mut() else {
            return false;
        };
        let ty = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if ty == "namespace" {
            if let Some(sub) = obj.get_mut("tools").and_then(Value::as_array_mut) {
                for st in sub.iter_mut() {
                    let name = st
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().chars().take(128).collect::<String>())
                        .unwrap_or_default();
                    if !name.is_empty() {
                        valid_names.push(name);
                    }
                    if let Some(params) = st.get_mut("parameters").filter(|p| p.is_object()) {
                        let (stripped, removed) =
                            utils_core::codex_tool_schema::strip_codex_unsupported_patterns(params);
                        *params = stripped;
                        removed_patterns += removed;
                    }
                }
            }
            return true;
        }

        if ty != "function" {
            if PASSTHROUGH_TOOL_TYPES.contains(&ty.as_str()) {
                return true;
            }
            if ty.is_empty() || obj.contains_key("function") || obj.get("name").is_some() {
                return false;
            }
            return HOSTED_TOOL_TYPES.contains(&ty.as_str());
        }

        let fn_obj = obj.get("function").filter(|f| f.is_object()).cloned();
        let raw_name = obj
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| {
                fn_obj
                    .as_ref()
                    .and_then(|f| f.get("name"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .to_string();
        let name = raw_name.trim().to_string();
        if name.is_empty() {
            return false;
        }
        let description = obj
            .get("description")
            .and_then(Value::as_str)
            .or_else(|| {
                fn_obj
                    .as_ref()
                    .and_then(|f| f.get("description"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("")
            .to_string();
        let parameters = obj
            .get("parameters")
            .filter(|p| p.is_object())
            .cloned()
            .or_else(|| {
                fn_obj
                    .as_ref()
                    .and_then(|f| f.get("parameters"))
                    .filter(|p| p.is_object())
                    .cloned()
            })
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        let strict = obj.get("strict").and_then(Value::as_bool).or_else(|| {
            fn_obj
                .as_ref()
                .and_then(|f| f.get("strict"))
                .and_then(Value::as_bool)
        });

        obj.clear();
        obj.insert("type".into(), json!("function"));
        obj.insert(
            "name".into(),
            json!(name.chars().take(128).collect::<String>()),
        );
        if !description.is_empty() {
            obj.insert("description".into(), json!(description));
        }
        let (stripped, removed) =
            utils_core::codex_tool_schema::strip_codex_unsupported_patterns(&parameters);
        obj.insert("parameters".into(), stripped);
        removed_patterns += removed;
        if let Some(strict) = strict {
            obj.insert("strict".into(), json!(strict));
        }
        valid_names.push(name);
        true
    });

    if let Some(choice) = tool_choice {
        if choice.get("type").and_then(Value::as_str) == Some("function") {
            let name = choice
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() || !valid_names.contains(&name) {
                *choice = Value::Null;
            }
        }
    }

    removed_patterns
}

/// `normalizeReasoningEffort(model, value)`.
pub fn normalize_reasoning_effort(model: &str, value: &str) -> String {
    let levels = capabilities_core::get_thinking_levels(Some("codex"), model).unwrap_or_default();
    if levels.iter().any(|l| l == value) {
        return value.to_string();
    }
    if is_responses_lite_model(model) && (value == "none" || value == "minimal") {
        return "low".to_string();
    }
    if value == "ultra" && levels.iter().any(|l| l == "max") {
        return "max".to_string();
    }
    if value == "max" || value == "ultra" {
        return "xhigh".to_string();
    }
    value.to_string()
}

/// A small struct so callers can pass the session id around with the rest.
#[derive(Debug, Clone, Default)]
pub struct TransformContext {
    /// The conversation-stable session id (`resolveCacheSessionId`).
    pub session_id: Option<String>,
    /// `body._compact` — selects `/compact` on the URL, never sent upstream.
    pub compact: bool,
    /// `body._autoCodexWebSearch`.
    pub auto_codex_web_search: bool,
}

/// `transformRequest(model, body, stream, credentials)` — the Responses body
/// Codex accepts.
///
/// The `stream` argument is accepted for signature parity; Codex **always**
/// streams, so the returned body has `stream: true` regardless.
pub fn transform_request(model: &str, body: &Value, ctx: &TransformContext) -> Value {
    let mut body = body.as_object().cloned().unwrap_or_default();
    let mut pending_choice = body.get("tool_choice").cloned();

    if let Some(normalized) = normalize_responses_input(body.get("input")) {
        body.insert("input".into(), normalized);
    }

    let requested_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(model)
        .to_string();
    let upstream_model = provider_models_core::model_upstream_id(
        &provider_id_alias("cx"),
        &json!(requested_model),
        Some(&Value::Object(body.clone())),
    );
    let upstream_model = upstream_model
        .as_str()
        .unwrap_or(&requested_model)
        .to_string();

    if ctx.auto_codex_web_search {
        let has_search = body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|t| {
                t.iter()
                    .any(|x| x.get("type").and_then(Value::as_str) == Some("web_search"))
            });
        if !has_search {
            let mut tools = body
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            tools.push(json!({"type": "web_search"}));
            body.insert("tools".into(), Value::Array(tools));
        }
    }

    let input_has_additional_tools = body
        .get("input")
        .and_then(Value::as_array)
        .map(|items| {
            items.iter().any(|i| {
                i.get("type").and_then(Value::as_str) == Some("additional_tools")
                    && i.get("tools").and_then(Value::as_array).is_some_and(|t| {
                        t.iter()
                            .any(|x| x.get("type").and_then(Value::as_str) == Some("web_search"))
                    })
            })
        })
        .unwrap_or(false);
    let tools_have_search = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| {
            t.iter()
                .any(|x| x.get("type").and_then(Value::as_str) == Some("web_search"))
        });

    let mut converted_lite_prefix = false;
    if is_responses_lite_model(&upstream_model) && (tools_have_search || input_has_additional_tools)
    {
        // Move prefixed tools up without duplicating definitions.
        let mut tools: Vec<Value> = body
            .get("tools")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let seen: Vec<String> = tools
            .iter()
            .map(|t| format!("{}:{}", tool_key(t), tool_name(t)))
            .collect();
        if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
            for item in items.iter() {
                if item.get("type").and_then(Value::as_str) != Some("additional_tools") {
                    continue;
                }
                let Some(prefixed) = item.get("tools").and_then(Value::as_array) else {
                    continue;
                };
                for tool in prefixed {
                    let key = format!("{}:{}", tool_key(tool), tool_name(tool));
                    if !seen.contains(&key) {
                        tools.push(tool.clone());
                    }
                }
            }
        }
        body.insert("tools".into(), Value::Array(tools));
        converted_lite_prefix = body
            .get("input")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|i| i.get("type").and_then(Value::as_str) == Some("additional_tools"))
            });
        if let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) {
            items.retain(|i| i.get("type").and_then(Value::as_str) != Some("additional_tools"));
        }
    }

    let has_search_now = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| {
            t.iter()
                .any(|x| x.get("type").and_then(Value::as_str) == Some("web_search"))
        });
    let responses_lite = is_responses_lite_model(&upstream_model) && !has_search_now;

    // Codex rejects an empty input.
    let input_missing = match body.get("input") {
        None | Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        _ => false,
    };
    if input_missing {
        body.insert(
            "input".into(),
            json!([{"type": "message", "role": "user",
                    "content": [{"type": "input_text", "text": "..."}]}]),
        );
    }

    if let Some(input) = body.get_mut("input") {
        convert_system_to_developer_role(input);
        strip_stored_item_references(input, responses_lite);
    }

    if let Some(tools) = body.get_mut("tools") {
        normalize_codex_tools(tools, pending_choice.as_mut());
    }
    match pending_choice {
        Some(Value::Null) => {
            body.remove("tool_choice");
        }
        Some(choice) => {
            body.insert("tool_choice".into(), choice);
        }
        None => {
            body.remove("tool_choice");
        }
    }

    body.insert("stream".into(), json!(true));

    let instructions_missing = body
        .get("instructions")
        .and_then(Value::as_str)
        .map(|s| s.trim().is_empty())
        .unwrap_or(true);
    if !responses_lite && !converted_lite_prefix && instructions_missing {
        body.insert("instructions".into(), json!(CODEX_DEFAULT_INSTRUCTIONS));
    }

    body.insert("store".into(), json!(false));

    if body
        .get("prompt_cache_key")
        .map(|v| v.is_null() || v.as_str() == Some(""))
        .unwrap_or(true)
    {
        if let Some(session_id) = &ctx.session_id {
            body.insert("prompt_cache_key".into(), json!(session_id));
        }
    }

    body.insert("model".into(), json!(upstream_model));

    if responses_lite {
        let mut input: Vec<Value> = body
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| vec![body.get("input").cloned().unwrap_or(Value::Null)]);
        let has_lite_prefix = input
            .iter()
            .any(|i| i.get("type").and_then(Value::as_str) == Some("additional_tools"));
        if !has_lite_prefix {
            let instructions = body
                .get("instructions")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(CODEX_DEFAULT_INSTRUCTIONS);
            let mut prefix = vec![json!({
                "type": "additional_tools",
                "role": "developer",
                "tools": body.get("tools").and_then(Value::as_array).cloned().unwrap_or_default(),
            })];
            if !instructions.is_empty() {
                prefix.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": instructions}]
                }));
            }
            input.splice(0..0, prefix);
        }
        body.insert("input".into(), Value::Array(input));
        body.insert("instructions".into(), json!(""));
        body.insert("tools".into(), Value::Null);
        if body.get("tool_choice").is_none() {
            body.insert("tool_choice".into(), json!("auto"));
        }
        body.insert("parallel_tool_calls".into(), json!(false));
    } else {
        body.remove("parallel_tool_calls");
    }

    // A `-<effort>` suffix on the model id is a routing hint, not part of the id.
    let mut model_effort: Option<String> = None;
    let current_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    for level in EFFORT_LEVELS {
        let suffix = format!("-{level}");
        if current_model.ends_with(&suffix) {
            model_effort = Some(level.to_string());
            let stripped = current_model[..current_model.len() - suffix.len()].to_string();
            body.insert("model".into(), json!(stripped));
            break;
        }
    }

    let model_now = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let reasoning_present = body.get("reasoning").is_some_and(|r| !r.is_null());
    if !reasoning_present {
        let requested = body
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or(model_effort)
            .unwrap_or_else(|| if responses_lite { "medium" } else { "low" }.to_string());
        let effort = normalize_reasoning_effort(&model_now, &requested);
        body.insert(
            "reasoning".into(),
            if responses_lite {
                json!({"effort": effort})
            } else {
                json!({"effort": effort, "summary": "auto"})
            },
        );
    } else if let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut) {
        let effort = reasoning.get("effort").map(js_string).unwrap_or_default();
        reasoning.insert(
            "effort".into(),
            json!(normalize_reasoning_effort(&model_now, &effort)),
        );
        let needs_summary = !responses_lite
            && reasoning
                .get("summary")
                .map(|v| v.is_null() || v.as_str() == Some(""))
                .unwrap_or(true);
        if needs_summary {
            reasoning.insert("summary".into(), json!("auto"));
        }
    }
    if responses_lite {
        if let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut) {
            reasoning.insert("context".into(), json!("all_turns"));
        }
    }
    body.remove("reasoning_effort");

    let effort_is_on = body
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(Value::as_str)
        .is_some_and(|e| e != "none");
    if effort_is_on {
        body.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }

    for key in [
        "temperature",
        "top_p",
        "frequency_penalty",
        "presence_penalty",
        "logprobs",
        "top_logprobs",
        "n",
        "seed",
        "max_tokens",
        "max_completion_tokens",
        "max_output_tokens",
        "user",
        "prompt_cache_retention",
        "metadata",
        "stream_options",
        "safety_identifier",
        "previous_response_id",
    ] {
        body.remove(key);
    }

    if body.get("service_tier").and_then(Value::as_str) == Some("fast") {
        body.insert("service_tier".into(), json!("priority"));
    }
    let tier_ok = body
        .get("service_tier")
        .and_then(Value::as_str)
        .map(|t| t == "priority")
        .unwrap_or(false);
    if body.contains_key("service_tier") && !tier_ok {
        body.remove("service_tier");
    }

    // The allowlist runs last, so nothing above can reintroduce a rejected field.
    let mut filtered = Map::new();
    for key in RESPONSES_API_ALLOWLIST {
        if let Some(value) = body.get(key) {
            filtered.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(filtered)
}

fn provider_id_alias(id: &str) -> String {
    provider_models_core::provider_id_to_alias(id)
}

fn tool_key(tool: &Value) -> &str {
    tool.get("type").and_then(Value::as_str).unwrap_or("")
}

fn tool_name(tool: &Value) -> &str {
    tool.get("name")
        .and_then(Value::as_str)
        .or_else(|| {
            tool.get("function")
                .and_then(|f| f.get("name"))
                .and_then(Value::as_str)
        })
        .unwrap_or("")
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `resolveCacheSessionId(body, credentials)` — client session → assistant-text
/// hash → workspaceId → connection. The store lives in the caller.
#[allow(clippy::too_many_arguments)]
pub fn cache_session_id(
    store: &mut utils_core::session_manager::SessionStore,
    headers: Option<&Value>,
    body: &Value,
    connection_id: Option<&str>,
    workspace_id: Option<&str>,
    now_ms: i64,
    uuid: &str,
) -> String {
    store
        .resolve_session_identity(
            headers,
            body,
            connection_id,
            workspace_id,
            "codex",
            now_ms,
            uuid,
        )
        .session_id
}

/// A 429's precise reset, when the body is Codex's `usage_limit_reached`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedError {
    pub status: u16,
    pub message: String,
    pub resets_at_ms: Option<i64>,
}

/// `parseError(response, bodyText)` — only the Codex-specific branch; every other
/// status is the base executor's (the caller's) decision.
pub fn parse_error(status: u16, body_text: &str, now_ms: i64) -> Option<ParsedError> {
    if status != 429 || body_text.is_empty() {
        return None;
    }
    let json: Value = serde_json::from_str(body_text).ok()?;
    let err = json.get("error")?;
    if err.get("type").and_then(Value::as_str) != Some("usage_limit_reached") {
        return None;
    }
    let mut resets_at_ms = None;
    if let Some(seconds) = err.get("resets_at").and_then(Value::as_f64) {
        if seconds > 0.0 {
            let ms = (seconds * 1000.0) as i64;
            if ms > now_ms {
                resets_at_ms = Some(ms);
            }
        }
    }
    if resets_at_ms.is_none() {
        if let Some(secs) = err.get("resets_in_seconds").and_then(Value::as_f64) {
            if secs > 0.0 {
                resets_at_ms = Some(now_ms + (secs * 1000.0) as i64);
            }
        }
    }
    resets_at_ms?;
    Some(ParsedError {
        status,
        message: err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(body_text)
            .to_string(),
        resets_at_ms,
    })
}

/// The verdict of peeking an SSE prefix.
#[derive(Debug, Clone, PartialEq)]
pub enum PeekVerdict {
    /// Nothing matched yet; keep reading (caller decides when to stop).
    Pending,
    /// A same-account transient: retry this account.
    Retry(String),
    /// The model is at capacity: rotate accounts via a 503.
    AccountFallback(String),
    /// Real output started; stop peeking.
    UserOutput,
}

/// `_peekSseTransientError`'s decision, without the stream plumbing.
pub fn peek_sse_transient(text: &str) -> PeekVerdict {
    let lower = text.to_lowercase();
    if let Some(hit) = SSE_ACCOUNT_FALLBACK_PATTERNS
        .iter()
        .find(|p| lower.contains(*p))
    {
        return PeekVerdict::AccountFallback(hit.to_string());
    }
    if let Some(hit) = SSE_RETRY_PATTERNS.iter().find(|p| lower.contains(*p)) {
        return PeekVerdict::Retry(hit.to_string());
    }
    if SSE_USER_OUTPUT_PATTERNS.iter().any(|p| lower.contains(p)) {
        return PeekVerdict::UserOutput;
    }
    PeekVerdict::Pending
}

/// `findNestedMessage(value)` — the first non-empty `message` at depth ≤ 6.
pub fn find_nested_message(value: &Value) -> Option<String> {
    fn walk(value: &Value, depth: usize) -> Option<String> {
        if depth > 6 || value.is_string() {
            return None;
        }
        if let Some(items) = value.as_array() {
            return items.iter().find_map(|i| walk(i, depth + 1));
        }
        let obj = value.as_object()?;
        if let Some(m) = obj.get("message").and_then(Value::as_str) {
            if !m.trim().is_empty() {
                return Some(m.to_string());
            }
        }
        for pointer in ["/error/message", "/response/error/message"] {
            if let Some(m) = obj
                .get(
                    pointer
                        .trim_start_matches('/')
                        .split('/')
                        .next()
                        .unwrap_or(""),
                )
                .and_then(|v| {
                    if pointer == "/error/message" {
                        v.get("message")
                    } else {
                        v.get("error").and_then(|e| e.get("message"))
                    }
                })
                .and_then(Value::as_str)
            {
                if !m.trim().is_empty() {
                    return Some(m.to_string());
                }
            }
        }
        for (_key, child) in obj {
            if let Some(found) = walk(child, depth + 1) {
                return Some(found);
            }
        }
        None
    }
    walk(value, 0)
}

/// `extractSseErrorMessage(text, fallback)`.
pub fn extract_sse_error_message(text: &str, fallback: Option<&str>) -> String {
    if text
        .to_lowercase()
        .contains("selected model is at capacity. please try a different model.")
    {
        return MODEL_CAPACITY_MESSAGE.to_string();
    }
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("data:") else {
            continue;
        };
        let data = rest.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(data) {
            if let Some(message) = find_nested_message(&parsed) {
                return message;
            }
        }
    }
    fallback.unwrap_or(MODEL_CAPACITY_MESSAGE).to_string()
}

#[cfg(test)]
mod tests;
