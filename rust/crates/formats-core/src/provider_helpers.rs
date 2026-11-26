//! Port of the transport-free helpers in `open-sse/services/provider.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `resolveOpenAICompatibleApiType(provider, credentials)` | [`resolve_openai_compatible_api_type`] |
//! | `isLastMessageFromUser(body)` | [`is_last_message_from_user`] |
//! | `hasThinkingConfig(body)` | [`has_thinking_config`] |
//! | `normalizeThinkingConfig(body)` | [`normalize_thinking_config`] |
//!
//! `isOpenAICompatible` / `isAnthropicCompatible` are module-private in the
//! source; their rule is exposed here as [`is_openai_compatible`] and
//! [`is_anthropic_compatible`] because `getTargetFormat` needs it.
//!
//! # What is not here
//!
//! `getTargetFormat`, `resolveTransport` and `getProviderConfig` read
//! `PROVIDERS[...]` — the provider registry, which is not ported. They stay
//! behind until it is; none of the functions below touches it.

use serde_json::Value;

/// `OPENAI_COMPAT_BASE`.
pub const OPENAI_COMPAT_BASE: &str = "https://api.openai.com/v1";

/// `ANTHROPIC_COMPAT_BASE`.
pub const ANTHROPIC_COMPAT_BASE: &str = "https://api.anthropic.com/v1";

const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";

/// `isOpenAICompatible(provider)` — `typeof provider === "string" && startsWith`.
pub fn is_openai_compatible(provider: Option<&Value>) -> bool {
    provider
        .and_then(Value::as_str)
        .is_some_and(|text| text.starts_with(OPENAI_COMPATIBLE_PREFIX))
}

/// `isAnthropicCompatible(provider)`.
pub fn is_anthropic_compatible(provider: Option<&Value>) -> bool {
    provider
        .and_then(Value::as_str)
        .is_some_and(|text| text.starts_with(ANTHROPIC_COMPATIBLE_PREFIX))
}

/// `resolveOpenAICompatibleApiType(provider, credentials)`.
///
/// The stored `apiType` is authoritative only for the two exact strings `"chat"`
/// and `"responses"`; anything else (including `"Chat"`, `null`, or a number)
/// falls through to the node-id substring rule. `provider.includes("responses")`
/// is a plain, case-sensitive substring test, so a node id may carry it anywhere.
pub fn resolve_openai_compatible_api_type(
    provider: Option<&Value>,
    credentials: Option<&Value>,
) -> &'static str {
    let stored = credentials
        .and_then(|c| c.get("providerSpecificData"))
        .and_then(|data| data.get("apiType"));
    match stored.and_then(Value::as_str) {
        Some("chat") => return "chat",
        Some("responses") => return "responses",
        _ => {}
    }
    match provider.and_then(Value::as_str) {
        Some(text) if text.contains("responses") => "responses",
        _ => "chat",
    }
}

/// `isLastMessageFromUser(body)`.
///
/// `body.messages || body.contents` picks the container, then `!messages?.length`
/// tests the JS `length`: an empty array, an empty string, a number or an object
/// all answer `true`, while a **non-empty string** answers `false` (its length is
/// non-zero and `lastMsg?.role` reads a character's property). Measured against
/// the source, including the string shapes.
pub fn is_last_message_from_user(body: &Value) -> bool {
    let container = body
        .get("messages")
        .filter(|value| js_truthy(value))
        .or_else(|| body.get("contents"));

    // `!messages?.length`
    match container {
        None
        | Some(Value::Null)
        | Some(Value::Number(_))
        | Some(Value::Bool(_))
        | Some(Value::Object(_)) => true,
        // A string has a length; `lastMsg` is then a character, whose `role`
        // is always undefined.
        Some(Value::String(text)) => text.is_empty(),
        Some(Value::Array(items)) => match items.last() {
            Some(last) => last.get("role").and_then(Value::as_str) == Some("user"),
            None => true,
        },
    }
}

/// `hasThinkingConfig(body)`.
pub fn has_thinking_config(body: &Value) -> bool {
    body.get("reasoning_effort").is_some_and(js_truthy)
        || body
            .get("thinking")
            .and_then(|thinking| thinking.get("type"))
            .and_then(Value::as_str)
            == Some("enabled")
}

/// `normalizeThinkingConfig(body)` — mutates in place and returns the body.
///
/// The rule: keep `thinking` when the last message is from the user **or** is a
/// `tool` role (an OpenAI tool result continues a user turn, so its thinking
/// intent must survive). Otherwise the key is deleted. The source re-reads the
/// last message rather than trusting `isLastMessageFromUser`, which is why a
/// `contents`-only body — where the first check returns `true` — never deletes.
pub fn normalize_thinking_config(body: &mut Value) -> &mut Value {
    let last_message = body
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.last());
    let last_is_tool = last_message
        .and_then(|message| message.get("role"))
        .and_then(Value::as_str)
        == Some("tool");
    if !is_last_message_from_user(body) && !last_is_tool {
        if let Some(map) = body.as_object_mut() {
            map.shift_remove("thinking");
        }
    }
    body
}

fn js_truthy(value: &Value) -> bool {
    match value {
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
    use serde_json::json;

    #[test]
    fn the_compat_prefixes_are_exact_and_case_sensitive() {
        assert!(is_openai_compatible(Some(&json!(
            "openai-compatible-chat-1"
        ))));
        assert!(!is_openai_compatible(Some(&json!(
            "OpenAI-compatible-chat"
        ))));
        assert!(!is_openai_compatible(Some(&json!("openai"))));
        assert!(!is_openai_compatible(None));
        assert!(!is_openai_compatible(Some(&json!(5))));
        assert!(is_anthropic_compatible(Some(&json!(
            "anthropic-compatible-x"
        ))));
        assert!(!is_anthropic_compatible(Some(&json!("anthropic"))));
    }

    #[test]
    fn a_stored_api_type_is_authoritative_only_for_the_two_exact_strings() {
        let creds = |stored: Value| json!({"providerSpecificData": {"apiType": stored}});
        assert_eq!(
            resolve_openai_compatible_api_type(
                Some(&json!("openai-compatible-responses-x")),
                Some(&creds(json!("chat")))
            ),
            "chat",
            "the stored value wins over the node id"
        );
        assert_eq!(
            resolve_openai_compatible_api_type(
                Some(&json!("openai-compatible-chat-x")),
                Some(&creds(json!("responses")))
            ),
            "responses"
        );
        // Anything else falls through.
        for stored in [json!("Chat"), json!(null), json!(5), json!([1])] {
            assert_eq!(
                resolve_openai_compatible_api_type(
                    Some(&json!("openai-compatible-responses-x")),
                    Some(&creds(stored.clone()))
                ),
                "responses",
                "{stored} is not authoritative"
            );
        }
    }

    #[test]
    fn the_node_id_substring_is_case_sensitive_and_position_free() {
        assert_eq!(
            resolve_openai_compatible_api_type(
                Some(&json!("openai-compatible-responses-abc")),
                None
            ),
            "responses"
        );
        assert_eq!(
            resolve_openai_compatible_api_type(Some(&json!("x-responses-y")), None),
            "responses"
        );
        assert_eq!(
            resolve_openai_compatible_api_type(Some(&json!("openai-compatible-RESPONSES")), None),
            "chat"
        );
        assert_eq!(
            resolve_openai_compatible_api_type(Some(&json!("openai-compatible-chat")), None),
            "chat"
        );
        assert_eq!(resolve_openai_compatible_api_type(None, None), "chat");
        assert_eq!(
            resolve_openai_compatible_api_type(Some(&json!(5)), None),
            "chat"
        );
    }

    #[test]
    fn credentials_without_the_nested_field_fall_through() {
        assert_eq!(
            resolve_openai_compatible_api_type(
                Some(&json!("openai-compatible-responses-1")),
                Some(&json!({"providerSpecificData": {}}))
            ),
            "responses"
        );
        assert_eq!(
            resolve_openai_compatible_api_type(Some(&json!("p")), Some(&json!({}))),
            "chat"
        );
    }

    #[test]
    fn an_empty_or_absent_message_list_counts_as_user_last() {
        assert!(is_last_message_from_user(&json!({})));
        assert!(is_last_message_from_user(&json!({"messages": []})));
        assert!(is_last_message_from_user(&json!({"contents": []})));
        assert!(is_last_message_from_user(
            &json!({"messages": [{"role": "user"}]})
        ));
        assert!(!is_last_message_from_user(
            &json!({"messages": [{"role": "assistant"}]})
        ));
    }

    #[test]
    fn an_empty_messages_array_wins_over_contents() {
        // `body.messages || body.contents`: `[]` is truthy in JS.
        let body = json!({"messages": [], "contents": [{"role": "assistant"}]});
        assert!(
            is_last_message_from_user(&body),
            "messages array is used, and it is empty"
        );
    }

    #[test]
    fn contents_is_used_when_messages_is_absent() {
        let body = json!({"contents": [{"role": "user"}, {"role": "assistant"}]});
        assert!(!is_last_message_from_user(&body));
    }

    #[test]
    fn a_non_empty_string_messages_field_is_not_user_last() {
        // `!messages?.length` is false for a non-empty string, and `lastMsg` is
        // then a character whose `role` is undefined. Measured, not inferred.
        assert!(!is_last_message_from_user(&json!({"messages": "abc"})));
        assert!(is_last_message_from_user(&json!({"messages": ""})));
        // Other non-array shapes have no meaningful length.
        assert!(is_last_message_from_user(&json!({"messages": 5})));
        assert!(is_last_message_from_user(&json!({"messages": {"a": 1}})));
    }

    #[test]
    fn thinking_config_detection_matches_the_source() {
        assert!(has_thinking_config(&json!({"reasoning_effort": "high"})));
        assert!(!has_thinking_config(&json!({"reasoning_effort": ""})));
        assert!(!has_thinking_config(&json!({"reasoning_effort": null})));
        assert!(has_thinking_config(
            &json!({"thinking": {"type": "enabled"}})
        ));
        assert!(!has_thinking_config(
            &json!({"thinking": {"type": "disabled"}})
        ));
        assert!(!has_thinking_config(&json!({})));
    }

    #[test]
    fn thinking_is_deleted_only_for_a_non_tool_non_user_last_turn() {
        let mut assistant_last = json!({
            "thinking": {"type": "enabled"},
            "messages": [{"role": "user"}, {"role": "assistant"}],
        });
        normalize_thinking_config(&mut assistant_last);
        assert!(assistant_last.get("thinking").is_none(), "deleted");

        // A tool-role last message keeps it.
        let mut tool_last = json!({
            "thinking": {"type": "enabled"},
            "messages": [{"role": "assistant"}, {"role": "tool"}],
        });
        normalize_thinking_config(&mut tool_last);
        assert_eq!(tool_last["thinking"], json!({"type": "enabled"}));

        // A user-last turn keeps it.
        let mut user_last = json!({
            "thinking": {"type": "enabled"},
            "messages": [{"role": "user"}],
        });
        normalize_thinking_config(&mut user_last);
        assert_eq!(user_last["thinking"], json!({"type": "enabled"}));
    }

    #[test]
    fn a_contents_only_body_still_deletes_thinking() {
        // Measured against the live source: `body.messages?.[...]` is
        // `undefined`, so the last role is not "tool"; `isLastMessageFromUser`
        // then reads `contents`, whose last entry is `role: "model"` — not
        // `"user"` — so the guard fires and `thinking` goes.
        let mut body = json!({
            "thinking": {"type": "enabled"},
            "contents": [{"role": "model"}],
        });
        normalize_thinking_config(&mut body);
        assert!(body.get("thinking").is_none());

        // A user-last `contents` keeps it.
        let mut user_last = json!({
            "thinking": {"type": "enabled"},
            "contents": [{"role": "user"}],
        });
        normalize_thinking_config(&mut user_last);
        assert_eq!(user_last["thinking"], json!({"type": "enabled"}));
    }

    #[test]
    fn normalizing_an_absent_thinking_key_is_a_no_op() {
        let mut body = json!({"messages": [{"role": "assistant"}]});
        let before = body.clone();
        normalize_thinking_config(&mut body);
        assert_eq!(body, before);
    }
}
