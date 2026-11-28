//! Port of `src/shared/constants/providers.js` — the UI-facing provider map and
//! the category lists the routes classify credentials against (ADR-133).
//!
//! `tables::PROVIDERS` is the *transport* view (`open-sse/providers/index.js`);
//! this module is the *UI* view built from the same registry entries. The two are
//! kept apart on purpose: an executor must not start depending on display copy,
//! and a route must not depend on transport quirks.

use serde_json::Value;

use crate::ui_tables;

/// `AI_PROVIDERS[id]` — the whole UI entry, as the JS builds it.
pub fn ai_provider(id: &str) -> Option<Value> {
    ui_tables::AI_PROVIDERS
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, t)| serde_json::from_str(t).expect("generated UI JSON is valid"))
}

/// `AI_PROVIDERS` as an ordered JSON object.
pub fn ai_providers_json() -> Value {
    let mut out = serde_json::Map::new();
    for (id, t) in ui_tables::AI_PROVIDERS {
        out.insert(
            (*id).to_string(),
            serde_json::from_str(t).expect("generated UI JSON is valid"),
        );
    }
    Value::Object(out)
}

/// `AI_PROVIDERS[id]?.name`.
pub fn provider_name(id: &str) -> Option<String> {
    ai_provider(id)?
        .get("name")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `OPENAI_COMPATIBLE_PREFIX`.
pub const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";
/// `ANTHROPIC_COMPATIBLE_PREFIX`.
pub const ANTHROPIC_COMPATIBLE_PREFIX: &str = "anthropic-compatible-";
/// `CUSTOM_EMBEDDING_PREFIX`.
pub const CUSTOM_EMBEDDING_PREFIX: &str = "custom-embedding-";

/// `isOpenAICompatibleProvider`.
pub fn is_openai_compatible(provider_id: &str) -> bool {
    provider_id.starts_with(OPENAI_COMPATIBLE_PREFIX)
}

/// `isAnthropicCompatibleProvider`.
pub fn is_anthropic_compatible(provider_id: &str) -> bool {
    provider_id.starts_with(ANTHROPIC_COMPATIBLE_PREFIX)
}

/// `isCustomEmbeddingProvider`.
pub fn is_custom_embedding(provider_id: &str) -> bool {
    provider_id.starts_with(CUSTOM_EMBEDDING_PREFIX)
}

fn in_list(list: &[&str], id: &str) -> bool {
    list.contains(&id)
}

/// `FREE_TIER_PROVIDERS[id]`.
pub fn is_free_tier(id: &str) -> bool {
    in_list(ui_tables::FREE_TIER_PROVIDERS, id)
}

/// `APIKEY_PROVIDERS[id]`.
pub fn is_apikey_provider(id: &str) -> bool {
    in_list(ui_tables::APIKEY_PROVIDERS, id)
}

/// `WEB_COOKIE_PROVIDERS[id]`.
pub fn is_web_cookie_provider(id: &str) -> bool {
    in_list(ui_tables::WEB_COOKIE_PROVIDERS, id)
}

/// `USAGE_SUPPORTED_PROVIDERS.includes(id)`.
pub fn is_usage_supported(id: &str) -> bool {
    in_list(ui_tables::USAGE_SUPPORTED_PROVIDERS, id)
}

/// `USAGE_APIKEY_PROVIDERS.includes(id)`.
pub fn is_usage_apikey(id: &str) -> bool {
    in_list(ui_tables::USAGE_APIKEY_PROVIDERS, id)
}

/// Index into `USAGE_SUPPORTED_PROVIDERS`, or `usize::MAX` for "not listed" —
/// the order `/api/providers/client?sort=provider` sorts by.
pub fn usage_order(id: &str) -> usize {
    ui_tables::USAGE_SUPPORTED_PROVIDERS
        .iter()
        .position(|p| *p == id)
        .unwrap_or(usize::MAX)
}

/// `AI_PROVIDERS[provider]?.authModes?.includes("apikey")`.
pub fn supports_apikey_mode(id: &str) -> bool {
    ai_provider(id)
        .and_then(|v| v.get("authModes").cloned())
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|modes| modes.iter().any(|m| m.as_str() == Some("apikey")))
}

/// `AI_PROVIDERS[provider]?.apiKeyOptionalWith`.
pub fn api_key_optional_with(id: &str) -> Option<String> {
    ai_provider(id)?
        .get("apiKeyOptionalWith")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `AI_PROVIDERS[provider]?.credentialForm === "aws"`.
pub fn uses_aws_credential_form(id: &str) -> bool {
    ai_provider(id)
        .and_then(|v| {
            v.get("credentialForm")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .as_deref()
        == Some("aws")
}

/// `normalizeProviderId` — exact id, else slug, else name match, else the input.
pub fn normalize_provider_id(provider: &str) -> String {
    let trimmed = provider.trim();
    if ai_provider(trimmed).is_some() {
        return trimmed.to_string();
    }
    let slug: String = {
        let lower = trimmed.to_lowercase();
        let mut s = String::with_capacity(lower.len());
        let mut last_dash = false;
        for c in lower.chars() {
            if c.is_ascii_alphanumeric() {
                s.push(c);
                last_dash = false;
            } else if !last_dash {
                s.push('-');
                last_dash = true;
            }
        }
        s.trim_matches('-').to_string()
    };
    if ai_provider(&slug).is_some() {
        return slug;
    }
    // `Object.values(AI_PROVIDERS).find(entry => entry.name?.toLowerCase() === trimmed.toLowerCase())`
    let wanted = trimmed.to_lowercase();
    for (id, text) in ui_tables::AI_PROVIDERS {
        let entry: Value = serde_json::from_str(text).expect("valid");
        if let Some(name) = entry.get("name").and_then(Value::as_str) {
            if name.to_lowercase() == wanted {
                return entry
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or(id)
                    .to_string();
            }
        }
    }
    trimmed.to_string()
}

/// `getProviderByAlias(aliasOrId)` — matches `provider.alias` or `provider.id`
/// over `Object.values(AI_PROVIDERS)` in insertion order. Returns `null` (here
/// `None`) for anything else; it is **not** the registry alias table, which maps
/// many extra spellings.
pub fn provider_by_alias(alias_or_id: &str) -> Option<Value> {
    for (_, text) in ui_tables::AI_PROVIDERS {
        let entry: Value = serde_json::from_str(text).expect("valid");
        let alias_match = entry.get("alias").and_then(Value::as_str) == Some(alias_or_id);
        let id_match = entry.get("id").and_then(Value::as_str) == Some(alias_or_id);
        if alias_match || id_match {
            return Some(entry);
        }
    }
    None
}

/// `resolveProviderId(aliasOrId)` — the provider id, else the input unchanged.
pub fn resolve_provider_id(alias_or_id: &str) -> String {
    provider_by_alias(alias_or_id)
        .and_then(|v| v.get("id").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| alias_or_id.to_string())
}

/// `getProviderAlias(providerId)` — the alias, else the id unchanged.
pub fn provider_alias(provider_id: &str) -> String {
    ai_provider(provider_id)
        .and_then(|v| v.get("alias").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(|| provider_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_helpers_match_the_source() {
        assert!(is_openai_compatible("openai-compatible-chat-abc"));
        assert!(!is_openai_compatible("openai"));
        assert!(is_anthropic_compatible("anthropic-compatible-x"));
        assert!(is_custom_embedding("custom-embedding-y"));
    }

    #[test]
    fn categories_are_populated() {
        assert!(is_apikey_provider("openai"));
        assert!(is_free_tier("ollama"));
        assert!(
            is_web_cookie_provider("claude-web") || !ui_tables::WEB_COOKIE_PROVIDERS.is_empty()
        );
        assert!(is_usage_supported("codex"));
        assert!(is_usage_apikey("deepseek"));
        assert!(!is_usage_supported("not-a-provider"));
    }

    #[test]
    fn bedrock_uses_aws_credential_form() {
        assert!(uses_aws_credential_form("bedrock"));
        assert_eq!(api_key_optional_with("bedrock").as_deref(), Some("profile"));
        assert!(!uses_aws_credential_form("openai"));
    }

    #[test]
    fn normalize_resolves_id_slug_and_name() {
        assert_eq!(normalize_provider_id("openai"), "openai");
        assert_eq!(normalize_provider_id("  OpenAI  "), "openai");
        // "Open AI" slugs to `open-ai`, which is not an id, and no entry is
        // *named* "open ai" — the source returns the trimmed input unchanged.
        assert_eq!(normalize_provider_id("Open AI"), "Open AI");
        assert_eq!(normalize_provider_id("zzz-unknown"), "zzz-unknown");
    }

    #[test]
    fn alias_resolves_to_provider_entry() {
        let br = provider_by_alias("br").expect("bedrock alias resolves");
        assert_eq!(br.get("name").and_then(Value::as_str), Some("AWS Bedrock"));
    }
}
