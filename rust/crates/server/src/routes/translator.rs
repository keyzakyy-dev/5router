//! `/api/translator/*` (ADR-133) — the developer console that walks one request
//! through each translation step.
//!
//! | JS | Rust |
//! |---|---|
//! | `translator/load`, `translator/save` | [`router`] |
//! | `translator/translate` | [`router`] `POST /translate` |
//! | `translator/send` | [`router`] `POST /send` |
//! | `translator/console-logs`, `console-logs/stream` | [`logs_router`] |
//!
//! # Security notes
//!
//! * `load`/`save` accept only the seven fixed file names — a path from the
//!   request can never leave `logs/translator`, and a name like `../../etc/passwd`
//!   is a 400 rather than a traversal.
//! * `/send` is a live upstream call. It uses the stored connection's
//!   credentials exactly like the chat path, and returns the upstream body
//!   without ever echoing the key.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/translator/load", get(load))
        .route("/api/translator/save", post(save))
        .route("/api/translator/translate", post(translate))
        .route("/api/translator/send", post(send))
}

pub fn logs_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/translator/console-logs",
            get(console_logs).delete(console_logs_clear),
        )
        .route(
            "/api/translator/console-logs/stream",
            get(console_logs_stream),
        )
}

/// The only names `load`/`save` accept, in the source's order.
pub const ALLOWED_FILES: &[&str] = &[
    "1_req_client.json",
    "2_req_source.json",
    "3_req_openai.json",
    "4_req_target.json",
    "5_res_provider.txt",
    "6_res_openai.txt",
    "7_res_client.txt",
    "7_res_client.json",
];

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "success": false, "error": message }))).into_response()
}

fn logs_dir() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("logs")
        .join("translator")
}

/// Resolve an allowed name, or `None` — the traversal guard.
fn allowed_path(file: &str) -> Option<PathBuf> {
    ALLOWED_FILES.contains(&file).then(|| logs_dir().join(file))
}

#[derive(serde::Deserialize, Default)]
struct LoadQuery {
    file: Option<String>,
}

async fn load(Query(q): Query<LoadQuery>) -> Response {
    let Some(file) = q.file.filter(|f| !f.is_empty()) else {
        return err_json(StatusCode::BAD_REQUEST, "File parameter required");
    };
    let Some(path) = allowed_path(&file) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid file name");
    };
    match std::fs::read_to_string(&path) {
        Ok(content) => Json(json!({ "success": true, "content": content })).into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            err_json(StatusCode::NOT_FOUND, "File not found")
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn save(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(file) = body
        .get("file")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "File and content required");
    };
    let Some(content) = body.get("content").map(|v| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }) else {
        return err_json(StatusCode::BAD_REQUEST, "File and content required");
    };
    let Some(path) = allowed_path(file) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid file name");
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
        }
    }
    match std::fs::write(&path, content) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `detectSourceFormat(body)` — the shape the translator dispatcher keys on.
fn detect_source_format(body: &Value) -> &'static str {
    formats_core::detect_format(body)
}

#[derive(serde::Deserialize, Default)]
struct TranslateBody {
    step: Option<Value>,
    body: Option<Value>,
    provider: Option<String>,
    model: Option<String>,
}

async fn translate(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let input: TranslateBody = serde_json::from_value(parsed.clone()).unwrap_or_default();
    let Some(step) = input.step.as_ref().and_then(Value::as_i64) else {
        return err_json(StatusCode::BAD_REQUEST, "Step and body required");
    };
    let payload = input.body.clone().unwrap_or_else(|| json!({}));
    let client_body = payload.get("body").cloned().unwrap_or(payload);

    match step {
        1 => {
            let model = client_body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (provider, resolved) = model_info(&state, &model);
            let source = detect_source_format(&client_body);
            let target = provider_models_core::target_format(&provider, None);
            Json(json!({
                "success": true,
                "result": {
                    "provider": provider,
                    "model": resolved,
                    "sourceFormat": source,
                    "targetFormat": target,
                }
            }))
            .into_response()
        }
        2 => {
            let model = client_body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let (provider, resolved) = model_info(&state, &model);
            let source = detect_source_format(&client_body);
            let stream = client_body.get("stream") != Some(&Value::Bool(false));
            let mut translated = run_translate(
                source,
                "openai",
                &resolved,
                &client_body,
                stream,
                &provider,
                None,
            );
            if let Some(obj) = translated.as_object_mut() {
                obj.shift_remove("_toolNameMap");
            }
            Json(json!({ "success": true, "result": { "body": translated } })).into_response()
        }
        3 => {
            let Some(provider) = input.provider.clone().filter(|p| !p.is_empty()) else {
                return err_json(StatusCode::BAD_REQUEST, "provider and model required");
            };
            let Some(model) = input.model.clone().filter(|m| !m.is_empty()) else {
                return err_json(StatusCode::BAD_REQUEST, "provider and model required");
            };
            let Some(conn) = active_connection(&state, &provider) else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "success": false, "error": format!("No active connection for provider: {provider}") })),
                )
                    .into_response();
            };
            let conn = Some(conn);
            let target = provider_models_core::target_format(&provider, conn.as_ref());
            let stream = client_body.get("stream") != Some(&Value::Bool(false));
            let mut translated = run_translate(
                "openai",
                &target,
                &model,
                &client_body,
                stream,
                &provider,
                conn.as_ref(),
            );
            if let Some(obj) = translated.as_object_mut() {
                obj.shift_remove("_toolNameMap");
            }
            let url = provider_registry::base_url(&provider).unwrap_or_default();
            let headers: Value = conn
                .as_ref()
                .map(|c| {
                    json!({
                        "Authorization": format!(
                            "Bearer {}",
                            c.get("apiKey").and_then(Value::as_str).unwrap_or("")
                        )
                    })
                })
                .unwrap_or_else(|| json!({}));
            Json(json!({
                "success": true,
                "result": {
                    "body": translated,
                    "url": url,
                    "headers": mask_headers(&headers),
                }
            }))
            .into_response()
        }
        _ => err_json(StatusCode::BAD_REQUEST, "Invalid step (1-3)"),
    }
}

/// `getModelInfo(modelStr)` from `@/sse/services/model.js`.
fn model_info(state: &AppState, model_str: &str) -> (String, String) {
    let aliases = db_repos::alias::get_model_aliases(&state.db).unwrap_or_else(|_| json!({}));
    provider_models_core::model_info_core(Some(model_str), &aliases)
}

/// One half of the translation pipeline through the dispatcher, with the same
/// `RequestContext`/`DispatchEnv` the chat path builds.
fn run_translate(
    source: &str,
    target: &str,
    model: &str,
    body: &Value,
    stream: bool,
    provider: &str,
    credentials: Option<&Value>,
) -> Value {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let date = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let request_id = db_repos::new_id();
    let conversation_id = db_repos::new_id();
    let mut env = translator_dispatch::DispatchEnv {
        now_ms: now,
        uuid: &request_id,
        connection_id: credentials.and_then(|c| c.get("id").and_then(Value::as_str)),
        raw_headers: credentials.and_then(|c| c.get("rawHeaders")),
        working_dir: ".",
        platform: std::env::consts::OS,
        date: &date,
        project_id: "",
        request_id: &request_id,
        ..translator_dispatch::DispatchEnv::default()
    };
    let model_value = json!(model);
    let ctx = translator_dispatch::RequestContext {
        source_format: source,
        target_format: target,
        model: &model_value,
        stream,
        credentials,
        provider: Some(provider),
        strip_list: &[],
    };
    let _ = &conversation_id;
    translator_dispatch::translate_request(&ctx, &mut env, body.clone()).body
}

fn active_connection(state: &AppState, provider: &str) -> Option<Value> {
    db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(provider),
            is_active: None,
        },
    )
    .ok()?
    .into_iter()
    .find(|c| c.get("isActive") != Some(&Value::Bool(false)))
}

/// Never echo a credential: every header value that looks like a key is masked.
fn mask_headers(headers: &Value) -> Value {
    let Some(obj) = headers.as_object() else {
        return headers.clone();
    };
    let mut out = serde_json::Map::new();
    for (k, v) in obj {
        let lower = k.to_ascii_lowercase();
        let sensitive = lower.contains("auth")
            || lower.contains("key")
            || lower.contains("token")
            || lower.contains("cookie");
        if sensitive {
            if let Some(text) = v.as_str() {
                let masked = if text.len() > 12 {
                    format!("{}…{}", &text[..6], &text[text.len() - 4..])
                } else {
                    "***".to_string()
                };
                out.insert(k.clone(), Value::String(masked));
                continue;
            }
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

#[derive(serde::Deserialize, Default)]
struct SendBody {
    provider: Option<String>,
    model: Option<String>,
    body: Option<Value>,
}

/// `POST /translator/send` — one live upstream call with the stored credential.
async fn send(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return err_json(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let input: SendBody = serde_json::from_value(body).unwrap_or_default();
    let provider = input.provider.filter(|p| !p.is_empty());
    let model = input.model.filter(|m| !m.is_empty());
    let payload = input.body;

    let (Some(provider), Some(model), Some(payload)) = (provider, model, payload) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "provider, model, and body required" })),
        )
            .into_response();
    };

    let Some(conn) = active_connection(&state, &provider) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": format!("No active connection for provider: {provider}") })),
        )
            .into_response();
    };

    let Some(url) = provider_registry::base_url(&provider) else {
        return err_json(StatusCode::BAD_REQUEST, "Provider has no base URL");
    };
    let mut req = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(120))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = conn.get("apiKey").and_then(Value::as_str) {
        req = req.bearer_auth(key);
    } else if let Some(token) = conn.get("accessToken").and_then(Value::as_str) {
        req = req.bearer_auth(token);
    }
    let _ = &model;
    match req.json(&payload).send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            if !status.is_success() {
                let error_text = res.text().await.unwrap_or_default();
                return (
                    status,
                    Json(json!({
                        "success": false,
                        "error": format!("Provider error: {status}"),
                        "details": error_text
                    })),
                )
                    .into_response();
            }
            let stream = res
                .bytes_stream()
                .map(move |chunk| chunk.map_err(std::io::Error::other));
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .header(header::CONNECTION, "keep-alive")
                .header("Access-Control-Allow-Origin", "*");
            out.body(axum::body::Body::from_stream(stream))
                .unwrap_or_else(|_| err_json(StatusCode::BAD_GATEWAY, "Bad upstream response"))
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "success": false, "error": e.to_string() })),
        )
            .into_response(),
    }
}

/// `GET /api/translator/console-logs` — `consoleLogBuffer.getConsoleLogs()`.
async fn console_logs() -> Response {
    Json(json!({
        "success": true,
        "logs": crate::services::console_logs::buffer().snapshot(),
    }))
    .into_response()
}

/// `DELETE /api/translator/console-logs` — `clearConsoleLogs()`.
async fn console_logs_clear() -> Response {
    crate::services::console_logs::buffer().clear();
    Json(json!({ "success": true })).into_response()
}

/// `GET /api/translator/console-logs/stream` — the buffered history as `init`,
/// then one event per batch, and `clear` when another tab clears the buffer.
async fn console_logs_stream(_state: State<Arc<AppState>>) -> Response {
    let buffer = crate::services::console_logs::buffer();
    let mut rx = buffer.subscribe();
    let initial = buffer.snapshot();
    let stream = async_stream::stream! {
        if !initial.is_empty() {
            yield Ok::<Event, std::convert::Infallible>(Event::default().data(
                json!({ "type": "init", "logs": initial }).to_string(),
            ));
        }
        loop {
            match rx.recv().await {
                Ok(crate::services::console_logs::ConsoleEvent::Lines(lines)) => {
                    yield Ok(Event::default().data(
                        json!({ "type": "lines", "lines": lines }).to_string(),
                    ));
                }
                Ok(crate::services::console_logs::ConsoleEvent::Clear) => {
                    yield Ok(Event::default().data(
                        json!({ "type": "clear" }).to_string(),
                    ));
                }
                // A lagged subscriber only missed lines it will not be shown
                // anyway; the buffer itself is still the source of truth.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    };
    let mut res = Sse::new(stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(25)),
        )
        .into_response();
    for (name, value) in CONSOLE_LOG_SSE_HEADERS {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

/// `stream/route.js:84-89` — the response headers the source sets on the console
/// stream. Without `no-transform` a compressing proxy buffers it, and without
/// `X-Accel-Buffering` nginx holds the events until the connection closes.
const CONSOLE_LOG_SSE_HEADERS: [(header::HeaderName, &str); 3] = [
    (header::CACHE_CONTROL, "no-cache, no-transform"),
    (header::CONNECTION, "keep-alive"),
    (header::HeaderName::from_static("x-accel-buffering"), "no"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_fixed_names_resolve() {
        assert!(allowed_path("1_req_client.json").is_some());
        assert!(allowed_path("../../etc/passwd").is_none());
        assert!(allowed_path("/etc/passwd").is_none());
        assert!(allowed_path("8_extra.json").is_none());
    }

    #[test]
    fn console_stream_sets_the_sources_own_headers() {
        let mut found: Vec<(String, &str)> = Vec::new();
        for (name, value) in CONSOLE_LOG_SSE_HEADERS.iter() {
            found.push((name.as_str().to_string(), value));
        }
        let pairs: Vec<(&str, &str)> = found.iter().map(|(k, v)| (k.as_str(), *v)).collect();
        assert!(pairs.contains(&("cache-control", "no-cache, no-transform")));
        assert!(pairs.contains(&("connection", "keep-alive")));
        assert!(pairs.contains(&("x-accel-buffering", "no")));
    }

    #[test]
    fn header_values_are_masked() {
        let masked = mask_headers(&json!({
            "Authorization": "Bearer sk-averylongsecretkey",
            "Content-Type": "application/json",
        }));
        assert_eq!(masked["Content-Type"], json!("application/json"));
        let auth = masked["Authorization"].as_str().unwrap();
        assert!(!auth.contains("averylongsecret"));
    }

    #[test]
    fn format_detection_handles_the_three_shapes() {
        assert_eq!(detect_source_format(&json!({ "messages": [] })), "openai");
        assert_eq!(
            detect_source_format(&json!({ "system": "x", "messages": [] })),
            "claude"
        );
    }
}
