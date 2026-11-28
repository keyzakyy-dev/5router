//! `/api/provider-nodes*` — the OpenAI/Anthropic-compatible and custom-embedding
//! node registry (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `provider-nodes/route.js` | [`router`] |
//! | `provider-nodes/[id]/route.js` | [`router`] `{id}` |
//! | `provider-nodes/validate/route.js` | [`validate_router`] |
//!
//! # Security notes
//!
//! `POST /api/provider-nodes/validate` performs an outbound request to a
//! caller-supplied URL. A remote caller is SSRF-filtered (`assert_public_url`);
//! a loopback caller may reach a self-hosted node. The API key is used in the
//! outbound header only and is never echoed in the response.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use db_repos::connections::{
    delete_provider_connections_by_provider, get_provider_connections, update_provider_connection,
    ConnFilter,
};
use db_repos::nodes::{
    create_provider_node, delete_provider_node, get_provider_node_by_id, get_provider_nodes,
    update_provider_node,
};
use provider_registry::ui::{
    ANTHROPIC_COMPATIBLE_PREFIX, CUSTOM_EMBEDDING_PREFIX, OPENAI_COMPATIBLE_PREFIX,
};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/provider-nodes", get(list).post(create))
        .route(
            "/api/provider-nodes/{id}",
            axum::routing::put(update).delete(remove),
        )
}

pub fn validate_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/provider-nodes/validate", post(validate))
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `generateId()` — the source's short random id for node keys.
fn generate_id() -> String {
    use rand::Rng;
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::thread_rng();
    (0..12)
        .map(|_| ALPHABET[rng.gen_range(0..ALPHABET.len())] as char)
        .collect()
}

fn strip_messages(mut base: String) -> String {
    base = base.trim_end_matches('/').to_string();
    if base.ends_with("/messages") {
        base.truncate(base.len() - "/messages".len());
    }
    base
}

fn strip_embeddings(mut base: String) -> String {
    base = base.trim_end_matches('/').to_string();
    if base.ends_with("/embeddings") {
        base.truncate(base.len() - "/embeddings".len());
    }
    base
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    match get_provider_nodes(&state.db, None) {
        Ok(nodes) => Json(json!({ "nodes": nodes })).into_response(),
        Err(e) => {
            eprintln!("Error fetching provider nodes: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch provider nodes",
            )
        }
    }
}

async fn create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let prefix = body
        .get("prefix")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let api_type = body.get("apiType").and_then(Value::as_str).unwrap_or("");
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let node_type = body
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("openai-compatible");

    if name.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Name is required");
    }
    if prefix.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Prefix is required");
    }

    let (id, payload) = match node_type {
        "openai-compatible" => {
            if !matches!(api_type, "chat" | "responses") {
                return err_json(
                    StatusCode::BAD_REQUEST,
                    "Invalid OpenAI compatible API type",
                );
            }
            (
                format!("{OPENAI_COMPATIBLE_PREFIX}{api_type}-{}", generate_id()),
                json!({
                    "id": format!("{OPENAI_COMPATIBLE_PREFIX}{api_type}-{}", generate_id()),
                    "type": "openai-compatible",
                    "prefix": prefix,
                    "apiType": api_type,
                    "baseUrl": if base_url.is_empty() { "https://api.openai.com/v1".into() } else { base_url },
                    "name": name,
                }),
            )
        }
        "custom-embedding" => (
            format!("{CUSTOM_EMBEDDING_PREFIX}{}", generate_id()),
            json!({
                "type": "custom-embedding",
                "prefix": prefix,
                "baseUrl": strip_embeddings(if base_url.is_empty() {
                    "https://api.openai.com/v1".into()
                } else { base_url }),
                "name": name,
            }),
        ),
        "anthropic-compatible" => (
            format!("{ANTHROPIC_COMPATIBLE_PREFIX}{}", generate_id()),
            json!({
                "type": "anthropic-compatible",
                "prefix": prefix,
                "baseUrl": strip_messages(if base_url.is_empty() {
                    "https://api.anthropic.com/v1".into()
                } else { base_url }),
                "name": name,
            }),
        ),
        _ => return err_json(StatusCode::BAD_REQUEST, "Invalid provider node type"),
    };

    let mut payload = payload;
    payload["id"] = Value::String(id);
    match create_provider_node(&state.db, &payload, &db_repos::now_iso()) {
        Ok(node) => (StatusCode::CREATED, Json(json!({ "node": node }))).into_response(),
        Err(e) => {
            eprintln!("Error creating provider node: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create provider node",
            )
        }
    }
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let node = match get_provider_node_by_id(&state.db, &id) {
        Ok(Some(n)) => n,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            )
        }
    };
    let node_type = node.get("type").and_then(Value::as_str).unwrap_or("");
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let prefix = body
        .get("prefix")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let api_type = body.get("apiType").and_then(Value::as_str).unwrap_or("");
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if name.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Name is required");
    }
    if prefix.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Prefix is required");
    }
    if node_type == "openai-compatible" && !matches!(api_type, "chat" | "responses") {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Invalid OpenAI compatible API type",
        );
    }
    if base_url.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Base URL is required");
    }

    let sanitized = match node_type {
        "anthropic-compatible" => strip_messages(base_url.clone()),
        "custom-embedding" => strip_embeddings(base_url.clone()),
        _ => base_url.clone(),
    };

    let mut updates = json!({ "name": name, "prefix": prefix, "baseUrl": sanitized });
    if node_type == "openai-compatible" {
        updates["apiType"] = Value::String(api_type.to_string());
    }

    let updated = match update_provider_node(&state.db, &id, &updates, &db_repos::now_iso()) {
        Ok(Some(u)) => u,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(e) => {
            eprintln!("Error updating provider node: {e}");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update provider node",
            );
        }
    };

    // Connections inherit the node's new prefix/baseUrl — otherwise a connection
    // created before the edit keeps routing to the old endpoint.
    let conns = get_provider_connections(
        &state.db,
        &ConnFilter {
            provider: Some(&id),
            is_active: None,
        },
    )
    .unwrap_or_default();
    let updated_name = updated.get("name").cloned().unwrap_or(Value::Null);
    for conn in conns {
        let mut psd = conn
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        psd.insert("prefix".into(), Value::String(prefix.clone()));
        if node_type == "openai-compatible" {
            psd.insert("apiType".into(), Value::String(api_type.to_string()));
        }
        psd.insert("baseUrl".into(), Value::String(sanitized.clone()));
        psd.insert("nodeName".into(), updated_name.clone());
        if let Some(cid) = conn.get("id").and_then(Value::as_str) {
            let _ = update_provider_connection(
                &state.db,
                cid,
                &json!({ "providerSpecificData": Value::Object(psd) }),
                &db_repos::now_iso(),
            );
        }
    }

    Json(json!({ "node": updated })).into_response()
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_provider_node_by_id(&state.db, &id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Provider node not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete provider node",
            )
        }
    }
    if let Err(e) = delete_provider_connections_by_provider(&state.db, &id) {
        eprintln!("Error deleting node connections: {e}");
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete provider node",
        );
    }
    match delete_provider_node(&state.db, &id) {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(e) => {
            eprintln!("Error deleting provider node: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete provider node",
            )
        }
    }
}

fn describe_net_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "Request timeout (>10s) - provider node not responding".into();
    }
    if e.is_connect() {
        return "Connection refused - provider node offline or unreachable".into();
    }
    "Network connection failed - check URL and network connectivity".into()
}

fn models_error(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        404 => "/models endpoint not found - try chat validation with model ID".into(),
        s if s >= 500 => "Server error - try again later".into(),
        s => format!("Unexpected response ({s})"),
    }
}

fn chat_error(status: u16) -> String {
    match status {
        401 | 403 => "API key unauthorized".into(),
        400 => "Invalid model or bad request".into(),
        404 => "Chat endpoint not found".into(),
        s if s >= 500 => "Server error - try again later".into(),
        s => format!("Chat request failed ({s})"),
    }
}

fn caller_is_local(headers: &http::HeaderMap) -> bool {
    headers
        .get("x-5r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|ip| ip == "127.0.0.1" || ip == "::1" || ip == "::ffff:127.0.0.1")
        .unwrap_or(false)
}

async fn validate(
    State(state): State<Arc<AppState>>,
    headers: http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
    let model_id = body
        .get("modelId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    if base_url.is_empty() || api_key.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Base URL and API key required");
    }
    if reqwest::Url::parse(&base_url).is_err() {
        return err_json(StatusCode::BAD_REQUEST, "Invalid URL format");
    }
    if !caller_is_local(&headers) && ssrf_guard_core::assert_public_url(&base_url).is_err() {
        return err_json(StatusCode::BAD_REQUEST, "URL not allowed");
    }
    let http = &state.http;

    if kind == "custom-embedding" {
        let base = base_url.trim().trim_end_matches('/');
        if model_id.is_empty() {
            return Json(
                json!({ "valid": false, "error": "Model ID required for embedding validation" }),
            )
            .into_response();
        }
        let res = http
            .post(format!("{base}/embeddings"))
            .timeout(std::time::Duration::from_secs(10))
            .bearer_auth(&api_key)
            .json(&json!({ "model": model_id, "input": "ping" }))
            .send()
            .await;
        return match res {
            Ok(r) if r.status().is_success() => {
                let data: Value = r.json().await.unwrap_or(Value::Null);
                let dims = data
                    .get("data")
                    .and_then(|d| d.get(0))
                    .and_then(|d| d.get("embedding"))
                    .and_then(Value::as_array)
                    .map(|a| a.len());
                Json(json!({ "valid": true, "method": "embeddings", "dimensions": dims }))
                    .into_response()
            }
            Ok(r) => {
                let status = r.status().as_u16();
                if status == 401 || status == 403 {
                    return Json(json!({ "valid": false, "error": "API key unauthorized" }))
                        .into_response();
                }
                let text = r.text().await.unwrap_or_default();
                let suffix = if text.is_empty() {
                    String::new()
                } else {
                    format!(": {}", text.chars().take(200).collect::<String>())
                };
                Json(json!({
                    "valid": false,
                    "error": format!("Embeddings request failed ({status}){suffix}"),
                    "method": "embeddings",
                }))
                .into_response()
            }
            Err(e) => {
                Json(json!({ "valid": false, "error": describe_net_error(&e) })).into_response()
            }
        };
    }

    if kind == "anthropic-compatible" {
        let base = strip_messages(base_url.clone());
        let res = http
            .get(format!("{base}/models"))
            .timeout(std::time::Duration::from_secs(10))
            .header("x-api-key", &api_key)
            .header("anthropic-version", "2023-06-01")
            .bearer_auth(&api_key)
            .send()
            .await;
        return match res {
            Ok(r) if r.status().is_success() => Json(json!({ "valid": true })).into_response(),
            Ok(r) => {
                let status = r.status().as_u16();
                if status == 401 || status == 403 {
                    return Json(json!({ "valid": false, "error": "API key unauthorized" }))
                        .into_response();
                }
                if model_id.is_empty() {
                    return Json(json!({ "valid": false, "error": models_error(status) }))
                        .into_response();
                }
                let chat = http
                    .post(format!("{base}/chat/completions"))
                    .timeout(std::time::Duration::from_secs(10))
                    .bearer_auth(&api_key)
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01")
                    .json(&json!({
                        "model": model_id,
                        "messages": [{ "role": "user", "content": "ping" }],
                        "max_tokens": 1,
                    }))
                    .send()
                    .await;
                match chat {
                    Ok(c) if c.status().is_success() => {
                        Json(json!({ "valid": true, "method": "chat" })).into_response()
                    }
                    Ok(c) => {
                        let s = c.status().as_u16();
                        Json(json!({ "valid": false, "error": chat_error(s), "method": "chat" }))
                            .into_response()
                    }
                    Err(e) => Json(json!({ "valid": false, "error": describe_net_error(&e) }))
                        .into_response(),
                }
            }
            Err(e) => {
                Json(json!({ "valid": false, "error": describe_net_error(&e) })).into_response()
            }
        };
    }

    let base = base_url.trim().trim_end_matches('/');
    let res = http
        .get(format!("{base}/models"))
        .timeout(std::time::Duration::from_secs(10))
        .bearer_auth(&api_key)
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => Json(json!({ "valid": true })).into_response(),
        Ok(r) => {
            let status = r.status().as_u16();
            if status == 401 || status == 403 {
                return Json(json!({ "valid": false, "error": "API key unauthorized" }))
                    .into_response();
            }
            if model_id.is_empty() {
                return Json(json!({ "valid": false, "error": models_error(status) }))
                    .into_response();
            }
            let chat = http
                .post(format!("{base}/chat/completions"))
                .timeout(std::time::Duration::from_secs(10))
                .bearer_auth(&api_key)
                .json(&json!({
                    "model": model_id,
                    "messages": [{ "role": "user", "content": "ping" }],
                    "max_tokens": 1,
                }))
                .send()
                .await;
            match chat {
                Ok(c) if c.status().is_success() => {
                    Json(json!({ "valid": true, "method": "chat" })).into_response()
                }
                Ok(c) => {
                    let s = c.status().as_u16();
                    Json(json!({ "valid": false, "error": chat_error(s), "method": "chat" }))
                        .into_response()
                }
                Err(e) => {
                    Json(json!({ "valid": false, "error": describe_net_error(&e) })).into_response()
                }
            }
        }
        Err(e) => Json(json!({ "valid": false, "error": describe_net_error(&e) })).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_url_sanitizers_strip_the_endpoint_suffix() {
        assert_eq!(
            strip_messages("https://x/v1/messages/".into()),
            "https://x/v1"
        );
        assert_eq!(
            strip_embeddings("https://x/v1/embeddings".into()),
            "https://x/v1"
        );
        assert_eq!(strip_messages("https://x/v1".into()), "https://x/v1");
    }

    #[test]
    fn generate_id_is_lowercase_alnum() {
        let id = generate_id();
        assert_eq!(id.len(), 12);
        assert!(id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    }
}
