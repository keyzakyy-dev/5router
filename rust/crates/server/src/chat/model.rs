//! `src/sse/services/model.js` — model resolution on top of the DB.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseModel` (+ `LOCAL_PROVIDER_ALIASES`) | [`parse_model`] |
//! | `resolveModelAlias` | [`resolve_model_alias`] |
//! | `getModelInfo` | [`ModelResolver::model_info`] |
//! | `getComboModels` | [`ModelResolver::combo_models`] |
//!
//! # Two things the source does that the naive port misses
//!
//! * A **combo name wins over an alias**: `getModelInfo` checks `getComboByName`
//!   before falling back to `getModelInfoCore`, so a combo is never routed to the
//!   provider an alias of the same name would name.
//! * A bare `claude-*` id infers `anthropic`; when no anthropic connection is
//!   active but a Claude OAuth one is, the provider becomes `claude`. That
//!   fallback is `fallbackToClaudeOAuth`.
//!
//! # Provider-node prefixes vs built-in ids
//!
//! A node prefix is user data. The source refuses to let it shadow a built-in
//! provider id or alias (`cf`, `cloudflare-ai`, `openai`, `hf`, …), and so does
//! this port: only non-reserved prefixes reach the node lookup.

use serde_json::Value;

use db_sqlite::Database;

/// `LOCAL_PROVIDER_ALIASES` — this app's own renames, applied on top of the
/// open-sse map.
fn local_provider_alias(alias: &str) -> Option<&'static str> {
    match alias {
        "xmtp" => Some("xiaomi-tokenplan"),
        "xiaomi-tokenplan" => Some("xiaomi-tokenplan"),
        _ => None,
    }
}

/// `RESERVED_PROVIDER_PREFIXES` — every registry id, alias and extra alias, plus
/// the two local renames.
fn is_reserved_prefix(prefix: &str) -> bool {
    if local_provider_alias(prefix).is_some() {
        return true;
    }
    if provider_registry::provider(prefix).is_some() {
        return true;
    }
    // `entry.alias` / `entry.aliases[]` are folded into `ALIAS_TO_PROVIDER_ID`.
    provider_models_core::resolve_provider_alias(prefix) != prefix
        || provider_registry::ids().contains(&prefix)
}

/// `parseModel(modelStr)` with the local alias overlay.
pub fn parse_model(model_str: &str) -> (Option<String>, String, bool) {
    let parsed = provider_models_core::parse_model(Some(model_str));
    let provider = parsed.provider.clone().map(|p| {
        parsed
            .provider_alias
            .as_deref()
            .and_then(local_provider_alias)
            .map(str::to_string)
            .unwrap_or(p)
    });
    (provider, parsed.model.unwrap_or_default(), parsed.is_alias)
}

/// Resolves models against one DB handle so a request reads a consistent view.
pub struct ModelResolver<'a> {
    pub db: &'a Database,
}

impl<'a> ModelResolver<'a> {
    pub fn new(db: &'a Database) -> Self {
        ModelResolver { db }
    }

    /// `getComboModels(modelStr)` — `None` for anything with a `/`, or a combo
    /// with no members.
    pub fn combo_models(&self, model_str: &str) -> Option<Vec<String>> {
        if model_str.contains('/') {
            return None;
        }
        let combo = db_repos::combos::get_combo_by_name(self.db, model_str).ok()??;
        let models = combo.get("models").and_then(Value::as_array)?;
        if models.is_empty() {
            return None;
        }
        Some(
            models
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        )
    }

    /// `resolveModelAlias(alias)`.
    pub fn model_alias(&self, alias: &str) -> Option<(String, String)> {
        let aliases = db_repos::alias::get_model_aliases(self.db).ok()?;
        provider_models_core::resolve_model_alias_from_map(alias, &aliases)
    }

    /// `getModelInfo(modelStr)` — `(provider, model)`; a combo yields
    /// `provider: None`, which the caller turns into combo expansion.
    pub fn model_info(&self, model_str: &str) -> (Option<String>, String) {
        let (provider, model, is_alias) = parse_model(model_str);

        if !is_alias {
            // A node prefix only applies when it is not a built-in id or alias.
            let parsed = provider_models_core::parse_model(Some(model_str));
            let prefix = parsed.provider_alias.clone().unwrap_or_default();
            if !prefix.is_empty() && !is_reserved_prefix(&prefix) {
                for ty in [
                    "openai-compatible",
                    "anthropic-compatible",
                    "custom-embedding",
                ] {
                    if let Ok(nodes) = db_repos::nodes::get_provider_nodes(self.db, Some(ty)) {
                        if let Some(node) = nodes.iter().find(|n| {
                            n.get("prefix").and_then(Value::as_str) == Some(prefix.as_str())
                        }) {
                            if let Some(id) = node.get("id").and_then(Value::as_str) {
                                return (
                                    Some(id.to_string()),
                                    parsed.model.clone().unwrap_or(model),
                                );
                            }
                        }
                    }
                }
            }
            return (provider, model);
        }

        // A combo name wins over an alias of the same name.
        if self.combo_models(&model).is_some() {
            return (None, model);
        }

        let aliases = db_repos::alias::get_model_aliases(self.db)
            .ok()
            .unwrap_or(Value::Null);
        let (provider, resolved) = provider_models_core::model_info_core(Some(model_str), &aliases);
        self.fallback_to_claude_oauth(provider, resolved)
    }

    /// A bare `claude-*` id with no active `anthropic` connection but an active
    /// `claude` OAuth one routes to `claude`.
    fn fallback_to_claude_oauth(
        &self,
        provider: String,
        model: String,
    ) -> (Option<String>, String) {
        if provider != "anthropic" {
            return (Some(provider), model);
        }
        let has_active = |p: &str| {
            db_repos::connections::get_provider_connections(
                self.db,
                &db_repos::connections::ConnFilter {
                    provider: Some(p),
                    is_active: Some(true),
                },
            )
            .map(|v| !v.is_empty())
            .unwrap_or(false)
        };
        if has_active("anthropic") || !has_active("claude") {
            return (Some(provider), model);
        }
        (Some("claude".to_string()), model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_aliases_are_reserved_and_remapped() {
        assert!(is_reserved_prefix("xmtp"));
        assert_eq!(
            parse_model("xmtp/foo").0.as_deref(),
            Some("xiaomi-tokenplan")
        );
    }

    #[test]
    fn provider_model_split_survives_the_overlay() {
        let (provider, model, is_alias) = parse_model("oc/gpt-5");
        assert!(!is_alias);
        assert_eq!(model, "gpt-5");
        assert!(provider.is_some());
    }

    #[test]
    fn builtin_ids_are_reserved() {
        assert!(is_reserved_prefix("openai"));
        assert!(is_reserved_prefix("cf"));
    }
}
