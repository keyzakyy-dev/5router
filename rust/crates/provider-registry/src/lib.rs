//! Port of the provider tables built by `open-sse/providers/index.js`
//! (`PROVIDERS`, `PROVIDER_MODELS`, `PROVIDER_OAUTH`, `PROVIDER_MEDIA`) — ADR-117.
//!
//! # Why the tables are generated JSON, not typed structs
//!
//! 106 provider transports + 129 model lists are wide, loosely-specified objects
//! (per-provider quirks, headers, `auth` blocks, regions, usage endpoints). Typing
//! them would buy little — the executors read them by key anyway — and would
//! make the parity check compare field-by-field instead of the whole entry.
//! Generating each entry as its exact `JSON.stringify` text means:
//!
//! * key order is preserved (the JS object order executors iterate);
//! * the crosscheck compares `PROVIDERS[id]` **as a whole** against JS, so one
//!   forgotten field fails loudly;
//! * adding a provider is `node tests/compat/gen-providers.mjs`, not a merge
//!   conflict in a 8k-line Rust literal.
//!
//! # What this crate is not
//!
//! It does not execute anything. Request dispatch, headers merging and streaming
//! live in the executor crate (Phase 4b/6). This crate is the data the executors
//! read, plus the small pure lookups the routes use.

use serde_json::{Map, Value};

pub mod aliases;
pub mod tables;
pub mod ui;
pub mod ui_tables;

/// One provider's transport config, parsed once on first access.
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub config: Value,
}

fn parse_table(rows: &'static [(&'static str, &'static str)]) -> Vec<(&'static str, Value)> {
    rows.iter()
        .map(|(k, text)| {
            (
                *k,
                serde_json::from_str(text).expect("generated provider JSON is valid"),
            )
        })
        .collect()
}

fn index_of(rows: &'static [(&'static str, &'static str)], id: &str) -> Option<&'static str> {
    rows.iter().find(|(k, _)| *k == id).map(|(_, text)| *text)
}

/// `PROVIDERS[id]` as JSON, or `None`.
pub fn provider_config(id: &str) -> Option<Value> {
    index_of(tables::PROVIDERS, id).map(|t| serde_json::from_str(t).expect("valid"))
}

/// `PROVIDERS` as an ordered JSON object (`{id: config}`), for `/api/providers`
/// and the crosscheck.
pub fn providers_json() -> Value {
    let mut out = Map::new();
    for (id, v) in parse_table(tables::PROVIDERS) {
        out.insert(id.to_string(), v);
    }
    Value::Object(out)
}

/// `PROVIDER_MODELS` as an ordered JSON object.
pub fn provider_models_json() -> Value {
    let mut out = Map::new();
    for (id, v) in parse_table(tables::PROVIDER_MODELS) {
        out.insert(id.to_string(), v);
    }
    Value::Object(out)
}

/// `PROVIDER_OAUTH` as an ordered JSON object.
pub fn provider_oauth_json() -> Value {
    let mut out = Map::new();
    for (id, v) in parse_table(tables::PROVIDER_OAUTH) {
        out.insert(id.to_string(), v);
    }
    Value::Object(out)
}

/// `PROVIDER_MEDIA` as an ordered JSON object.
pub fn provider_media_json() -> Value {
    let mut out = Map::new();
    for (id, v) in parse_table(tables::PROVIDER_MEDIA) {
        out.insert(id.to_string(), v);
    }
    Value::Object(out)
}

/// `PROVIDERS[id]` — the transport config the executor reads.
pub fn provider(id: &str) -> Option<Provider> {
    provider_config(id).map(|config| Provider {
        id: id.to_string(),
        config,
    })
}

/// `PROVIDERS[id].baseUrl`.
pub fn base_url(id: &str) -> Option<String> {
    provider_config(id)?
        .get("baseUrl")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `PROVIDERS[id].format` (defaulted to `"openai"` by the builder, so always set
/// for a present provider).
pub fn format(id: &str) -> Option<String> {
    provider_config(id)?
        .get("format")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `PROVIDER_MODELS[alias]` — the model list for a provider alias.
pub fn models_for(alias: &str) -> Option<Value> {
    index_of(tables::PROVIDER_MODELS, alias).map(|t| serde_json::from_str(t).expect("valid"))
}

/// `PROVIDER_OAUTH[id]`.
pub fn oauth_config(id: &str) -> Option<Value> {
    index_of(tables::PROVIDER_OAUTH, id).map(|t| serde_json::from_str(t).expect("valid"))
}

/// `PROVIDER_MEDIA[id]`.
pub fn media_config(id: &str) -> Option<Value> {
    index_of(tables::PROVIDER_MEDIA, id).map(|t| serde_json::from_str(t).expect("valid"))
}

/// Every provider id in source order.
pub fn ids() -> Vec<&'static str> {
    tables::PROVIDERS.iter().map(|(k, _)| *k).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_transport_is_claude_format() {
        let p = provider("anthropic").expect("anthropic is registered");
        assert_eq!(
            p.config.get("format").and_then(Value::as_str),
            Some("claude")
        );
        assert!(p
            .config
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap()
            .contains("anthropic.com"));
    }

    #[test]
    fn openai_is_openai_format_and_force_stream() {
        let p = provider("openai").unwrap();
        assert_eq!(format("openai").as_deref(), Some("openai"));
        assert_eq!(
            p.config.get("forceStream").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn unknown_provider_is_none() {
        assert!(provider("nope-not-real").is_none());
        assert!(base_url("nope-not-real").is_none());
        assert!(models_for("nope-not-real").is_none());
        assert!(oauth_config("nope-not-real").is_none());
    }

    #[test]
    fn tables_are_nonempty_and_unique() {
        let ids = ids();
        assert!(ids.len() > 100, "{} providers", ids.len());
        let mut seen = std::collections::HashSet::new();
        for id in &ids {
            assert!(seen.insert(*id), "duplicate provider id {id}");
        }
    }

    #[test]
    fn json_builders_keep_every_key() {
        assert_eq!(
            providers_json().as_object().unwrap().len(),
            tables::PROVIDERS.len()
        );
        assert_eq!(
            provider_media_json().as_object().unwrap().len(),
            tables::PROVIDER_MEDIA.len()
        );
        assert_eq!(
            provider_oauth_json().as_object().unwrap().len(),
            tables::PROVIDER_OAUTH.len()
        );
    }
}
