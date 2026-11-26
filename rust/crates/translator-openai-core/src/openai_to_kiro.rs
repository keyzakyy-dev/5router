//! Port of `open-sse/translator/request/openai-to-kiro.js` (ADR-084).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToKiroRequest(model, body, stream, credentials)` | [`openai_to_kiro_request`] |
//!
//! The `openai:kiro` direct route. Three 9router-specific behaviours live here:
//! the synthetic `-agentic` suffix (a chunked-write system prompt), the
//! thinking/effort layer (`kiroConstants`), and a strict conversation
//! canonicalizer (`kiroConversation`) whose failure makes the translator reject
//! the request locally instead of spending an upstream call.
//!
//! # Injected state
//!
//! Everything the source reads from a module-level store or the clock is a
//! parameter: [`KiroRequestState`] carries the replay store (last-seen system
//! prompt/model), the session/continuation stores, the inbound session, the
//! connection id, the clock, and the UUID source.
//!
//! # `undefined` drops out of the payload
//!
//! `_kiroUpstreamModel` is a **non-enumerable** property on the JS payload, so it
//! never serialises; it is returned separately here as
//! [`KiroRequestOutput::upstream_model`]. `_toolNameMap` is enumerable and does
//! serialise, as a `Map` the caller deletes before the upstream request.

use schema_translator::blocks::{
    CLAUDE_BLOCK_IMAGE, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE, OPENAI_BLOCK_IMAGE_URL,
    OPENAI_BLOCK_TEXT,
};
use schema_translator::concerns::image::parse_data_uri;
use schema_translator::concerns::kiro_constants::{
    apply_kiro_thinking_override, build_kiro_additional_model_request_fields_for_model,
    build_thinking_system_prefix, resolve_default_profile_arn, resolve_kiro_model_intent,
    resolve_kiro_thinking_budget, uses_kiro_native_gpt_effort, KIRO_AGENTIC_SYSTEM_PROMPT,
};
use schema_translator::concerns::kiro_conversation::{
    canonicalize_kiro_conversation, kiro_empty_user_content, normalize_kiro_tool_specs,
};
use schema_translator::defaults::DEFAULT_IMAGE_MIME;
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};
use utils_core::kiro_session_replay::{KiroReplayInput, KiroSessionStore};
use utils_core::session_manager::{SessionIdentity, SessionStore};

/// `maxTokens` — a fixed floor for Kiro.
const KIRO_MAX_TOKENS: i64 = 32000;

/// Everything the source reads from a store, the clock or the caller's session.
pub struct KiroRequestState<'a> {
    /// `credentials.connectionId`.
    pub connection_id: Option<&'a str>,
    /// `credentials.rawHeaders`.
    pub raw_headers: Option<&'a Value>,
    /// `credentials._clientSessionId` — used for the session identity.
    pub client_session_id: Option<&'a Value>,
    /// `credentials.authMethod` — picks the shared default profile ARN.
    pub auth_method: Option<&'a str>,
    /// `credentials.providerSpecificData.profileArn` — an account-resolved ARN.
    pub profile_arn: Option<&'a str>,
    /// `Date.now()`.
    pub now_ms: i64,
    /// `crypto.randomUUID()`.
    pub uuid: &'a str,
    /// `sessionStartStore` for [`apply_kiro_session_replay`].
    pub replay_store: &'a mut KiroSessionStore,
    /// The session/continuation stores.
    pub sessions: &'a mut SessionStore,
}

/// The translator's result.
///
/// `body` is `None` when the canonicalizer could not produce a valid
/// conversation — the source returns `null` there so the caller answers 400
/// without an upstream call.
pub struct KiroRequestOutput {
    pub body: Option<Value>,
    /// `payload._kiroUpstreamModel` — non-enumerable in JS, so out of band here.
    pub upstream_model: Value,
    /// `payload._toolNameMap` — sanitized → original, when anything was renamed.
    pub tool_name_map: Option<Vec<(String, String)>>,
}

/// `safeJSONParse(str, fallback)`.
fn safe_json_parse(value: Option<&Value>, fallback: Value) -> Value {
    match value {
        Some(Value::String(text)) => serde_json::from_str(text).unwrap_or(fallback),
        // `typeof str !== "string"` → `str ?? fallback`.
        Some(other) if !other.is_null() => other.clone(),
        _ => fallback,
    }
}

// The source's `flushPending()` closure, spelled as a function taking the
// buffers it drains. Returns the message that became `currentMessage`, if any.
fn flush_pending(
    current_role: Option<&str>,
    history: &mut Vec<Value>,
    pending_user_content: &mut Vec<String>,
    pending_assistant_content: &mut Vec<String>,
    pending_tool_results: &mut Vec<Value>,
    pending_images: &mut Vec<Value>,
) -> Option<Value> {
    if current_role == Some(ROLE_USER) {
        let joined = pending_user_content.join("\n\n");
        let trimmed = trim_js(&joined);
        let content = if trimmed.is_empty() {
            kiro_empty_user_content(!pending_tool_results.is_empty()).to_string()
        } else {
            trimmed
        };
        let mut user_input = Map::new();
        user_input.insert("content".into(), Value::String(content));
        user_input.insert("modelId".into(), json!(""));
        if !pending_images.is_empty() {
            user_input.insert("images".into(), Value::Array(pending_images.clone()));
        }
        if !pending_tool_results.is_empty() {
            user_input.insert(
                "userInputMessageContext".into(),
                json!({"toolResults": pending_tool_results}),
            );
        }
        let user_msg = json!({"userInputMessage": Value::Object(user_input)});
        history.push(user_msg.clone());
        pending_user_content.clear();
        pending_tool_results.clear();
        pending_images.clear();
        return Some(user_msg);
    }
    if current_role == Some(ROLE_ASSISTANT) {
        let joined = pending_assistant_content.join("\n\n");
        let trimmed = trim_js(&joined);
        let content = if trimmed.is_empty() {
            "...".to_string()
        } else {
            trimmed
        };
        history.push(json!({"assistantResponseMessage": {"content": content}}));
        pending_assistant_content.clear();
    }
    None
}

/// `convertMessages(messages, model)` — `{ history, currentMessage }`.
fn convert_messages(messages: &[Value], model: &Value) -> (Vec<Value>, Value) {
    let mut history: Vec<Value> = Vec::new();
    let mut current_message: Option<Value> = None;

    let mut pending_user_content: Vec<String> = Vec::new();
    let mut pending_assistant_content: Vec<String> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();
    let mut pending_images: Vec<Value> = Vec::new();
    let mut current_role: Option<String> = None;

    for msg in messages {
        let original_role = msg.get("role").and_then(Value::as_str);
        let was_system = original_role == Some(ROLE_SYSTEM);
        // system/tool normalise to user.
        let role: &str = if original_role == Some(ROLE_SYSTEM) || original_role == Some(ROLE_TOOL) {
            ROLE_USER
        } else {
            original_role.unwrap_or("")
        };

        if current_role.as_deref() != Some(role) && current_role.is_some() {
            if let Some(message) = flush_pending(
                current_role.as_deref(),
                &mut history,
                &mut pending_user_content,
                &mut pending_assistant_content,
                &mut pending_tool_results,
                &mut pending_images,
            ) {
                current_message = Some(message);
            }
        }
        current_role = Some(role.to_string());

        if role == ROLE_USER {
            let mut text_parts: Vec<String> = Vec::new();
            match msg.get("content") {
                Some(Value::String(content)) => text_parts.push(content.clone()),
                Some(Value::Array(parts)) => {
                    for part in parts {
                        let kind = part.get("type").and_then(Value::as_str);
                        let has_text = part.get("text").is_some_and(js_truthy);
                        if kind == Some(OPENAI_BLOCK_TEXT) || has_text {
                            text_parts.push(match part.get("text") {
                                Some(Value::String(text)) => text.clone(),
                                _ => String::new(),
                            });
                        } else if kind == Some(OPENAI_BLOCK_IMAGE_URL) {
                            let url = part
                                .get("image_url")
                                .and_then(|i| i.get("url"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            match parse_data_uri(Some(url)) {
                                Some((mime, base64)) => {
                                    let format = mime.split('/').nth(1).unwrap_or(&mime);
                                    pending_images.push(json!({
                                        "format": format,
                                        "source": {"bytes": base64},
                                    }));
                                }
                                None => {
                                    if url.starts_with("http://") || url.starts_with("https://") {
                                        // Kiro is base64-only; keep the URL as text.
                                        text_parts.push(format!("[Image: {url}]"));
                                    }
                                }
                            }
                        } else if kind == Some(CLAUDE_BLOCK_IMAGE) {
                            let source = part.get("source");
                            let is_base64 =
                                source.and_then(|s| s.get("type")).and_then(Value::as_str)
                                    == Some("base64");
                            if is_base64
                                && source.and_then(|s| s.get("data")).is_some_and(js_truthy)
                            {
                                let media = source
                                    .and_then(|s| s.get("media_type"))
                                    .filter(|v| js_truthy(v))
                                    .map(js_number_core::js_string)
                                    .unwrap_or_else(|| DEFAULT_IMAGE_MIME.to_string());
                                let format = media.split('/').nth(1).unwrap_or(&media);
                                pending_images.push(json!({
                                    "format": format,
                                    "source": {"bytes": source.and_then(|s| s.get("data")).cloned().unwrap_or(Value::Null)},
                                }));
                            }
                        }
                    }

                    // Tool-result blocks become pending results.
                    for block in parts {
                        if block.get("type").and_then(Value::as_str)
                            != Some(CLAUDE_BLOCK_TOOL_RESULT)
                        {
                            continue;
                        }
                        let text = match block.get("content") {
                            Some(Value::Array(items)) => items
                                .iter()
                                .map(|c| match c.get("text") {
                                    Some(Value::String(text)) => text.clone(),
                                    _ => String::new(),
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                            Some(Value::String(text)) => text.clone(),
                            _ => String::new(),
                        };
                        pending_tool_results.push(json!({
                            "toolUseId": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                            "status": if block.get("is_error").is_some_and(js_truthy) {
                                "error"
                            } else {
                                "success"
                            },
                            "content": [{"text": text}],
                        }));
                    }
                }
                _ => {}
            }

            if original_role == Some(ROLE_TOOL) {
                let tool_content = match msg.get("content") {
                    Some(Value::String(text)) => text.clone(),
                    _ => String::new(),
                };
                let is_error = msg.get("is_error").is_some_and(js_truthy)
                    || msg.get("status").and_then(Value::as_str) == Some("error");
                pending_tool_results.push(json!({
                    "toolUseId": msg.get("tool_call_id").cloned().unwrap_or(Value::Null),
                    "status": if is_error { "error" } else { "success" },
                    "content": [{"text": tool_content}],
                }));
            } else {
                let content = text_parts.join("\n");
                if !content.is_empty() {
                    pending_user_content.push(if was_system {
                        format!("<instructions>\n{content}\n</instructions>")
                    } else {
                        content
                    });
                }
            }
        } else if role == ROLE_ASSISTANT {
            let mut text_content = String::new();
            let mut tool_uses: Vec<Value> = Vec::new();

            match msg.get("content") {
                Some(Value::Array(parts)) => {
                    text_content = trim_js(
                        &parts
                            .iter()
                            .filter(|c| {
                                c.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT)
                            })
                            .map(|b| match b.get("text") {
                                Some(Value::String(text)) => text.clone(),
                                _ => String::new(),
                            })
                            .collect::<Vec<_>>()
                            .join("\n"),
                    );
                    tool_uses = parts
                        .iter()
                        .filter(|c| {
                            c.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_USE)
                        })
                        .cloned()
                        .collect();
                }
                Some(Value::String(text)) => text_content = trim_js(text),
                _ => {}
            }

            if let Some(Value::Array(calls)) = msg.get("tool_calls").filter(|v| js_truthy(v)) {
                if !calls.is_empty() {
                    tool_uses = calls.clone();
                }
            }

            if !text_content.is_empty() {
                pending_assistant_content.push(text_content);
            }

            if !tool_uses.is_empty() {
                // Flush first so the toolUses land on an assistant message.
                if let Some(message) = flush_pending(
                    current_role.as_deref(),
                    &mut history,
                    &mut pending_user_content,
                    &mut pending_assistant_content,
                    &mut pending_tool_results,
                    &mut pending_images,
                ) {
                    current_message = Some(message);
                }
                if let Some(last) = history.last_mut() {
                    if last.get("assistantResponseMessage").is_some_and(js_truthy) {
                        let mapped: Vec<Value> = tool_uses
                            .iter()
                            .map(|call| {
                                if let Some(function) = call.get("function").filter(|v| js_truthy(v)) {
                                    json!({
                                        "toolUseId": match call.get("id").filter(|v| js_truthy(v)) {
                                            Some(id) => id.clone(),
                                            None => Value::String(uuid_like(call)),
                                        },
                                        "name": function.get("name").cloned().unwrap_or(Value::Null),
                                        "input": safe_json_parse(
                                            function.get("arguments"),
                                            json!({}),
                                        ),
                                    })
                                } else {
                                    json!({
                                        "toolUseId": match call.get("id").filter(|v| js_truthy(v)) {
                                            Some(id) => id.clone(),
                                            None => Value::String(uuid_like(call)),
                                        },
                                        "name": call.get("name").cloned().unwrap_or(Value::Null),
                                        "input": call.get("input").filter(|v| js_truthy(v)).cloned().unwrap_or_else(|| json!({})),
                                    })
                                }
                            })
                            .collect();
                        if let Some(assistant) = last
                            .get_mut("assistantResponseMessage")
                            .and_then(Value::as_object_mut)
                        {
                            assistant.insert("toolUses".into(), Value::Array(mapped));
                        }
                    }
                }
                current_role = None;
            }
        }
    }

    if current_role.is_some() {
        if let Some(message) = flush_pending(
            current_role.as_deref(),
            &mut history,
            &mut pending_user_content,
            &mut pending_assistant_content,
            &mut pending_tool_results,
            &mut pending_images,
        ) {
            current_message = Some(message);
        }
    }

    finalize_history(history, current_message, model)
}

/// The tail every Kiro request translator shares: pop the last user turn as
/// `currentMessage`, drop an empty `userInputMessageContext`, fill a missing
/// `modelId`, then merge adjacent user turns (Kiro requires strict alternation).
pub(crate) fn finalize_history(
    mut history: Vec<Value>,
    mut current_message: Option<Value>,
    model: &Value,
) -> (Vec<Value>, Value) {
    // Pop the LAST userInputMessage as the current message.
    for index in (0..history.len()).rev() {
        if history[index]
            .get("userInputMessage")
            .is_some_and(js_truthy)
        {
            current_message = Some(history.remove(index));
            break;
        }
    }

    // Kiro-compat cleanup: an empty context goes, a missing modelId is filled.
    for item in history.iter_mut() {
        let has_empty_context = item
            .get("userInputMessage")
            .and_then(|u| u.get("userInputMessageContext"))
            .and_then(Value::as_object)
            .is_some_and(|context| context.is_empty());
        if has_empty_context {
            if let Some(user) = item
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                user.shift_remove("userInputMessageContext");
            }
        }
        let needs_model = item.get("userInputMessage").is_some_and(|u| u.is_object())
            && !item
                .get("userInputMessage")
                .and_then(|u| u.get("modelId"))
                .is_some_and(js_truthy);
        if needs_model {
            if let Some(user) = item
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                user.insert("modelId".into(), model.clone());
            }
        }
    }

    // Merge adjacent user turns — Kiro requires strict alternation.
    let mut merged: Vec<Value> = Vec::new();
    for current in history {
        let prev_is_user = merged
            .last()
            .and_then(|p| p.get("userInputMessage"))
            .is_some_and(js_truthy);
        if current.get("userInputMessage").is_some_and(js_truthy) && prev_is_user {
            let appended = format!(
                "\n\n{}",
                current
                    .get("userInputMessage")
                    .and_then(|u| u.get("content"))
                    .map(js_number_core::js_string)
                    .unwrap_or_default()
            );
            let current_context = current
                .get("userInputMessage")
                .and_then(|u| u.get("userInputMessageContext"))
                .filter(|v| js_truthy(v))
                .cloned();

            let prev = merged.last_mut().expect("checked above");
            if let Some(user) = prev
                .get_mut("userInputMessage")
                .and_then(Value::as_object_mut)
            {
                let existing = user
                    .get("content")
                    .map(js_number_core::js_string)
                    .unwrap_or_default();
                user.insert(
                    "content".into(),
                    Value::String(format!("{existing}{appended}")),
                );

                if let Some(current_context) = current_context {
                    let has_prev = user.get("userInputMessageContext").is_some_and(js_truthy);
                    if !has_prev {
                        user.insert("userInputMessageContext".into(), current_context);
                    } else {
                        let prev_context = user
                            .get_mut("userInputMessageContext")
                            .and_then(Value::as_object_mut)
                            .expect("just checked");
                        for key in ["toolResults", "tools"] {
                            let extra = current_context
                                .get(key)
                                .and_then(Value::as_array)
                                .filter(|a| !a.is_empty())
                                .cloned();
                            if let Some(extra) = extra {
                                let mut list = prev_context
                                    .get(key)
                                    .and_then(Value::as_array)
                                    .cloned()
                                    .unwrap_or_default();
                                list.extend(extra);
                                prev_context.insert(key.into(), Value::Array(list));
                            }
                        }
                    }
                }
            }
        } else {
            merged.push(current);
        }
    }

    let current_message = current_message
        .unwrap_or_else(|| json!({"userInputMessage": {"content": "", "modelId": model}}));

    (merged, current_message)
}

/// A stand-in for `uuidv4()` when a tool call has no id.
///
/// The source mints a UUID; the exact value is not part of any contract the
/// caller can observe (the id round-trips through the conversation), so a
/// deterministic string keeps the port reproducible and testable.
fn uuid_like(_call: &Value) -> String {
    // `toolu_` + the call's name keeps ids readable and unique per tool.
    format!(
        "toolu_{}",
        js_number_core::js_string(_call.get("name").unwrap_or(&Value::Null))
    )
}

/// `String.prototype.trim` on the characters that can appear here.
pub(crate) fn trim_js(value: &str) -> String {
    value
        .trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000B}' | '\u{000C}'))
        .to_string()
}

/// `openaiToKiroRequest(model, body, stream, credentials)`.
pub fn openai_to_kiro_request(
    model: &Value,
    body: &Value,
    state: &mut KiroRequestState<'_>,
) -> KiroRequestOutput {
    let empty: Vec<Value> = Vec::new();
    let messages = match body.get("messages") {
        Some(Value::Array(messages)) => messages.as_slice(),
        _ => &empty,
    };
    let tools = match body.get("tools") {
        Some(Value::Array(tools)) => tools.as_slice(),
        _ => &empty,
    };

    let model_intent = resolve_kiro_model_intent(model);
    let upstream_model = model_intent.get("upstream").cloned().unwrap_or(Value::Null);
    let agentic = model_intent
        .get("agentic")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let model_intent_clean = model_intent
        .get("model")
        .cloned()
        .unwrap_or_else(|| model.clone());

    // The override comes back from `resolveKiroModelIntent` as JSON; re-parse it
    // into the typed form `applyKiroThinkingOverride` takes.
    let override_value = model_intent
        .get("thinkingOverride")
        .filter(|v| js_truthy(v))
        .cloned();
    let override_ = override_value
        .as_ref()
        .and_then(thinking_override_from_json);

    let thinking_body = apply_kiro_thinking_override_wrapper(body, override_.as_ref());
    let thinking_budget =
        resolve_kiro_thinking_budget(&thinking_body, state.raw_headers, Some(&model_intent_clean));
    let additional_fields =
        build_kiro_additional_model_request_fields_for_model(&thinking_body, &upstream_model);
    let uses_native_gpt_effort = uses_kiro_native_gpt_effort(&thinking_body, &upstream_model);

    let normalized = normalize_kiro_tool_specs(Some(&Value::Array(tools.to_vec())));
    let (history, current_message) = convert_messages(messages, &upstream_model);

    // `api_key` / `idc` / `external_idp` carry an account-specific profile, and
    // the shared default ARN belongs to a different account (403 "bearer token
    // invalid"), so they fall back to an **empty string** — never the default.
    // OAuth/social keep the shared placeholder.
    let account_bound = matches!(
        state.auth_method,
        Some("api_key") | Some("idc") | Some("external_idp")
    );
    let profile_arn = match (state.profile_arn, account_bound) {
        (Some(resolved), _) => resolved.to_string(),
        (None, true) => String::new(),
        (None, false) => resolve_default_profile_arn(state.auth_method).to_string(),
    };

    // System prompt assembly: the agentic prompt, the legacy thinking tag, and
    // the effort fields are mutually shaped by the model's capabilities.
    // Order matters: the thinking prefix comes FIRST, then the agentic prompt.
    let mut system_sections: Vec<String> = Vec::new();
    if let Some(budget) = thinking_budget {
        if !uses_native_gpt_effort {
            system_sections.push(build_thinking_system_prefix(Some(&json!(budget))));
        }
    }
    if agentic {
        system_sections.push(KIRO_AGENTIC_SYSTEM_PROMPT.to_string());
    }
    let system_prompt = system_sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let timestamp = format_ms_timestamp(state.now_ms);
    let current_time_context = format!("[Context: Current time is {timestamp}]");
    let content_prefix = [system_prompt.clone(), current_time_context.clone()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    // Session identity and continuation, both from the injected manager.
    let identity: SessionIdentity = resolve_kiro_session(state, body);
    let conversation_id = identity.session_id.clone();
    let continuation_id = state.sessions.resolve_continuation_id(
        Some(&conversation_id),
        state.connection_id,
        "kiro",
        identity.ephemeral,
        state.uuid,
    );
    let _ = continuation_id;

    let replay = state.replay_store.apply(
        &KiroReplayInput {
            conversation_id: Some(&conversation_id),
            connection_id: state.connection_id,
            model_id: Some(&js_number_core::js_string(&upstream_model)),
            system_prompt: &system_prompt,
            content_prefix: &content_prefix,
            current_content_prefix: &current_time_context,
            history,
            current_message: Some(current_message),
        },
        state.now_ms,
    );

    let replay_current = replay.current_message;
    let canonical = canonicalize_kiro_conversation(
        Some(&Value::Array(replay.history)),
        Some(&replay_current),
        &upstream_model,
        &normalized.specs,
        &normalized.name_map,
    );

    if !canonical.valid {
        return KiroRequestOutput {
            body: None,
            upstream_model,
            tool_name_map: None,
        };
    }

    let current_user = canonical
        .current_message
        .get("userInputMessage")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let mut current_out = Map::new();
    current_out.insert(
        "content".into(),
        current_user
            .get("content")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!("")),
    );
    current_out.insert("modelId".into(), upstream_model.clone());
    current_out.insert("origin".into(), json!("AI_EDITOR"));
    if let Some(images) = current_user
        .get("images")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        current_out.insert("images".into(), Value::Array(images.clone()));
    }
    if let Some(context) = current_user
        .get("userInputMessageContext")
        .filter(|v| js_truthy(v))
    {
        current_out.insert("userInputMessageContext".into(), context.clone());
    }

    let mut conversation_state = Map::new();
    conversation_state.insert("chatTriggerType".into(), json!("MANUAL"));
    conversation_state.insert("conversationId".into(), Value::String(conversation_id));
    conversation_state.insert(
        "currentMessage".into(),
        json!({"userInputMessage": Value::Object(current_out)}),
    );
    conversation_state.insert("history".into(), Value::Array(canonical.history.clone()));

    let mut payload = Map::new();
    payload.insert(
        "conversationState".into(),
        Value::Object(conversation_state),
    );
    // `if (profileArn)` — an empty string omits the key entirely.
    if !profile_arn.is_empty() {
        payload.insert("profileArn".into(), Value::String(profile_arn));
    }
    if let Some(fields) = additional_fields {
        payload.insert("additionalModelRequestFields".into(), fields);
    }

    let max_tokens = json!(KIRO_MAX_TOKENS);
    let temperature = body.get("temperature").cloned();
    let top_p = body.get("top_p").cloned();
    let temperature_present = body.get("temperature").is_some();
    let top_p_present = body.get("top_p").is_some();
    if js_truthy(&max_tokens) || temperature_present || top_p_present {
        let mut inference = Map::new();
        inference.insert("maxTokens".into(), max_tokens);
        if let Some(value) = temperature.filter(|_| temperature_present) {
            inference.insert("temperature".into(), value);
        }
        if let Some(value) = top_p.filter(|_| top_p_present) {
            inference.insert("topP".into(), value);
        }
        payload.insert("inferenceConfig".into(), Value::Object(inference));
    }

    // Reverse map: sanitized → original, only for names that changed.
    let mut restored: Vec<(String, String)> = Vec::new();
    for (original, sanitized) in &normalized.name_map {
        if original != sanitized {
            restored.push((sanitized.clone(), original.clone()));
        }
    }
    if !restored.is_empty() {
        payload.insert(
            "_toolNameMap".into(),
            Value::Array(restored.iter().map(|(k, v)| json!([k, v])).collect()),
        );
    }

    KiroRequestOutput {
        body: Some(Value::Object(payload)),
        upstream_model,
        tool_name_map: (!restored.is_empty()).then_some(restored),
    }
}

/// `applyKiroThinkingOverride(body, override)` with the override already parsed;
/// `null` override returns the body untouched.
pub(crate) fn apply_kiro_thinking_override_wrapper(
    body: &Value,
    override_: Option<&schema_translator::concerns::thinking_unified::ThinkingOverride>,
) -> Value {
    match override_ {
        Some(override_) => apply_kiro_thinking_override(body, Some(override_)),
        None => body.clone(),
    }
}

/// Rebuild the typed override from `resolveKiroModelIntent`'s JSON.
pub(crate) fn thinking_override_from_json(
    value: &Value,
) -> Option<schema_translator::concerns::thinking_unified::ThinkingOverride> {
    use schema_translator::concerns::thinking_unified::ThinkingOverride;
    let mode = value.get("mode").and_then(Value::as_str)?;
    Some(match mode {
        "none" => ThinkingOverride::None,
        "auto" => ThinkingOverride::Auto,
        "level" => ThinkingOverride::Level(value.get("level").and_then(Value::as_str)?.to_string()),
        "budget" => ThinkingOverride::Budget(value.get("budget").and_then(Value::as_f64)?),
        _ => return None,
    })
}

/// `resolveSessionIdentity({…, scope: "kiro"})` with an injected client id.
pub(crate) fn resolve_kiro_session(
    state: &mut KiroRequestState<'_>,
    body: &Value,
) -> SessionIdentity {
    let scope = "kiro";
    if let Some(client) = state
        .client_session_id
        .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
    {
        return SessionIdentity {
            session_id: js_number_core::js_string(client),
            ephemeral: false,
        };
    }
    state.sessions.resolve_session_identity(
        state.raw_headers,
        body,
        state.connection_id,
        None,
        scope,
        state.now_ms,
        state.uuid,
    )
}

/// `new Date(now_ms).toISOString()`-shaped timestamp, millisecond precision.
///
/// The calendar conversion is [`js_date_core::civil_from_days`]; only the
/// formatting stays local. Intentional deviation from
/// [`js_date_core::format_iso`]: this writes the year as an unsigned `{year:04}`
/// for **every** year, while JS (and `format_iso`) switch to a signed six-digit
/// form outside `0000..=9999`. The value here is a wall-clock context string
/// built from `Date.now()`, so the out-of-range branch is unreachable, and
/// keeping the existing text avoids changing translator output for a case that
/// cannot occur.
pub(crate) fn format_ms_timestamp(now_ms: i64) -> String {
    let seconds = now_ms.div_euclid(1000);
    let millis = now_ms.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let secs_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = js_date_core::civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    )
}

pub(crate) fn js_truthy(v: &Value) -> bool {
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

    const NOW: i64 = 1_700_000_000_000;

    fn run(model: &str, body: Value, auth: Option<&str>, arn: Option<&str>) -> KiroRequestOutput {
        let mut replay = KiroSessionStore::new();
        let mut sessions = SessionStore::new();
        let mut state = KiroRequestState {
            connection_id: Some("conn"),
            raw_headers: None,
            client_session_id: Some(&json!("sess")),
            auth_method: auth,
            profile_arn: arn,
            now_ms: NOW,
            uuid: "uuid",
            replay_store: &mut replay,
            sessions: &mut sessions,
        };
        openai_to_kiro_request(&json!(model), &body, &mut state)
    }

    /// Concatenate every string in a JSON value, in document order.
    fn collect_strings(value: &Value, out: &mut String) {
        match value {
            Value::String(text) => {
                out.push_str(text);
                out.push('\n');
            }
            Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
            Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
            _ => {}
        }
    }

    fn payload(model: &str, body: Value) -> Value {
        run(model, body, None, None)
            .body
            .expect("valid conversation")
    }

    #[test]
    fn the_timestamp_is_iso_with_milliseconds() {
        assert_eq!(format_ms_timestamp(NOW), "2023-11-14T22:13:20.000Z");
        assert_eq!(format_ms_timestamp(0), "1970-01-01T00:00:00.000Z");
        // A leap day, to exercise the civil-calendar conversion.
        assert_eq!(
            format_ms_timestamp(1_709_164_800_000),
            "2024-02-29T00:00:00.000Z"
        );
    }

    #[test]
    fn the_envelope_has_the_sources_key_order() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": "q"}]}),
        );
        let keys: Vec<&str> = out
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["conversationState", "profileArn", "inferenceConfig"]);
        let state_keys: Vec<&str> = out["conversationState"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            state_keys,
            [
                "chatTriggerType",
                "conversationId",
                "currentMessage",
                "history"
            ]
        );
        assert_eq!(out["inferenceConfig"], json!({"maxTokens": 32000}));
    }

    #[test]
    fn an_account_bound_auth_never_uses_the_shared_default_arn() {
        // api_key/idc/external_idp with no resolved ARN send an empty string,
        // which the source omits from the payload entirely.
        for method in ["api_key", "idc", "external_idp"] {
            let out = run(
                "claude-opus-4.7",
                json!({"messages": [{"role": "user", "content": "q"}]}),
                Some(method),
                None,
            )
            .body
            .expect("valid");
            assert!(out.get("profileArn").is_none(), "{method}");
        }
        // OAuth/social keep the shared placeholder.
        let social = run(
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("google"),
            None,
        )
        .body
        .expect("valid");
        assert_eq!(
            social["profileArn"],
            json!("arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK")
        );
        // A resolved ARN always wins.
        let resolved = run(
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("api_key"),
            Some("arn:mine"),
        )
        .body
        .expect("valid");
        assert_eq!(resolved["profileArn"], json!("arn:mine"));
    }

    #[test]
    fn the_upstream_model_strips_both_suffixes() {
        let out = run(
            "claude-sonnet-4.5-thinking-agentic",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            None,
            None,
        );
        assert_eq!(out.upstream_model, json!("claude-sonnet-4.5"));
        assert_eq!(
            out.body.expect("valid")["conversationState"]["currentMessage"]["userInputMessage"]
                ["modelId"],
            json!("claude-sonnet-4.5")
        );
    }

    #[test]
    fn the_agentic_prompt_and_thinking_prefix_both_land_in_that_order() {
        let out = payload(
            "claude-sonnet-4.5-thinking-agentic",
            json!({"messages": [
                {"role": "system", "content": "be brief"},
                {"role": "user", "content": "go"},
            ]}),
        );
        // The prefix is assembled from both sections; the history may already
        // have been canonicalized into the current message, so read it back
        // from the payload we can see (verified against the live JS).
        // `serde_json::to_string` escapes newlines, so the tag is matched on
        // the unescaped text instead.
        let flattened = out["conversationState"]
            .as_object()
            .map(|_| {
                let mut text = String::new();
                collect_strings(&out["conversationState"], &mut text);
                text
            })
            .unwrap_or_default();
        assert!(flattened.contains("<thinking_mode>enabled</thinking_mode>"));
        assert!(flattened.contains("CHUNKED WRITE PROTOCOL"));
        assert!(flattened.contains("<instructions>\nbe brief\n</instructions>"));
        let thinking_at = flattened.find("<thinking_mode>").expect("thinking prefix");
        let agentic_at = flattened
            .find("CHUNKED WRITE PROTOCOL")
            .expect("agentic prompt");
        assert!(thinking_at < agentic_at, "thinking prefix must come first");
    }

    #[test]
    fn a_native_gpt_effort_suppresses_the_thinking_prefix() {
        let out = payload(
            "gpt-5.6",
            json!({"messages": [{"role": "user", "content": "q"}], "reasoning_effort": "high"}),
        );
        assert_eq!(
            out["additionalModelRequestFields"],
            json!({"reasoning": {"effort": "high"}})
        );
        let history = out["conversationState"]["history"].as_array().unwrap();
        let all_text = history
            .iter()
            .filter_map(|t| t["userInputMessage"]["content"].as_str())
            .collect::<Vec<_>>()
            .join("");
        assert!(!all_text.contains("<thinking_mode>"));
    }

    #[test]
    fn system_turns_become_instructions_and_tool_turns_become_results() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "status": "error", "content": "boom"},
                {"role": "user", "content": "next"},
            ]}),
        );
        // The tool reply arrives in the same user turn as the next message, so
        // the pair cannot be one-to-one: the canonicalizer's repair pass
        // flattens both sides to text (verified against the live JS).
        let current = &out["conversationState"]["currentMessage"]["userInputMessage"];
        assert!(current["content"]
            .as_str()
            .unwrap()
            .contains("[Tool result (error): boom]"));
        let history = out["conversationState"]["history"].as_array().unwrap();
        let assistant = history
            .iter()
            .find_map(|t| t["assistantResponseMessage"]["content"].as_str())
            .expect("assistant turn");
        assert!(assistant.contains("[Tool call: f({\"a\":1})]"));
    }

    #[test]
    fn images_convert_and_a_remote_url_becomes_text() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": [
                {"type": "text", "text": "see"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
            ]}]}),
        );
        let user = &out["conversationState"]["currentMessage"]["userInputMessage"];
        assert_eq!(
            user["images"][0],
            json!({"format": "png", "source": {"bytes": "QUJD"}})
        );
        assert!(user["content"]
            .as_str()
            .unwrap()
            .contains("[Image: https://x/y.png]"));
    }

    #[test]
    fn tool_name_renames_are_reported_in_reverse() {
        let out = run(
            "claude-sonnet-4.5",
            json!({
                "messages": [{"role": "user", "content": "q"}],
                "tools": [{"type": "function", "function": {"name": "mcp__a__b"}}],
            }),
            None,
            None,
        );
        // `mcp__a__b` is already legal for Kiro, so nothing is renamed.
        assert!(out.tool_name_map.is_none());
        assert!(out.body.expect("valid").get("_toolNameMap").is_none());

        let renamed = run(
            "claude-sonnet-4.5",
            json!({
                "messages": [{"role": "user", "content": "q"}],
                "tools": [{"type": "function", "function": {"name": "mcp.a/b"}}],
            }),
            None,
            None,
        );
        assert_eq!(
            renamed.tool_name_map,
            Some(vec![("mcp_a_b".to_string(), "mcp.a/b".to_string())])
        );
    }

    #[test]
    fn an_empty_body_still_produces_a_valid_conversation() {
        let out = payload("claude-sonnet-4.5", json!({}));
        let current = &out["conversationState"]["currentMessage"]["userInputMessage"];
        // With no message at all the replay prefix is the whole content: the
        // `continue` placeholder is replaced by the prefix, not appended to.
        assert_eq!(
            current["content"],
            json!("[Context: Current time is 2023-11-14T22:13:20.000Z]")
        );
        assert_eq!(out["conversationState"]["history"], json!([]));
    }

    #[test]
    fn temperature_and_top_p_are_copied_when_present() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": "q"}], "temperature": 0.4, "top_p": 0.9}),
        );
        assert_eq!(
            out["inferenceConfig"],
            json!({"maxTokens": 32000, "temperature": 0.4, "topP": 0.9})
        );

        // A present-but-zero temperature is kept (`!== undefined`).
        let zero = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": "q"}], "temperature": 0}),
        );
        assert_eq!(zero["inferenceConfig"]["temperature"], json!(0));
    }
}
