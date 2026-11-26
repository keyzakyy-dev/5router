//! Port of `open-sse/translator/request/claude-to-kiro.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `claudeToKiroRequest(model, body, stream, credentials)` | [`claude_to_kiro_request`] |
//! | `convertClaudeMessagesToKiro(messages, model)` | [`convert_claude_messages_to_kiro`] |
//! | `extractClaudeSystemText(system)` | [`extract_claude_system_text`] |
//!
//! The `claude:kiro` direct route. Same pipeline as
//! [`crate::openai_to_kiro`] — model intent, thinking override, tool-name
//! sanitising, session replay, canonicaliser, profile ARN — with a Claude-shape
//! message converter and `body.system` folded into the system prompt.
//!
//! Divergences from the OpenAI converter, all source-faithful:
//! - string user content is pushed **untrimmed** and only trimmed at flush;
//! - assistant text blocks concatenate with no separator;
//! - a tool-result block with no text falls back to `"(image attached)"` when it
//!   carried a base64 image, else `JSON.stringify(block.content)`;
//! - `body.max_tokens` replaces the fixed 32000 floor (`|| 32000`, so `0` too);
//! - `images` are written after `userInputMessageContext` in the current turn.

use schema_translator::blocks::{
    CLAUDE_BLOCK_IMAGE, CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE,
};
use schema_translator::concerns::kiro_constants::{
    build_kiro_additional_model_request_fields_for_model, build_thinking_system_prefix,
    resolve_default_profile_arn, resolve_kiro_model_intent, resolve_kiro_thinking_budget,
    uses_kiro_native_gpt_effort, KIRO_AGENTIC_SYSTEM_PROMPT,
};
use schema_translator::concerns::kiro_conversation::{
    canonicalize_kiro_conversation, kiro_empty_user_content, normalize_kiro_tool_specs,
};
use schema_translator::defaults::DEFAULT_IMAGE_MIME;
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_USER};
use serde_json::{json, Map, Value};

use crate::openai_to_kiro::{
    apply_kiro_thinking_override_wrapper, finalize_history, format_ms_timestamp, js_truthy,
    resolve_kiro_session, thinking_override_from_json, trim_js, KiroRequestOutput,
    KiroRequestState,
};

/// `maxTokens` fallback when the body carries none.
const KIRO_MAX_TOKENS: i64 = 32000;

/// The source's `flushPending()` closure. Returns the user message that became
/// `currentMessage`, if the flushed role was `user`.
fn flush_pending(
    current_role: Option<&str>,
    history: &mut Vec<Value>,
    pending_user_content: &mut Vec<String>,
    pending_assistant_content: &mut Vec<String>,
    pending_tool_results: &mut Vec<Value>,
    pending_images: &mut Vec<Value>,
    model: &Value,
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
        // Unlike the OpenAI converter this writes the model id straight away.
        user_input.insert("modelId".into(), model.clone());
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

/// `convertClaudeMessagesToKiro(messages, model)` — `{ history, currentMessage }`.
fn convert_claude_messages_to_kiro(messages: &[Value], model: &Value) -> (Vec<Value>, Value) {
    let mut history: Vec<Value> = Vec::new();
    let mut current_message: Option<Value> = None;

    let mut pending_user_content: Vec<String> = Vec::new();
    let mut pending_assistant_content: Vec<String> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();
    let mut pending_images: Vec<Value> = Vec::new();
    let mut current_role: Option<String> = None;

    for msg in messages {
        let role: &str = msg.get("role").and_then(Value::as_str).unwrap_or("");

        if current_role.as_deref() != Some(role) && current_role.is_some() {
            if let Some(message) = flush_pending(
                current_role.as_deref(),
                &mut history,
                &mut pending_user_content,
                &mut pending_assistant_content,
                &mut pending_tool_results,
                &mut pending_images,
                model,
            ) {
                current_message = Some(message);
            }
        }
        current_role = Some(role.to_string());

        if role == ROLE_USER {
            match msg.get("content") {
                Some(Value::String(content)) => pending_user_content.push(content.clone()),
                Some(Value::Array(blocks)) => {
                    for block in blocks {
                        let kind = block.get("type").and_then(Value::as_str);
                        if kind == Some(CLAUDE_BLOCK_TEXT) {
                            pending_user_content.push(match block.get("text") {
                                Some(Value::String(text)) => text.clone(),
                                _ => String::new(),
                            });
                        } else if kind == Some(CLAUDE_BLOCK_IMAGE)
                            && block
                                .get("source")
                                .and_then(|s| s.get("type"))
                                .and_then(Value::as_str)
                                == Some("base64")
                        {
                            let source = block.get("source");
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
                        } else if kind == Some(CLAUDE_BLOCK_TOOL_RESULT) {
                            let mut result_content = String::new();
                            match block.get("content") {
                                Some(Value::String(text)) => result_content = text.clone(),
                                Some(Value::Array(items)) => {
                                    // Tool-returned screenshots ride along as user
                                    // images; Kiro tool results are text-only.
                                    let mut has_image = false;
                                    for item in items {
                                        let is_base64 = item.get("type").and_then(Value::as_str)
                                            == Some(CLAUDE_BLOCK_IMAGE)
                                            && item
                                                .get("source")
                                                .and_then(|s| s.get("type"))
                                                .and_then(Value::as_str)
                                                == Some("base64");
                                        if is_base64 {
                                            has_image = true;
                                            let source = item.get("source");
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
                                    let joined = items
                                        .iter()
                                        .filter(|c| {
                                            c.get("type").and_then(Value::as_str)
                                                == Some(CLAUDE_BLOCK_TEXT)
                                        })
                                        .map(|c| match c.get("text") {
                                            Some(Value::String(text)) => text.clone(),
                                            _ => String::new(),
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    result_content = if !joined.is_empty() {
                                        joined
                                    } else if has_image {
                                        "(image attached)".to_string()
                                    } else {
                                        js_number_core::js_json_stringify(&Value::Array(
                                            items.clone(),
                                        ))
                                    };
                                }
                                // `else if (block.content)` — any other truthy shape.
                                Some(other) if js_truthy(other) => {
                                    result_content = js_number_core::js_json_stringify(other);
                                }
                                _ => {}
                            }
                            pending_tool_results.push(json!({
                                "toolUseId": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                                "status": if block.get("is_error").is_some_and(js_truthy) {
                                    "error"
                                } else {
                                    "success"
                                },
                                "content": [{"text": result_content}],
                            }));
                        }
                    }
                }
                _ => {}
            }
        } else if role == ROLE_ASSISTANT {
            let mut text_content = String::new();
            let mut tool_uses: Vec<Value> = Vec::new();

            match msg.get("content") {
                Some(Value::String(text)) => text_content = text.clone(),
                Some(Value::Array(blocks)) => {
                    for block in blocks {
                        let kind = block.get("type").and_then(Value::as_str);
                        if kind == Some(CLAUDE_BLOCK_TEXT) {
                            // Concatenated with no separator, source-faithful.
                            if let Some(Value::String(text)) = block.get("text") {
                                text_content.push_str(text);
                            }
                        } else if kind == Some(CLAUDE_BLOCK_TOOL_USE) {
                            tool_uses.push(json!({
                                "toolUseId": block.get("id").cloned().unwrap_or(Value::Null),
                                "name": block.get("name").cloned().unwrap_or(Value::Null),
                                "input": block.get("input").filter(|v| js_truthy(v)).cloned().unwrap_or_else(|| json!({})),
                            }));
                        }
                    }
                }
                _ => {}
            }
            if !text_content.is_empty() {
                pending_assistant_content.push(text_content);
            }

            if !tool_uses.is_empty() {
                if let Some(message) = flush_pending(
                    current_role.as_deref(),
                    &mut history,
                    &mut pending_user_content,
                    &mut pending_assistant_content,
                    &mut pending_tool_results,
                    &mut pending_images,
                    model,
                ) {
                    current_message = Some(message);
                }
                if let Some(last) = history.last_mut() {
                    if last.get("assistantResponseMessage").is_some_and(js_truthy) {
                        if let Some(assistant) = last
                            .get_mut("assistantResponseMessage")
                            .and_then(Value::as_object_mut)
                        {
                            assistant.insert("toolUses".into(), Value::Array(tool_uses));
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
            model,
        ) {
            current_message = Some(message);
        }
    }

    finalize_history(history, current_message, model)
}

/// `extractClaudeSystemText(system)`.
pub fn extract_claude_system_text(system: Option<&Value>) -> String {
    match system {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => text.clone(),
                other => other
                    .get("text")
                    .filter(|v| js_truthy(v))
                    .map(js_number_core::js_string)
                    .unwrap_or_default(),
            })
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// `claudeToKiroRequest(model, body, stream, credentials)`.
pub fn claude_to_kiro_request(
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
    // `body.max_tokens || 32000` — a present-but-falsy value falls back too.
    let max_tokens = match body.get("max_tokens").filter(|v| js_truthy(v)) {
        Some(value) => value.clone(),
        None => json!(KIRO_MAX_TOKENS),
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
    let (history, current_message) = convert_claude_messages_to_kiro(messages, &upstream_model);

    // api_key / idc / external_idp carry an account-specific profile; the shared
    // default ARN belongs to another account (403 "bearer token invalid"), so
    // they fall back to "" — never the default. OAuth/social keep the default.
    let account_bound = matches!(
        state.auth_method,
        Some("api_key") | Some("idc") | Some("external_idp")
    );
    let profile_arn = match (state.profile_arn, account_bound) {
        (Some(resolved), _) => resolved.to_string(),
        (None, true) => String::new(),
        (None, false) => resolve_default_profile_arn(state.auth_method).to_string(),
    };

    // The system prompt travels inside the first user turn's content; a
    // top-level `systemPrompt` is rejected by CodeWhisperer.
    let timestamp = format_ms_timestamp(state.now_ms);
    let mut system_sections: Vec<String> = Vec::new();
    if let Some(budget) = thinking_budget {
        if !uses_native_gpt_effort {
            system_sections.push(build_thinking_system_prefix(Some(&json!(budget))));
        }
    }
    if agentic {
        system_sections.push(KIRO_AGENTIC_SYSTEM_PROMPT.to_string());
    }
    let system_instruction = extract_claude_system_text(body.get("system"));
    if !system_instruction.is_empty() {
        system_sections.push(system_instruction);
    }
    let system_prompt = system_sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let current_time_context = format!("[Context: Current time is {timestamp}]");
    let content_prefix = [system_prompt.clone(), current_time_context.clone()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    let identity = resolve_kiro_session(state, body);
    let conversation_id = identity.session_id.clone();
    state.sessions.resolve_continuation_id(
        Some(&conversation_id),
        state.connection_id,
        "kiro",
        identity.ephemeral,
        state.uuid,
    );

    let replay = state.replay_store.apply(
        &utils_core::kiro_session_replay::KiroReplayInput {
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

    let canonical = canonicalize_kiro_conversation(
        Some(&Value::Array(replay.history)),
        Some(&replay.current_message),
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

    // Key order is the source's: content, modelId, origin, context, images.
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
    if let Some(context) = current_user
        .get("userInputMessageContext")
        .filter(|v| js_truthy(v))
    {
        current_out.insert("userInputMessageContext".into(), context.clone());
    }
    // No emptiness guard here: the source spreads any truthy `images`.
    if let Some(images) = current_user.get("images").filter(|v| js_truthy(v)) {
        current_out.insert("images".into(), images.clone());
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
    if !profile_arn.is_empty() {
        payload.insert("profileArn".into(), Value::String(profile_arn));
    }
    if let Some(fields) = additional_fields {
        payload.insert("additionalModelRequestFields".into(), fields);
    }

    let temperature_present = body.get("temperature").is_some();
    let top_p_present = body.get("top_p").is_some();
    if js_truthy(&max_tokens) || temperature_present || top_p_present {
        let mut inference = Map::new();
        if js_truthy(&max_tokens) {
            inference.insert("maxTokens".into(), max_tokens);
        }
        if temperature_present {
            if let Some(value) = body.get("temperature") {
                inference.insert("temperature".into(), value.clone());
            }
        }
        if top_p_present {
            if let Some(value) = body.get("top_p") {
                inference.insert("topP".into(), value.clone());
            }
        }
        payload.insert("inferenceConfig".into(), Value::Object(inference));
    }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::openai_to_kiro::KiroRequestState;
    use utils_core::kiro_session_replay::KiroSessionStore;
    use utils_core::session_manager::SessionStore;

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
        claude_to_kiro_request(&json!(model), &body, &mut state)
    }

    fn payload(model: &str, body: Value) -> Value {
        run(model, body, None, None)
            .body
            .expect("valid conversation")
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
        let current_keys: Vec<&str> = out["conversationState"]["currentMessage"]
            ["userInputMessage"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(current_keys, ["content", "modelId", "origin"]);
    }

    #[test]
    fn max_tokens_comes_from_the_body_and_falls_back_when_falsy() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": "q"}], "max_tokens": 512}),
        );
        assert_eq!(out["inferenceConfig"], json!({"maxTokens": 512}));

        // `|| 32000` — a present-but-zero value falls back too.
        let zero = payload(
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "user", "content": "q"}], "max_tokens": 0}),
        );
        assert_eq!(zero["inferenceConfig"], json!({"maxTokens": 32000}));
    }

    /// The converter on its own, before replay and the canonicalizer rewrite
    /// tool turns. Most message-shape assertions belong here.
    fn convert(messages: Value) -> (Value, Value) {
        let (history, current) =
            convert_claude_messages_to_kiro(messages.as_array().unwrap(), &json!("m"));
        (Value::Array(history), current)
    }

    #[test]
    fn the_system_prompt_is_folded_into_the_content_prefix() {
        let out = payload(
            "claude-sonnet-4.5",
            json!({
                "system": [{"type": "text", "text": "a"}, "b", {"text": "c"}],
                "messages": [{"role": "user", "content": "q"}],
            }),
        );
        // The replay layer prefixes the system text onto the current turn.
        let content = out["conversationState"]["currentMessage"]["userInputMessage"]["content"]
            .as_str()
            .unwrap();
        assert!(content.starts_with("a\nb\nc\n\n"), "{content}");
        assert!(content.ends_with("\n\nq"), "{content}");
    }

    #[test]
    fn a_tool_result_with_only_an_image_becomes_a_placeholder() {
        let (_, current) = convert(json!([{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": [
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QQ=="}},
            ]},
        ]}]));
        let user = &current["userInputMessage"];
        assert_eq!(
            user["userInputMessageContext"]["toolResults"][0]["content"][0]["text"],
            json!("(image attached)")
        );
        assert_eq!(
            user["images"][0],
            json!({"format": "png", "source": {"bytes": "QQ=="}})
        );
    }

    #[test]
    fn a_tool_result_with_no_representable_content_is_stringified() {
        let (_, current) = convert(json!([{"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "weird"}]},
        ]}]));
        assert_eq!(
            current["userInputMessage"]["userInputMessageContext"]["toolResults"][0]["content"][0]
                ["text"],
            json!("[{\"type\":\"weird\"}]")
        );
    }

    #[test]
    fn tool_use_blocks_become_tool_uses_on_the_assistant_turn() {
        let (history, _) = convert(json!([
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": [
                {"type": "text", "text": "calling"},
                {"type": "tool_use", "id": "tu1", "name": "f", "input": {"a": 1}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu1", "content": "ok"},
            ]},
        ]));
        let assistant = history
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["assistantResponseMessage"]["toolUses"].is_array())
            .expect("tool uses");
        assert_eq!(
            assistant["assistantResponseMessage"]["toolUses"][0],
            json!({"toolUseId": "tu1", "name": "f", "input": {"a": 1}})
        );
    }

    #[test]
    fn account_bound_auth_never_uses_the_shared_default_arn() {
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
    }

    #[test]
    fn the_agentic_and_thinking_suffixes_are_stripped_upstream() {
        let out = run(
            "claude-sonnet-4.5-thinking-agentic",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            None,
            None,
        );
        assert_eq!(out.upstream_model, json!("claude-sonnet-4.5"));
    }

    #[test]
    fn tool_name_renames_are_reported_in_reverse() {
        let out = run(
            "claude-sonnet-4.5",
            json!({
                "messages": [{"role": "user", "content": "q"}],
                "tools": [{"name": "mcp.a/b", "input_schema": {"type": "object"}}],
            }),
            None,
            None,
        );
        assert_eq!(
            out.tool_name_map,
            Some(vec![("mcp_a_b".to_string(), "mcp.a/b".to_string())])
        );
    }

    #[test]
    fn consecutive_user_turns_join_then_trim_once() {
        // Each string is pushed verbatim; the join is trimmed only at flush.
        let (history, _) = convert(json!([
            {"role": "user", "content": "  a  "},
            {"role": "user", "content": " b "},
            {"role": "assistant", "content": "r"},
            {"role": "user", "content": "c"},
        ]));
        assert_eq!(
            history[0]["userInputMessage"]["content"],
            json!("a  \n\n b")
        );
    }

    #[test]
    fn extract_system_text_matches_the_source() {
        assert_eq!(extract_claude_system_text(None), "");
        assert_eq!(extract_claude_system_text(Some(&Value::Null)), "");
        assert_eq!(extract_claude_system_text(Some(&json!("s"))), "s");
        assert_eq!(
            extract_claude_system_text(Some(&json!([{"text": "x"}, "", {"text": ""}]))),
            "x"
        );
        // A non-string, non-array value yields "".
        assert_eq!(extract_claude_system_text(Some(&json!(5))), "");
    }

    #[test]
    fn assistant_text_blocks_concatenate_with_no_separator() {
        let (history, _) = convert(json!([
            {"role": "user", "content": "q"},
            {"role": "assistant", "content": [
                {"type": "text", "text": "ab"},
                {"type": "text", "text": "cd"},
            ]},
            {"role": "user", "content": "next"},
        ]));
        let assistant = history
            .as_array()
            .unwrap()
            .iter()
            .find_map(|t| t["assistantResponseMessage"]["content"].as_str())
            .expect("assistant turn");
        assert_eq!(assistant, "abcd");
    }
}
