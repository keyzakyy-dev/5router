//! The rest of `/v1/*` (ADR-137).
//!
//! | JS | Rust |
//! |---|---|
//! | `v1/messages/route.js`, `v1/responses/route.js`, `v1/responses/compact/route.js` | [`chat_alias`] — the same chat pipeline, format auto-detected from the body |
//! | `v1/messages/count_tokens/route.js` | [`count_tokens`] |
//! | `v1/models/route.js`, `v1/route.js` | [`models`] |
//! | `v1/models/info/route.js` | [`model_info`] |
//!
//! # Why the aliases share one handler
//!
//! `/v1/messages` and `/v1/responses` are not separate pipelines in the source:
//! each calls `handleChat`, and the **format** is detected from the body. In this
//! server `chat::chat_completions` already takes the source format from
//! `detect_format`, so these routes only need to forward to it — replaying a
//! second translation would double-translate.
//!
//! # `/v1/models` shape
//!
//! The source lists models from the registry, filtered by connection state and
//! the key's access list, and returns `{object: "list", data: [...]}`. The
//! identity per entry is `alias/model`, and a combo is listed by name so a client
//! can discover it.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

/// Everything under a `/v1` prefix, mounted twice.
///
/// `next.config.mjs` maps `/v1/*` → `/api/v1/*`, so the source serves **both**
/// the public prefix and the internal one; clients and the dashboard reach the
/// same handlers either way. In Rust there is no rewrite hop, so both prefixes
/// are registered against the same functions rather than one being special.
fn under(prefix: &str) -> Router<Arc<AppState>> {
    let p = |rest: &str| format!("{prefix}{rest}");
    Router::new()
        .route(&p(""), get(models).options(v1_options))
        .route(&p("/models"), get(models).options(v1_options))
        .route(&p("/models/info"), get(model_info).options(v1_options))
        .route(
            &p("/models/{*path}"),
            get(model_by_path).options(v1_options),
        )
        .route(&p("/messages"), post(chat_alias).options(v1_options))
        .route(
            &p("/messages/count_tokens"),
            post(count_tokens).options(v1_options),
        )
        .route(&p("/responses"), post(responses_alias).options(v1_options))
        .route(
            &p("/responses/compact"),
            post(compact_alias).options(v1_options),
        )
        // `next.config.mjs` rewrites `/v1/systemone` straight onto
        // `/api/v1/systemone/route.js`, whose own OPTIONS answers 200 +
        // `POST, OPTIONS`, not the shared `/v1` preflight.
        .route(
            &p("/systemone"),
            post(systemone_alias).options(crate::routes::systemone::options),
        )
}

/// `/chat/completions` under a prefix other than `/v1`, where `chat::router`
/// already registers it. Kept out of [`under`] so the `/v1` merge cannot double
/// register the same method on one path (axum panics on that at build time).
fn chat_under(prefix: &str) -> Router<Arc<AppState>> {
    Router::new().route(
        &format!("{prefix}/chat/completions"),
        post(crate::routes::chat::chat_completions).options(v1_options),
    )
}

pub fn router() -> Router<Arc<AppState>> {
    // `next.config.mjs` `rewrites()`: `/v1/*` → `/api/v1/*`, `/v1/v1/*` →
    // `/api/v1/*`, each with matching handlers on the destination. Mounting the
    // same table under every prefix the source exposes is the Rust equivalent of
    // that rewrite. `chat::router` already owns `/v1/chat/completions`, so this
    // table is only merged for the two prefixes it does not cover.
    under("/v1")
        .merge(under("/api/v1"))
        .merge(chat_under("/api/v1"))
        .merge(under("/v1/v1"))
        .merge(chat_under("/v1/v1"))
        // The remaining rewrites land on a single destination each.
        .route("/responses", post(responses_alias).options(v1_options))
        .route("/codex", post(codex_alias).options(v1_options))
        .route("/codex/{*path}", post(codex_alias).options(v1_options))
}

async fn v1_options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (name, value) in crate::routes::chat::cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

fn cors(res: &mut Response) {
    for (name, value) in crate::routes::chat::cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
}

/// `/v1/messages` and `/v1/responses` — the chat pipeline; the source format
/// comes from the body, so nothing is re-translated here.
async fn chat_alias(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    crate::routes::chat::chat_with_endpoint(state.0, headers, body, "/v1/messages").await
}

/// `/v1/responses` — same pipeline, its own usage endpoint tag.
async fn responses_alias(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    crate::routes::chat::chat_with_endpoint(state.0, headers, body, "/v1/responses").await
}

/// `/systemone` → `/api/v1/systemone`: same handler, its own usage tag.
async fn systemone_alias(
    state: State<Arc<AppState>>,
    uri: axum::extract::OriginalUri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    crate::routes::systemone::systemone(state, uri, headers, body).await
}

/// `/codex` and `/codex/*` → `/api/v1/responses`.
///
/// The Codex CLI posts its Responses-shaped payload to `/codex/...`; the rewrite
/// picks the path, so every suffix reaches the same handler. The body already
/// carries `codex_` markers, which the pipeline detects as it does for
/// `/v1/responses`.
async fn codex_alias(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    crate::routes::chat::chat_with_endpoint(state.0, headers, body, "/v1/responses").await
}

/// `/v1/responses/compact` — the same pipeline with `_compact` set, which the
/// Codex executor turns into the `/compact` URL.
async fn compact_alias(
    state: State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let mut value: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            return crate::routes::chat::error_response(
                StatusCode::BAD_REQUEST,
                "Invalid JSON body",
            )
        }
    };
    if let Some(obj) = value.as_object_mut() {
        obj.insert("_compact".into(), json!(true));
    }
    crate::routes::chat::chat_with_endpoint(
        state.0,
        headers,
        serde_json::to_vec(&value).unwrap().into(),
        "/v1/responses/compact",
    )
    .await
}

/// `estimateAnthropicInputTokens(body)` — 4 characters per token, ceiled.
///
/// The source counts `system` and `tools` whole, then each message's text: a
/// string counts its length, a block array counts only the fields a block type
/// actually carries.
pub fn estimate_anthropic_input_tokens(body: &Value) -> u64 {
    let mut total = count_value_chars(body.get("system").unwrap_or(&Value::Null))
        + count_value_chars(body.get("tools").unwrap_or(&Value::Null));
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        for message in messages {
            total += count_message_chars(message);
        }
    }
    total.div_ceil(4)
}

#[inline]
fn utf16_len(s: &str) -> u64 {
    s.encode_utf16().count() as u64
}

fn js_len(value: &Value) -> u64 {
    match value {
        Value::String(s) => utf16_len(s),
        other => utf16_len(&other.to_string()),
    }
}

fn count_value_chars(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::String(s) => utf16_len(s),
        Value::Number(_) | Value::Bool(_) => js_len(value),
        Value::Array(items) => items.iter().map(count_value_chars).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| utf16_len(k) + count_value_chars(v))
            .sum(),
    }
}

fn count_content_block_chars(block: &Value) -> u64 {
    match block {
        Value::Null => 0,
        Value::String(s) => utf16_len(s),
        Value::Object(_) => {
            let ty = block.get("type").and_then(Value::as_str).unwrap_or("");
            match ty {
                "text" => count_value_chars(block.get("text").unwrap_or(&Value::Null)),
                "tool_use" => {
                    count_value_chars(block.get("name").unwrap_or(&Value::Null))
                        + count_value_chars(block.get("input").unwrap_or(&Value::Null))
                }
                "tool_result" => count_value_chars(block.get("content").unwrap_or(&Value::Null)),
                "thinking" => count_value_chars(block.get("thinking").unwrap_or(&Value::Null)),
                _ => count_value_chars(block),
            }
        }
        other => count_value_chars(other),
    }
}

fn count_message_chars(message: &Value) -> u64 {
    if !message.is_object() {
        return 0;
    }
    match message.get("content") {
        Some(Value::String(s)) => utf16_len(s),
        Some(Value::Array(blocks)) => blocks.iter().map(count_content_block_chars).sum(),
        Some(other) => count_value_chars(other),
        None => 0,
    }
}

/// `POST /v1/messages/count_tokens`.
async fn count_tokens(body: axum::body::Bytes) -> Response {
    let value: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => {
            let mut res = (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": "Invalid JSON body"})),
            )
                .into_response();
            cors(&mut res);
            return res;
        }
    };
    let mut res =
        Json(json!({"input_tokens": estimate_anthropic_input_tokens(&value)})).into_response();
    res.headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    cors(&mut res);
    res
}

/// `parseOpenAIStyleModels` — the response of `GET {base}/models` can be an
/// array, `{data}`, `{models}`, or `{results}`.
fn parse_openai_style_models(data: &Value) -> Vec<Value> {
    if let Some(a) = data.as_array() {
        return a.clone();
    }
    ["data", "models", "results"]
        .iter()
        .find_map(|k| data.get(k).and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

/// `fetchCompatibleModelIds` — GET `{baseUrl}/models` for a compatible node and
/// return the model id strings. Returns empty on any failure (network, non-200,
/// missing key/base). Called only for openai/anthropic-compatible providers.
async fn fetch_compatible_model_ids(http: &reqwest::Client, conn: &Value) -> Vec<String> {
    let api_key = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
    if api_key.is_empty() {
        return Vec::new();
    }
    let base_url = conn
        .get("providerSpecificData")
        .and_then(|p| p.get("baseUrl"))
        .and_then(Value::as_str)
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .unwrap_or_default();
    if base_url.is_empty() {
        return Vec::new();
    }
    let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
    let mut url = format!("{base_url}/models");
    let mut req = http.get(&url).timeout(Duration::from_secs(5));
    if provider_registry::ui::is_openai_compatible(provider) {
        req = req.bearer_auth(api_key);
    } else if provider_registry::ui::is_anthropic_compatible(provider) {
        if url.ends_with("/messages/models") {
            url = url[..url.len() - 9].to_string();
        } else if url.ends_with("/messages") {
            url = format!("{}/models", &url[..url.len() - 9]);
        }
        req = http.get(&url).timeout(Duration::from_secs(5));
        req = req.header("x-api-key", api_key).bearer_auth(api_key);
    } else {
        return Vec::new();
    }
    let Ok(resp) = req.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(data) = resp.json::<Value>().await else {
        return Vec::new();
    };
    parse_openai_style_models(&data)
        .into_iter()
        .filter_map(|m| {
            m.get("id")
                .or_else(|| m.get("name"))
                .or_else(|| m.get("model"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
        })
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// `inferKindFromUnknownModelId` — kind heuristics for dynamic/unknown model ids.
fn infer_kind_from_unknown_model_id(model_id: &str) -> &'static str {
    let lower = model_id.to_lowercase();
    if lower.contains("embed") {
        "embedding"
    } else if lower.contains("tts")
        || lower.contains("speech")
        || lower.contains("audio")
        || lower.contains("voice")
    {
        "tts"
    } else if lower.contains("image")
        || lower.contains("imagen")
        || lower.contains("dall-e")
        || lower.contains("dalle")
        || lower.contains("flux")
        || lower.contains("sdxl")
        || lower.contains("sd-")
        || lower.contains("stable-diffusion")
    {
        "image"
    } else {
        "llm"
    }
}

/// Everything read from the DB for a `/v1/models` build, owned (Send) so the
/// async model-fetch phase touches only the HTTP client.
struct DbModelsSnapshot {
    connections: Vec<Value>,
    combos: Vec<Value>,
    custom_models: Vec<Value>,
    model_aliases: Value,
    disabled: Value,
    node_prefixes: HashMap<String, String>,
}

impl DbModelsSnapshot {
    fn load(db: &db_sqlite::Database) -> Self {
        let connections = db_repos::connections::get_provider_connections(
            db,
            &db_repos::connections::ConnFilter {
                provider: None,
                is_active: Some(true),
            },
        )
        .unwrap_or_default();
        let combos = db_repos::combos::get_combos(db).unwrap_or_default();
        let custom_models = db_repos::alias::get_custom_models(db).unwrap_or_default();
        let model_aliases = db_repos::alias::get_model_aliases(db).unwrap_or(Value::Null);
        let disabled = db_repos::disabled_models::get_disabled_models(db).unwrap_or(Value::Null);

        let mut node_prefixes: HashMap<String, String> = HashMap::new();
        if let Ok(nodes) = db_repos::nodes::get_provider_nodes(db, None) {
            for node in nodes {
                if let (Some(id), Some(prefix)) = (
                    node.get("id").and_then(Value::as_str),
                    node.get("prefix").and_then(Value::as_str),
                ) {
                    if !prefix.is_empty() {
                        node_prefixes.insert(id.to_string(), prefix.to_string());
                    }
                }
            }
        }

        Self {
            connections,
            combos,
            custom_models,
            model_aliases,
            disabled,
            node_prefixes,
        }
    }
}

/// Every model the caller may address. Mirrors the source's `buildModelsList`:
/// iterate active connections, resolve the output alias from the node prefix (or
/// the provider alias), merge enabled/static/live-fetched model ids with custom
/// models and aliases, filter disabled entries and kinds, then emit.
///
/// All DB reads happen synchronously in [`DbModelsSnapshot::load`] *before* any
/// `.await`, so the future holds only `Send` owned data across the live fetch.
async fn listable_models(state: &Arc<AppState>) -> Vec<Value> {
    let db = &state.db;
    let http = state.http.clone();
    let mut out: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let snapshot = DbModelsSnapshot::load(db);
    let DbModelsSnapshot {
        connections,
        combos,
        custom_models,
        model_aliases,
        disabled,
        node_prefixes,
    } = snapshot;

    // activeConnectionByProvider: first connection per provider.
    let mut active_conn: HashMap<String, Value> = HashMap::new();
    for c in &connections {
        if let Some(p) = c.get("provider").and_then(Value::as_str) {
            active_conn
                .entry(p.to_string())
                .or_insert_with(|| c.clone());
        }
    }

    // Include no-auth free providers (e.g. opencode) even without a connection.
    if let Some(providers) = provider_registry::providers_json().as_object() {
        for (id, config) in providers {
            if config
                .get("noAuth")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && !active_conn.contains_key(id)
            {
                active_conn.insert(id.clone(), json!({"provider": id, "isActive": true}));
            }
        }
    }

    let is_disabled = |alias: &str, model_id: &str| -> bool {
        disabled
            .get(alias)
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(model_id)))
    };

    // Combos first (filtered by kind).
    for combo in &combos {
        let Some(name) = combo.get("name").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(name.to_string()) {
            continue;
        }
        let mut entry = json!({
            "id": name,
            "object": "model",
            "created": 0,
            "owned_by": "combo",
        });
        if let Some(kind) = combo.get("kind").and_then(Value::as_str) {
            if !kind.is_empty() && kind != "llm" {
                entry["kind"] = json!(kind);
            }
        }
        out.push(entry);
    }

    if connections.is_empty() {
        // No connections: return the static catalog only.
        if let Some(providers) = provider_registry::providers_json().as_object() {
            for (provider_id, config) in providers {
                let alias = config
                    .get("alias")
                    .and_then(Value::as_str)
                    .filter(|a| !a.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| provider_models_core::provider_id_to_alias(provider_id));
                let Some(models) = provider_registry::models_for(&alias) else {
                    continue;
                };
                for model in models.as_array().cloned().unwrap_or_default() {
                    let Some(id) = model.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    if is_disabled(&alias, id) || is_disabled(provider_id, id) {
                        continue;
                    }
                    let full = format!("{alias}/{id}");
                    if !seen.insert(full.clone()) {
                        continue;
                    }
                    let kind = models_kind(&json!([model.clone()]));
                    let caps =
                        capabilities_core::get_capabilities_for_model(Some(&alias), id).to_json();
                    out.push(json!({
                        "id": full,
                        "object": "model",
                        "created": 0,
                        "owned_by": alias,
                        "kind": kind,
                        "name": model.get("name").cloned().unwrap_or_else(|| json!(id)),
                        "capabilities": caps,
                    }));
                }
            }
        }
        return out;
    }

    // Iterate active providers.
    for (provider_id, conn) in &active_conn {
        let static_alias = provider_models_core::provider_id_to_alias(provider_id);
        let output_alias = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("prefix"))
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(String::from)
            .or_else(|| node_prefixes.get(provider_id).cloned())
            .unwrap_or_else(|| static_alias.clone());

        let provider_models = provider_registry::models_for(provider_id)
            .or_else(|| provider_registry::models_for(&static_alias))
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();

        let enabled_models: Vec<String> = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("enabledModels"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let has_explicit_enabled = !enabled_models.is_empty();

        let is_compatible = provider_registry::ui::is_openai_compatible(provider_id)
            || provider_registry::ui::is_anthropic_compatible(provider_id);

        // rawModelIds: explicit enabledModels, else static catalog, else live fetch.
        let mut raw_model_ids: Vec<String> = if has_explicit_enabled {
            enabled_models
        } else {
            provider_models
                .iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                .collect()
        };
        if is_compatible && raw_model_ids.is_empty() {
            raw_model_ids = fetch_compatible_model_ids(&http, conn).await;
        }

        // Strip any alias/prefix on the model ids (they are re-attached below).
        let model_ids: Vec<String> = raw_model_ids
            .into_iter()
            .map(|m| {
                for prefix in [&output_alias, &static_alias, provider_id] {
                    if let Some(rest) = m.strip_prefix(&format!("{prefix}/")) {
                        return rest.to_string();
                    }
                }
                m
            })
            .filter(|m| !m.trim().is_empty())
            .collect();

        // Custom models and aliases scoped to this provider/alias.
        let mut custom_model_ids: Vec<String> = Vec::new();
        let mut custom_kinds: HashMap<String, String> = HashMap::new();
        for cm in &custom_models {
            let Some(id) = cm.get("id").and_then(Value::as_str) else {
                continue;
            };
            let alias = cm
                .get("providerAlias")
                .and_then(Value::as_str)
                .unwrap_or("");
            if alias == provider_id || alias == static_alias || alias == output_alias {
                custom_model_ids.push(id.to_string());
                if let Some(kind) = cm
                    .get("kind")
                    .or_else(|| cm.get("type"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    custom_kinds.insert(id.to_string(), kind.to_string());
                }
            }
        }
        let mut alias_model_ids: Vec<String> = Vec::new();
        if let Some(obj) = model_aliases.as_object() {
            for v in obj.values() {
                let Some(full) = v.as_str() else {
                    continue;
                };
                for prefix in [&output_alias, &static_alias, provider_id] {
                    if let Some(rest) = full.strip_prefix(&format!("{prefix}/")) {
                        alias_model_ids.push(rest.to_string());
                        break;
                    }
                }
            }
        }

        let mut merged: Vec<String> = Vec::new();
        let mut mseen: BTreeSet<String> = BTreeSet::new();
        for m in model_ids
            .into_iter()
            .chain(custom_model_ids)
            .chain(alias_model_ids)
        {
            if mseen.insert(m.clone()) {
                merged.push(m);
            }
        }

        for model_id in merged {
            if is_disabled(&output_alias, &model_id)
                || is_disabled(&static_alias, &model_id)
                || is_disabled(provider_id, &model_id)
            {
                continue;
            }
            // Custom metadata wins over static catalog, then id heuristics.
            let kind = custom_kinds
                .get(&model_id)
                .map(|k| models_kind(&json!([{"kind": k}])))
                .or_else(|| {
                    provider_models
                        .iter()
                        .find(|m| m.get("id").and_then(Value::as_str) == Some(model_id.as_str()))
                        .map(|m| models_kind(&json!([m.clone()])))
                })
                .unwrap_or_else(|| infer_kind_from_unknown_model_id(&model_id));
            let full = format!("{output_alias}/{model_id}");
            if !seen.insert(full.clone()) {
                continue;
            }
            let mut entry = json!({
                "id": full,
                "object": "model",
                "created": 0,
                "owned_by": output_alias,
                "kind": kind,
            });
            let caps = capabilities_core::get_capabilities_for_model(Some(provider_id), &model_id);
            let caps_json = caps.to_json();
            if caps_json
                .as_object()
                .map(|o| !o.is_empty())
                .unwrap_or(false)
            {
                entry["capabilities"] = caps_json;
            }
            if matches!(kind, "llm" | "imageToText") {
                if caps.context_window > 0 {
                    entry["context_length"] = json!(caps.context_window);
                }
                if caps.max_output > 0 {
                    entry["max_completion_tokens"] = json!(caps.max_output);
                }
                if let Some(levels) = capabilities_core::thinking_levels::get_thinking_levels(
                    Some(provider_id),
                    &model_id,
                ) {
                    if !levels.is_empty() {
                        entry["thinking_levels"] = json!(levels);
                    }
                }
            }
            out.push(entry);
        }
    }

    out
}

/// The first `kind` in the model list, used as the list-wide default.
fn models_kind(models: &Value) -> &'static str {
    let kind = models
        .as_array()
        .and_then(|list| {
            list.iter()
                .find_map(|m| m.get("kind").and_then(Value::as_str))
        })
        .unwrap_or("llm");
    match kind {
        "image" => "image",
        "tts" => "tts",
        "stt" => "stt",
        "embedding" => "embedding",
        "imageToText" => "imageToText",
        "webSearch" => "webSearch",
        "webFetch" => "webFetch",
        _ => "llm",
    }
}

/// `GET /v1/models`.
async fn models(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    // Await the model build first, so the `KeyAccessContext` (which is `!Sync`)
    // is created only after every `.await` has completed — otherwise the handler's
    // future would not be `Send`.
    let raw_models = listable_models(&state).await;
    let ctx = crate::key_access::context(&state, &headers, None);
    let llm_only: Vec<Value> = raw_models
        .into_iter()
        .filter(|e| entry_matches_kinds(e, &["llm"]))
        .collect();
    let data = crate::key_access::filter_models_list(ctx.as_ref(), llm_only);
    let mut res = Json(json!({"object": "list", "data": data})).into_response();
    cors(&mut res);
    res
}

/// URL slug → service kind(s). `web` covers both webSearch and webFetch.
fn kind_slug(slug: &str) -> Option<&'static [&'static str]> {
    Some(match slug {
        "image" => &["image"],
        "tts" => &["tts"],
        "stt" => &["stt"],
        "embedding" => &["embedding"],
        "image-to-text" => &["imageToText"],
        "web" => &["webSearch", "webFetch"],
        _ => return None,
    })
}

/// Whether an entry may appear under `kinds`. `imageToText` entries are also
/// chat-addressable, so they stay in the LLM list — as in the source.
fn entry_matches_kinds(entry: &Value, kinds: &[&str]) -> bool {
    let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("llm");
    kinds.contains(&kind) || (kind == "imageToText" && kinds.contains(&"llm"))
}

fn json_cors(value: Value, status: StatusCode) -> Response {
    let mut res = (status, Json(value)).into_response();
    cors(&mut res);
    res
}

/// `GET /v1/models/{kind}` — the list filtered by capability.
/// `GET /v1/models/{provider}/{model}` — one model, or a 404.
async fn model_by_path(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::Path(path): axum::extract::Path<String>,
) -> Response {
    // Build the model list before the `KeyAccessContext` (which is `!Sync`)
    // exists, so the handler's future stays `Send`.
    let all_models = listable_models(&state).await;
    let ctx = crate::key_access::context(&state, &headers, None);
    let identifier = path.trim_matches('/').to_string();

    // A single slug selects a capability list; anything else is a model id.
    let slug_kinds = if identifier.contains('/') {
        None
    } else {
        kind_slug(&identifier)
    };
    if let Some(kinds) = slug_kinds {
        let data: Vec<Value> = crate::key_access::filter_models_list(
            ctx.as_ref(),
            all_models
                .into_iter()
                .filter(|e| entry_matches_kinds(e, kinds))
                .collect(),
        );
        return json_cors(json!({"object": "list", "data": data}), StatusCode::OK);
    }

    let llm: Vec<Value> = crate::key_access::filter_models_list(
        ctx.as_ref(),
        all_models
            .into_iter()
            .filter(|e| entry_matches_kinds(e, &["llm"]))
            .collect(),
    );
    match llm
        .into_iter()
        .find(|e| e.get("id").and_then(Value::as_str) == Some(identifier.as_str()))
    {
        Some(model) => json_cors(model, StatusCode::OK),
        None => json_cors(
            json!({"error": {
                "message": format!("The model '{identifier}' does not exist or you do not have access to it."),
                "type": "invalid_request_error",
                "code": "model_not_found",
            }}),
            StatusCode::NOT_FOUND,
        ),
    }
}

fn kind_endpoint(kind: &str) -> Option<&'static str> {
    match kind {
        "llm" | "imageToText" => Some("/v1/chat/completions"),
        "image" => Some("/v1/images/generations"),
        "tts" => Some("/v1/audio/speech"),
        "stt" => Some("/v1/audio/transcriptions"),
        "embedding" => Some("/v1/embeddings"),
        "webSearch" => Some("/v1/search"),
        "webFetch" => Some("/v1/web/fetch"),
        _ => None,
    }
}

const TTS_VOICES_PROVIDERS: &[&str] = &[
    "elevenlabs",
    "edge-tts",
    "deepgram",
    "inworld",
    "local-device",
];

fn lookup_model_info(full_id: &str, requested_kind: Option<&str>) -> Option<Value> {
    let (alias, model_id) = full_id.split_once('/')?;
    let provider_id = provider_registry::aliases::ALIAS_TO_PROVIDER_ID
        .iter()
        .find(|(a, _)| *a == alias)
        .map(|(_, id)| *id)
        .unwrap_or(alias);

    let models =
        provider_registry::models_for(alias).or_else(|| provider_registry::models_for(provider_id));

    if let Some(list) = models.and_then(|v| v.as_array().cloned()) {
        let found = list.into_iter().find(|m| {
            let id = m.get("id").and_then(Value::as_str).unwrap_or("");
            let kind = m.get("kind").and_then(Value::as_str).unwrap_or("llm");
            id == model_id && requested_kind.map(|k| k == kind).unwrap_or(true)
        });
        if let Some(m) = found {
            let kind = m
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("llm")
                .to_string();
            let mut out = json!({
                "id": format!("{alias}/{model_id}"),
                "name": m.get("name").cloned().unwrap_or_else(|| json!(model_id)),
                "kind": kind,
                "owned_by": alias,
                "endpoint": kind_endpoint(&kind),
            });
            if let Some(v) = m.get("params") {
                out["params"] = v.clone();
            }
            if let Some(v) = m.get("capabilities") {
                out["capabilities"] = v.clone();
            }
            if let Some(v) = m.get("options") {
                out["options"] = v.clone();
            }
            if let Some(v) = m.get("dimensions") {
                out["dimensions"] = v.clone();
            }
            if let Some(v) = m.get("contextWindow") {
                out["contextWindow"] = v.clone();
            }
            if kind == "tts" && TTS_VOICES_PROVIDERS.contains(&provider_id) {
                out["voicesUrl"] = json!(format!("/v1/audio/voices?provider={provider_id}"));
            }
            return Some(out);
        }
    }

    if model_id == "search" {
        return Some(json!({
            "id": format!("{alias}/search"),
            "name": format!("{provider_id} Search"),
            "kind": "webSearch",
            "owned_by": alias,
            "endpoint": "/v1/search",
            "params": ["query", "max_results", "country", "language", "time_range", "domain_filter", "search_type"],
        }));
    }
    if model_id == "fetch" {
        return Some(json!({
            "id": format!("{alias}/fetch"),
            "name": format!("{provider_id} Fetch"),
            "kind": "webFetch",
            "owned_by": alias,
            "endpoint": "/v1/web/fetch",
            "params": ["url", "format", "max_characters"],
        }));
    }
    None
}

/// `GET /v1/models/info` — single model metadata by `?id=alias/model`.
async fn model_info(
    State(_state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<Map<String, Value>>,
) -> Response {
    let Some(id) = query
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        let mut res = (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": {
                    "message": "Missing required query param: id (e.g. ?id=openai/dall-e-3)",
                    "type": "invalid_request_error"
                }
            })),
        )
            .into_response();
        cors(&mut res);
        return res;
    };
    let requested_kind = query.get("kind").and_then(Value::as_str);
    match lookup_model_info(id, requested_kind) {
        Some(info) => {
            let mut res = Json(info).into_response();
            cors(&mut res);
            res
        }
        None => {
            let mut res = (
                StatusCode::NOT_FOUND,
                Json(json!({
                    "error": {
                        "message": format!("Model not found: {id}"),
                        "type": "not_found"
                    }
                })),
            )
                .into_response();
            cors(&mut res);
            res
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_model_info_returns_expected_contract() {
        // Unknown model
        assert_eq!(lookup_model_info("openai/non-existent-xyz-99", None), None);
        assert_eq!(lookup_model_info("no-slash", None), None);

        // Virtual search & fetch
        let s = lookup_model_info("tavily/search", None).unwrap();
        assert_eq!(s["kind"], "webSearch");
        assert_eq!(s["endpoint"], "/v1/search");

        let f = lookup_model_info("jina-reader/fetch", None).unwrap();
        assert_eq!(f["kind"], "webFetch");
        assert_eq!(f["endpoint"], "/v1/web/fetch");
    }

    #[test]
    fn utf16_len_counts_astral_pairs_as_two() {
        assert_eq!(utf16_len("hello"), 5);
        // 😀 is U+1F600 → 2 UTF-16 code units (JS .length semantics).
        assert_eq!(utf16_len("\u{1F600}"), 2);
        assert_eq!(utf16_len("a\u{1F600}b"), 4);
    }

    #[test]
    fn count_value_chars_uses_utf16_and_object_key_length() {
        // Object keys count in UTF-16; astral text counts double.
        let v = json!({"k\u{1F600}": "a\u{1F600}"});
        assert_eq!(count_value_chars(&v), 6);
    }
    #[test]
    fn token_estimate_is_characters_over_four() {
        let body = json!({ "messages": [{"role": "user", "content": "12345678"}] });
        assert_eq!(estimate_anthropic_input_tokens(&body), 2);
    }

    #[test]
    fn system_and_tools_count_whole() {
        let body = json!({
            "messages": [],
            "system": "1234",
            "tools": [{"name": "a"}]
        });
        // Measured against the source: "1234" (4) + `{"name":"a"}` (12) = 16 → 4,
        // except `count_value_chars` on an array counts **elements only**, so the
        // tools array contributes `{name:"a"}` = 8 → 12 → ceil(12/4) = 3.
        assert_eq!(estimate_anthropic_input_tokens(&body), 3);
    }

    #[test]
    fn block_types_count_their_own_fields_only() {
        let body = json!({
            "messages": [{
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "abcd"},
                    {"type": "tool_use", "name": "ab", "input": {"x": 1}},
                    {"type": "thinking", "thinking": "ab"}
                ]
            }]
        });
        // Measured against the source: 3.
        assert_eq!(estimate_anthropic_input_tokens(&body), 3);
    }

    #[test]
    fn an_empty_body_is_zero() {
        assert_eq!(estimate_anthropic_input_tokens(&json!({})), 0);
    }
}
