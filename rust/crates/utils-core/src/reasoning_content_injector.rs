//! Port of `open-sse/utils/reasoningContentInjector.js`.
//!
//! Some thinking-mode providers (DeepSeek, Kimi, MiniMax) require
//! `reasoning_content` to be echoed back on assistant messages. Clients in
//! OpenAI format do not send it, so a one-space placeholder is injected to
//! satisfy upstream validation.
//!
//! # Injected dependency
//!
//! `providerRuleFor(provider)` reads `PROVIDERS[provider].reasoningInject` from
//! the provider registry, which is **not** ported yet (`MIGRATION_PLAN.md` w1).
//! The rule is a parameter here instead, so this module has no registry
//! dependency at all. The caller passes `reasoningInject` for its provider:
//!
//! | provider | `reasoningInject` |
//! |---|---|
//! | deepseek, minimax, minimax-cn, opencode | `scope: "all"` |
//! | any provider without the field | `None` |
//!
//! Measured against `open-sse/config/providers.js` (106 providers, 4 carry the
//! field). The crosscheck enumerates the table from the live registry rather
//! than trusting this list.
//!
//! # Parity notes
//!
//! - `providerRule || modelRule` — the registry rule wins when present, even if
//!   it is `scope: "all"` and the model rule would say `toolCalls`.
//! - The DeepSeek V4 Pro alias runs **before** the rule, and only when
//!   `provider === "deepseek"`.
//! - `applyRule` returns the body untouched when `body.messages` is missing, and
//!   rebuilds the array (new object per injected message) when it is present.

use serde_json::{json, Map, Value};

/// `PLACEHOLDER`.
pub const PLACEHOLDER: &str = " ";

/// The `reasoningInject` shape from a provider's registry entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectScope {
    /// Only assistant messages carrying tool calls.
    ToolCalls,
    /// Every assistant message without reasoning content.
    All,
}

impl InjectScope {
    pub fn as_str(self) -> &'static str {
        match self {
            InjectScope::ToolCalls => "toolCalls",
            InjectScope::All => "all",
        }
    }

    /// Parse the registry's `scope` field; anything else is no rule.
    pub fn parse_scope(scope: &str) -> Option<Self> {
        match scope {
            "toolCalls" => Some(InjectScope::ToolCalls),
            "all" => Some(InjectScope::All),
            _ => None,
        }
    }
}

/// The `reasoningInject` object from a registry entry, if it has one.
pub fn provider_rule(reasoning_inject: Option<&Value>) -> Option<InjectScope> {
    let scope = reasoning_inject?.get("scope")?.as_str()?;
    InjectScope::parse_scope(scope)
}

/// `MODEL_RULES` — matched in order against the model id.
pub fn model_rule(model: Option<&str>) -> Option<InjectScope> {
    static KIMI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static DEEPSEEK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let model = model.unwrap_or("");
    // `/^kimi-/i`
    let kimi = KIMI.get_or_init(|| regex::Regex::new("(?i)^kimi-").expect("static regex"));
    if kimi.is_match(model) {
        return Some(InjectScope::ToolCalls);
    }
    // `/deepseek/i`
    let deepseek =
        DEEPSEEK.get_or_init(|| regex::Regex::new("(?i)deepseek").expect("static regex"));
    if deepseek.is_match(model) {
        return Some(InjectScope::All);
    }
    None
}

/// `DEEPSEEK_V4_PRO_ALIASES`.
const DEEPSEEK_V4_PRO: &str = "deepseek-v4-pro";

fn deepseek_v4_pro_alias(model: Option<&str>) -> Option<(&'static str, Option<&'static str>)> {
    match model? {
        "deepseek-v4-pro-max" => Some(("enabled", Some("max"))),
        "deepseek-v4-pro-none" => Some(("disabled", None)),
        _ => None,
    }
}

/// `shouldInject(message, scope)`.
fn should_inject(message: &Value, scope: InjectScope) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    // `typeof rc === "string" && rc.length > 0` — a non-string truthy value
    // (number, object) still gets a placeholder.
    let has_string_reasoning = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    if has_string_reasoning {
        return false;
    }
    match scope {
        InjectScope::ToolCalls => message
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty()),
        InjectScope::All => true,
    }
}

/// `applyRule(body, rule)`.
fn apply_rule(body: &Value, rule: Option<InjectScope>) -> Value {
    let Some(rule) = rule else {
        return body.clone();
    };
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return body.clone();
    };
    let mapped: Vec<Value> = messages
        .iter()
        .map(|message| {
            if !should_inject(message, rule) {
                return message.clone();
            }
            let mut injected = match message {
                Value::Object(map) => map.clone(),
                _ => Map::new(),
            };
            injected.insert("reasoning_content".into(), json!(PLACEHOLDER));
            Value::Object(injected)
        })
        .collect();
    // `{ ...body, messages }` — `messages` keeps its position if the source
    // object had it there; `serde_json`'s preserve_order keeps that.
    let mut next = match body {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    next.insert("messages".into(), Value::Array(mapped));
    Value::Object(next)
}

/// `applyDeepSeekV4ProAlias({ provider, model, body })`.
fn apply_deepseek_v4_pro_alias(provider: &str, model: Option<&str>, body: &Value) -> Value {
    let Some((thinking_type, effort)) = deepseek_v4_pro_alias(model) else {
        return body.clone();
    };
    if provider != "deepseek" || !body.is_object() {
        return body.clone();
    }

    let mut next = match body {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    next.insert("model".into(), json!(DEEPSEEK_V4_PRO));

    // `extra_body: { ...(body.extra_body || {}), thinking: { ...(body.extra_body?.thinking || {}), type } }`
    let mut extra_body = match body.get("extra_body") {
        Some(Value::Object(map)) if !map.is_empty() => map.clone(),
        // `...(null || {})` and `...(true || {})` both yield nothing usable.
        _ => Map::new(),
    };
    let mut thinking = match body
        .get("extra_body")
        .and_then(|extra| extra.get("thinking"))
    {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    thinking.insert("type".into(), json!(thinking_type));
    extra_body.insert("thinking".into(), Value::Object(thinking));
    next.insert("extra_body".into(), Value::Object(extra_body));

    match effort {
        Some(effort) => {
            next.insert("reasoning_effort".into(), json!(effort));
        }
        None => {
            // `delete nextBody.reasoning_effort`
            next.shift_remove("reasoning_effort");
        }
    }

    Value::Object(next)
}

/// `injectReasoningContent({ provider, model, body })`.
pub fn inject_reasoning_content(
    provider: Option<&str>,
    model: Option<&str>,
    body: &Value,
    reasoning_inject: Option<&Value>,
) -> Value {
    let provider = provider.unwrap_or("");
    let rule = provider_rule(reasoning_inject).or_else(|| model_rule(model));
    let next_body = apply_deepseek_v4_pro_alias(provider, model, body);
    apply_rule(&next_body, rule)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(role: &str) -> Value {
        json!({ "role": role, "content": "x" })
    }

    #[test]
    fn a_provider_rule_wins_over_the_model_rule() {
        // The registry says "all" for minimax; Kimi's model rule would say
        // "toolCalls", but the provider rule is checked first.
        let body = json!({ "messages": [plain("assistant")] });
        let rule = json!({ "scope": "all" });
        let out = inject_reasoning_content(Some("minimax"), Some("kimi-k2"), &body, Some(&rule));
        assert_eq!(out["messages"][0]["reasoning_content"], json!(PLACEHOLDER));
    }

    #[test]
    fn a_model_rule_applies_when_the_provider_has_none() {
        let body = json!({ "messages": [plain("assistant")] });
        let out = inject_reasoning_content(Some("custom"), Some("deepseek-v3"), &body, None);
        assert_eq!(out["messages"][0]["reasoning_content"], json!(PLACEHOLDER));
    }

    #[test]
    fn the_kimi_rule_only_touches_messages_with_tool_calls() {
        let body = json!({ "messages": [
            plain("assistant"),
            { "role": "assistant", "tool_calls": [{ "id": "1" }] },
        ]});
        let out = inject_reasoning_content(Some("other"), Some("kimi-k2"), &body, None);
        assert!(out["messages"][0].get("reasoning_content").is_none());
        assert_eq!(out["messages"][1]["reasoning_content"], json!(PLACEHOLDER));
    }

    #[test]
    fn existing_string_reasoning_content_is_kept() {
        let body = json!({ "messages": [
            { "role": "assistant", "reasoning_content": "thinking" },
        ]});
        let out = inject_reasoning_content(Some("deepseek"), Some("deepseek-v3"), &body, None);
        assert_eq!(out["messages"][0]["reasoning_content"], json!("thinking"));
    }

    #[test]
    fn an_empty_string_reasoning_content_is_replaced() {
        let body = json!({ "messages": [
            { "role": "assistant", "reasoning_content": "" },
        ]});
        let out = inject_reasoning_content(Some("deepseek"), Some("deepseek-v3"), &body, None);
        assert_eq!(out["messages"][0]["reasoning_content"], json!(PLACEHOLDER));
    }

    #[test]
    fn a_non_string_reasoning_content_is_replaced() {
        // `typeof rc === "string"` fails for a number, so it is overwritten.
        let body = json!({ "messages": [
            { "role": "assistant", "reasoning_content": 42 },
        ]});
        let out = inject_reasoning_content(Some("deepseek"), Some("deepseek-v3"), &body, None);
        assert_eq!(out["messages"][0]["reasoning_content"], json!(PLACEHOLDER));
    }

    #[test]
    fn user_messages_are_never_touched() {
        let body = json!({ "messages": [plain("user")] });
        let out = inject_reasoning_content(Some("deepseek"), None, &body, None);
        assert!(out["messages"][0].get("reasoning_content").is_none());
    }

    #[test]
    fn a_body_without_messages_is_returned_unchanged() {
        let body = json!({ "model": "x" });
        let out = inject_reasoning_content(Some("deepseek"), None, &body, None);
        assert_eq!(out, body);
    }

    #[test]
    fn the_deepseek_v4_pro_max_alias_sets_model_thinking_and_effort() {
        let body = json!({
            "model": "deepseek-v4-pro-max",
            "extra_body": { "thinking": { "keep": true }, "other": 1 },
            "reasoning_effort": "low",
        });
        let out =
            inject_reasoning_content(Some("deepseek"), Some("deepseek-v4-pro-max"), &body, None);
        assert_eq!(out["model"], json!("deepseek-v4-pro"));
        assert_eq!(out["extra_body"]["thinking"]["type"], json!("enabled"));
        assert_eq!(out["extra_body"]["thinking"]["keep"], json!(true));
        assert_eq!(out["extra_body"]["other"], json!(1));
        assert_eq!(out["reasoning_effort"], json!("max"));
    }

    #[test]
    fn the_deepseek_v4_pro_none_alias_deletes_reasoning_effort() {
        let body = json!({ "model": "deepseek-v4-pro-none", "reasoning_effort": "low" });
        let out =
            inject_reasoning_content(Some("deepseek"), Some("deepseek-v4-pro-none"), &body, None);
        assert_eq!(out["model"], json!("deepseek-v4-pro"));
        assert_eq!(out["extra_body"]["thinking"]["type"], json!("disabled"));
        assert!(out.get("reasoning_effort").is_none(), "key deleted");
    }

    #[test]
    fn the_alias_needs_the_deepseek_provider() {
        let body = json!({ "model": "deepseek-v4-pro-max" });
        let out =
            inject_reasoning_content(Some("openrouter"), Some("deepseek-v4-pro-max"), &body, None);
        // Model rewritten only by the alias, which did not run.
        assert_eq!(out["model"], json!("deepseek-v4-pro-max"));
        assert!(out.get("extra_body").is_none());
    }

    #[test]
    fn the_alias_runs_before_the_rule_so_messages_still_get_reasoning() {
        let body = json!({ "model": "deepseek-v4-pro-max", "messages": [plain("assistant")] });
        let out =
            inject_reasoning_content(Some("deepseek"), Some("deepseek-v4-pro-max"), &body, None);
        assert_eq!(out["messages"][0]["reasoning_content"], json!(PLACEHOLDER));
        assert_eq!(out["model"], json!("deepseek-v4-pro"));
    }

    #[test]
    fn an_unknown_scope_is_no_rule() {
        assert_eq!(provider_rule(Some(&json!({"scope": "weird"}))), None);
        assert_eq!(provider_rule(Some(&json!({}))), None);
        assert_eq!(provider_rule(None), None);
    }
}
