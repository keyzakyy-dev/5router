//! `/api/models`, `/api/models/alias`, `/api/models/disabled` (ADR-130).
//!
//! | JS | Rust |
//! |---|---|
//! | `src/app/api/models/route.js` | [`models_router`] |
//! | `src/app/api/models/alias/route.js` | [`alias_router`] |
//! | `src/app/api/models/disabled/route.js` | [`disabled_router`] |
//!
//! The alias routes deliberately do **not** share a key namespace: the JS model
//! route writes `model → alias` while the alias route writes `alias → model`.
//! That inconsistency is the source's contract (a client written against it reads
//! one and writes the other), so both are reproduced and the difference is
//! called out here rather than silently "fixed".

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use capabilities_core::capabilities::get_capabilities_for_model;
use capabilities_core::thinking_levels::get_thinking_levels;

use provider_models_core as _;

use crate::state::AppState;

pub fn models_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/models", get(list_models).put(put_model_alias))
}

pub fn alias_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/models/alias",
        get(list_aliases).put(set_alias).delete(delete_alias),
    )
}

pub fn disabled_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/models/disabled",
        get(list_disabled).post(disable).delete(enable),
    )
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `AI_MODELS` — `Object.entries(PROVIDER_MODELS).flatMap(...)`.
fn flattened_ai_models() -> Value {
    let table = provider_registry::provider_models_json();
    let mut rows: Vec<Value> = Vec::new();
    if let Some(map) = table.as_object() {
        for (alias, models) in map {
            for model in models.as_array().cloned().unwrap_or_default() {
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                rows.push(json!({
                    "provider": alias,
                    "model": id,
                    "name": model.get("name").cloned().unwrap_or_else(|| json!(id)),
                }));
            }
        }
    }
    Value::Array(rows)
}

/// `getProviderAlias(provider) || provider` from the shared constants.
fn provider_alias(provider: &str) -> String {
    provider_id_alias(provider)
}

fn provider_id_alias(provider: &str) -> String {
    // `getProviderAlias` maps a provider id to the short alias clients use.
    provider_models_core::provider_id_to_alias(provider)
}

/// One `AI_MODELS` entry as the route emits it.
fn model_row(provider: &str, model: &str, aliases: &Value, provider_for_caps: &str) -> Value {
    let full_model = format!("{provider}/{model}");
    let routed = format!("{}/{}", provider_alias(provider), model);

    let alias = aliases
        .get(&full_model)
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json!(model));
    let caps = get_capabilities_for_model(Some(provider_for_caps), model);
    let levels = get_thinking_levels(Some(provider_for_caps), model);

    let mut row = Map::new();
    row.insert("provider".into(), json!(provider));
    row.insert("model".into(), json!(model));
    row.insert("fullModel".into(), json!(full_model));
    row.insert("routedModel".into(), json!(routed));
    row.insert("alias".into(), alias);
    if let Some(levels) = levels.filter(|l| !l.is_empty()) {
        // Key order matters for the byte comparison, and this sits between
        // `alias` and `caps` in the source's spread order.
        row.insert("thinking_levels".into(), json!(levels));
    }
    row.insert(
        "caps".into(),
        json!({
            "vision": caps.vision,
            "search": caps.search,
            "reasoning": caps.reasoning,
            "contextWindow": caps.context_window,
            "maxOutput": caps.max_output,
        }),
    );
    Value::Object(row)
}

async fn list_models(State(state): State<Arc<AppState>>) -> Response {
    let aliases = db_repos::alias::get_model_aliases(&state.db).unwrap_or(Value::Null);
    let disabled = db_repos::disabled_models::get_disabled_models(&state.db).unwrap_or(Value::Null);

    // `AI_MODELS` is just `PROVIDER_MODELS` flattened: `{provider: alias,
    // model: id, name}` per entry. The registry crate already carries the table.
    let registry = flattened_ai_models();

    let mut models: Vec<Value> = Vec::new();
    let mut seen_full: Vec<String> = Vec::new();
    let mut seen_routed: Vec<String> = Vec::new();

    for entry in registry.as_array().cloned().unwrap_or_default() {
        let (Some(provider), Some(model)) = (
            entry.get("provider").and_then(Value::as_str),
            entry.get("model").and_then(Value::as_str),
        ) else {
            continue;
        };
        let alias = provider_alias(provider);
        let hidden = disabled
            .get(&alias)
            .or_else(|| disabled.get(provider))
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(model)));
        if hidden {
            continue;
        }
        let row = model_row(provider, model, &aliases, provider);
        seen_full.push(format!("{provider}/{model}"));
        seen_routed.push(format!("{alias}/{model}"));
        models.push(row);
    }

    // Custom models: a row that shadows a listed model is dropped, and the
    // survivors resolve capabilities by **provider id**, not the UI alias.
    let custom = db_repos::alias::get_custom_models(&state.db).unwrap_or_default();
    let custom = Value::Array(custom);
    for entry in custom.as_array().cloned().unwrap_or_default() {
        let Some(id) = entry
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind = entry
            .get("kind")
            .or_else(|| entry.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("llm");
        if kind != "llm" {
            continue;
        }
        let provider_alias_value = entry
            .get("providerAlias")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let routed = format!("{provider_alias_value}/{id}");
        if seen_routed.contains(&routed) || seen_full.contains(&routed) {
            continue;
        }
        let provider_id = provider_models_core::resolve_provider_alias(&provider_alias_value);
        let caps = get_capabilities_for_model(Some(&provider_id), id);
        let levels = get_thinking_levels(Some(&provider_id), id);

        let mut caps_obj = Map::new();
        caps_obj.insert("vision".into(), json!(caps.vision));
        caps_obj.insert("search".into(), json!(caps.search));
        caps_obj.insert("reasoning".into(), json!(caps.reasoning));
        caps_obj.insert("contextWindow".into(), json!(caps.context_window));
        caps_obj.insert("maxOutput".into(), json!(caps.max_output));
        if let Some(extra) = entry.get("caps").and_then(Value::as_object) {
            for (k, v) in extra {
                caps_obj.insert(k.clone(), v.clone());
            }
        }

        let mut row = Map::new();
        row.insert("provider".into(), json!(provider_alias_value));
        row.insert("model".into(), json!(id));
        row.insert(
            "name".into(),
            entry.get("name").cloned().unwrap_or_else(|| json!(id)),
        );
        row.insert("fullModel".into(), json!(routed));
        row.insert("routedModel".into(), json!(routed));
        row.insert(
            "alias".into(),
            aliases
                .get(&routed)
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!(id)),
        );
        if let Some(levels) = levels.filter(|l| !l.is_empty()) {
            row.insert("thinking_levels".into(), json!(levels));
        }
        row.insert("caps".into(), Value::Object(caps_obj));
        models.push(Value::Object(row));
    }

    Json(json!({ "models": models })).into_response()
}

/// `PUT /api/models` — `{model, alias}`; the alias must be unique.
async fn put_model_alias(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Model and alias required");
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let (Some(model), Some(alias)) = (model, alias) else {
        return error(StatusCode::BAD_REQUEST, "Model and alias required");
    };

    let aliases = db_repos::alias::get_model_aliases(&state.db).unwrap_or(json!({}));
    let taken = aliases.as_object().is_some_and(|map| {
        map.iter()
            .any(|(k, v)| v.as_str() == Some(alias) && k != model)
    });
    if taken {
        return error(StatusCode::BAD_REQUEST, "Alias already in use");
    }
    if db_repos::alias::set_model_alias(&state.db, model, &json!(alias)).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update alias");
    }
    Json(json!({"success": true, "model": model, "alias": alias})).into_response()
}

async fn list_aliases(State(state): State<Arc<AppState>>) -> Response {
    match db_repos::alias::get_model_aliases(&state.db) {
        Ok(aliases) => Json(json!({ "aliases": aliases })).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch aliases"),
    }
}

/// `PUT /api/models/alias` — note the swap: the body's `alias` is the **key**.
async fn set_alias(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Model and alias required");
    };
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let alias = body
        .get("alias")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let (Some(model), Some(alias)) = (model, alias) else {
        return error(StatusCode::BAD_REQUEST, "Model and alias required");
    };
    if db_repos::alias::set_model_alias(&state.db, alias, &json!(model)).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update alias");
    }
    Json(json!({"success": true, "model": model, "alias": alias})).into_response()
}

async fn delete_alias(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(alias) = params.get("alias").filter(|s| !s.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "Alias required");
    };
    if db_repos::alias::delete_model_alias(&state.db, alias).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to delete alias");
    }
    Json(json!({ "success": true })).into_response()
}

async fn list_disabled(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let all = match db_repos::disabled_models::get_disabled_models(&state.db) {
        Ok(v) => v,
        Err(_) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch disabled models",
            )
        }
    };
    if let Some(alias) = params.get("providerAlias").filter(|s| !s.is_empty()) {
        let ids = all
            .get(alias)
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        return Json(json!({ "ids": ids })).into_response();
    }
    Json(json!({ "disabled": all })).into_response()
}

async fn disable(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "providerAlias and ids[] required");
    };
    let provider = body
        .get("providerAlias")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let ids = body.get("ids").and_then(Value::as_array);
    let (Some(provider), Some(ids)) = (provider, ids) else {
        return error(StatusCode::BAD_REQUEST, "providerAlias and ids[] required");
    };
    if db_repos::disabled_models::disable_models(&state.db, provider, Some(ids.as_slice())).is_err()
    {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to disable models",
        );
    }
    Json(json!({ "success": true })).into_response()
}

async fn enable(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(provider) = params.get("providerAlias").filter(|s| !s.is_empty()) else {
        return error(StatusCode::BAD_REQUEST, "providerAlias required");
    };
    let id = params.get("id").filter(|s| !s.is_empty());
    let ids = id.map(|value| vec![json!(value)]);
    if db_repos::disabled_models::enable_models(&state.db, provider, ids.as_deref()).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to enable models");
    }
    Json(json!({ "success": true })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_alias_uses_the_registry_short_name() {
        assert_eq!(provider_id_alias("claude"), "cc");
        assert_eq!(provider_id_alias("kiro"), "kr");
        // An id with no alias maps to itself.
        assert_eq!(provider_id_alias("openai"), "openai");
        // `aliases[]` entries are not the model-table key.
        assert_eq!(provider_alias("ocg"), "ocg");
    }
}
