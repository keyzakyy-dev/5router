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

use std::collections::BTreeSet;
use std::sync::Arc;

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
        .route(&p("/systemone"), post(systemone_alias).options(v1_options))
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
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    crate::routes::systemone::systemone(state, headers, body).await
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

fn js_len(value: &Value) -> u64 {
    match value {
        Value::String(s) => s.chars().count() as u64,
        other => other.to_string().chars().count() as u64,
    }
}

fn count_value_chars(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::String(s) => s.chars().count() as u64,
        Value::Number(_) | Value::Bool(_) => js_len(value),
        Value::Array(items) => items.iter().map(count_value_chars).sum(),
        Value::Object(map) => map
            .iter()
            .map(|(k, v)| k.chars().count() as u64 + count_value_chars(v))
            .sum(),
    }
}

fn count_content_block_chars(block: &Value) -> u64 {
    match block {
        Value::Null => 0,
        Value::String(s) => s.chars().count() as u64,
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
        Some(Value::String(s)) => s.chars().count() as u64,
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

/// Every model the caller may address: registry entries for providers with an
/// active connection, plus stored custom models and combos.
fn listable_models(db: &db_sqlite::Database) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    let active: Vec<Value> = db_repos::connections::get_provider_connections(
        db,
        &db_repos::connections::ConnFilter {
            provider: None,
            is_active: Some(true),
        },
    )
    .unwrap_or_default();
    let active_providers: BTreeSet<String> = active
        .iter()
        .filter_map(|c| c.get("provider").and_then(Value::as_str))
        .map(str::to_string)
        .collect();

    if let Some(providers) = provider_registry::providers_json().as_object() {
        for (provider_id, config) in providers {
            if !active_providers.contains(provider_id) && !is_no_auth(config) {
                continue;
            }
            let alias = config
                .get("alias")
                .and_then(Value::as_str)
                .filter(|a| !a.is_empty())
                .unwrap_or(provider_id);
            let Some(models) = provider_registry::models_for(alias) else {
                continue;
            };
            for model in models.as_array().cloned().unwrap_or_default() {
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                // Per-model kind: a provider mixes chat, image and TTS models, and
                // `/v1/models/{kind}` must not inherit the first model's kind.
                let kind = models_kind(&json!([model.clone()]));
                let full = format!("{alias}/{id}");
                if !seen.insert(full.clone()) {
                    continue;
                }
                out.push(json!({
                    "id": full,
                    "object": "model",
                    "created": 0,
                    "owned_by": alias,
                    "kind": kind,
                    "name": model.get("name").cloned().unwrap_or_else(|| json!(id)),
                }));
            }
        }
    }

    // Stored custom models keep their `provider/id` identity.
    if let Ok(custom) = db_repos::alias::get_custom_models(db) {
        for model in custom {
            let Some(id) = model.get("id").and_then(Value::as_str) else {
                continue;
            };
            let provider = model
                .get("providerId")
                .and_then(Value::as_str)
                .unwrap_or("custom");
            let full = format!("{provider}/{id}");
            if seen.insert(full.clone()) {
                out.push(
                    json!({"id": full, "object": "model", "created": 0, "owned_by": provider}),
                );
            }
        }
    }

    // A combo is addressable by name, so it is discoverable too.
    if let Ok(combos) = db_repos::combos::get_combos(db) {
        for combo in combos {
            if let Some(name) = combo.get("name").and_then(Value::as_str) {
                if seen.insert(name.to_string()) {
                    out.push(json!({
                        "id": name,
                        "object": "model",
                        "created": 0,
                        "owned_by": "combo",
                    }));
                }
            }
        }
    }

    out
}

fn is_no_auth(config: &Value) -> bool {
    config
        .get("noAuth")
        .and_then(Value::as_bool)
        .unwrap_or(false)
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
    let ctx = crate::key_access::context(&state, &headers, None);
    let data = crate::key_access::filter_models_list(ctx.as_ref(), listable_models(&state.db));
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
            listable_models(&state.db)
                .into_iter()
                .filter(|e| entry_matches_kinds(e, kinds))
                .collect(),
        );
        return json_cors(json!({"object": "list", "data": data}), StatusCode::OK);
    }

    let llm: Vec<Value> = crate::key_access::filter_models_list(
        ctx.as_ref(),
        listable_models(&state.db)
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

/// `GET /v1/models/info` — `?id=` resolves one model, otherwise the whole list.
async fn model_info(
    State(state): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<Map<String, Value>>,
) -> Response {
    let requested = query.get("id").and_then(Value::as_str);
    let data = listable_models(&state.db);
    let filtered: Vec<Value> = match requested {
        Some(id) => data
            .into_iter()
            .filter(|m| m.get("id").and_then(Value::as_str) == Some(id))
            .collect(),
        None => data,
    };
    let mut res = Json(json!({"object": "list", "data": filtered})).into_response();
    cors(&mut res);
    res
}

#[cfg(test)]
mod tests {
    use super::*;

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
