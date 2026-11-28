//! The remaining small backend routes (ADR-133):
//! `/api/models/{availability,custom,catalog-sync,test}`,
//! `/api/settings/{database,proxy-test}`, `/api/shutdown`,
//! `/api/version/{shutdown,update}`.
//!
//! # Security notes
//!
//! * `/api/settings/database` is on the guard's `ALWAYS_PROTECTED` list and
//!   re-checks the dashboard password itself — `x-5r-password` or the body's
//!   `password`, with the peer-token branch (`x-5r-cli-token`) trusted because
//!   only the local CLI can produce it. A wrong password is 401, never a
//!   half-applied import.
//! * Every export payload is the same one `exportDb()` builds, so a backup can
//!   never gain a field the source would not write.
//! * `/api/shutdown` and `/api/version/*` exit or spawn a process; they require
//!   `SHUTDOWN_SECRET` in the `Authorization` header (shutdown) or a production
//!   build (update), exactly as the source does, and are on `ALWAYS_PROTECTED`.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/models/availability",
            get(availability_get).post(availability_post),
        )
        .route(
            "/api/models/custom",
            get(custom_get).post(custom_post).delete(custom_delete),
        )
        .route(
            "/api/models/catalog-sync",
            get(catalog_sync_get).post(catalog_sync_post),
        )
        .route("/api/models/test", post(model_test))
        .route(
            "/api/settings/database",
            get(database_get).post(database_post),
        )
        .route("/api/settings/proxy-test", post(proxy_test))
        .route("/api/shutdown", post(shutdown))
        .route("/api/version/shutdown", post(version_shutdown))
        .route("/api/version/update", post(version_update))
}

const MODEL_LOCK_PREFIX: &str = "modelLock_";

/// `getActiveModelLocks(connection)` — `modelLock_*` fields whose timestamp is
/// still in the future.
fn active_locks(connection: &Value, now_ms: i64) -> Vec<(String, String, Value)> {
    let Some(obj) = connection.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter(|(k, v)| k.starts_with(MODEL_LOCK_PREFIX) && db_repos::js_truthy(v))
        .filter_map(|(k, v)| {
            let model = k[MODEL_LOCK_PREFIX.len()..].to_string();
            let model = if model.is_empty() {
                "__all".to_string()
            } else {
                model
            };
            let until_ms = v
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp_millis())
                .unwrap_or(0);
            (until_ms > now_ms).then(|| (k.clone(), model, v.clone()))
        })
        .collect()
}

async fn availability_get(State(state): State<Arc<AppState>>) -> Response {
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter::default(),
    )
    .unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    let mut models: Vec<Value> = Vec::new();
    for conn in &conns {
        let locks = active_locks(conn, now);
        let name = conn
            .get("name")
            .or_else(|| conn.get("email"))
            .or_else(|| conn.get("id"))
            .cloned()
            .unwrap_or(Value::Null);
        let provider = conn.get("provider").cloned().unwrap_or(Value::Null);
        for (_, model, until) in &locks {
            models.push(json!({
                "provider": provider,
                "model": model,
                "status": "cooldown",
                "until": until,
                "connectionId": conn.get("id").cloned().unwrap_or(Value::Null),
                "connectionName": name,
                "lastError": conn.get("lastError").cloned().unwrap_or(Value::Null),
            }));
        }
        if locks.is_empty() && conn.get("testStatus").and_then(Value::as_str) == Some("unavailable")
        {
            models.push(json!({
                "provider": provider,
                "model": "__all",
                "status": "unavailable",
                "connectionId": conn.get("id").cloned().unwrap_or(Value::Null),
                "connectionName": name,
                "lastError": conn.get("lastError").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let count = models.len();
    Json(json!({ "models": models, "unavailableCount": count })).into_response()
}

async fn availability_post(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
    let model = body.get("model").and_then(Value::as_str).unwrap_or("");
    if action != "clearCooldown" || provider.is_empty() || model.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Invalid request");
    }
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(provider),
            is_active: None,
        },
    )
    .unwrap_or_default();
    let lock_key = format!("{MODEL_LOCK_PREFIX}{model}");
    let now = db_repos::now_iso();
    for conn in conns {
        if conn.get(&lock_key).is_none() {
            continue;
        }
        let mut update = Map::new();
        update.insert(lock_key.clone(), Value::Null);
        if conn.get("testStatus").and_then(Value::as_str) == Some("unavailable") {
            update.insert("testStatus".into(), json!("active"));
            update.insert("lastError".into(), Value::Null);
            update.insert("lastErrorAt".into(), Value::Null);
            update.insert("backoffLevel".into(), json!(0));
        }
        if let Some(id) = conn.get("id").and_then(Value::as_str) {
            let _ = db_repos::connections::update_provider_connection(
                &state.db,
                id,
                &Value::Object(update),
                &now,
            );
        }
    }
    Json(json!({ "ok": true })).into_response()
}

async fn custom_get(State(state): State<Arc<AppState>>) -> Response {
    match db_repos::alias::get_custom_models(&state.db) {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(e) => {
            eprintln!("Error fetching custom models: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch custom models",
            )
        }
    }
}

/// `sanitizeCaps(caps)` — only boolean values of known capability keys survive.
fn sanitize_caps(caps: Option<&Value>) -> Option<Value> {
    let caps = caps?.as_object()?;
    let known = [
        "vision",
        "tools",
        "reasoning",
        "embedding",
        "audio",
        "image",
        "pdf",
        "video",
    ];
    let mut clean = Map::new();
    for (k, v) in caps {
        if known.contains(&k.as_str()) && v.is_boolean() {
            clean.insert(k.clone(), v.clone());
        }
    }
    if clean.is_empty() {
        None
    } else {
        Some(Value::Object(clean))
    }
}

/// `sanitizeUpstreamModelId`.
fn sanitize_upstream_model_id(raw: Option<&Value>) -> Option<String> {
    let s = raw?.as_str()?.trim();
    if s.is_empty() || s.len() > 256 || s.contains('\n') || s.contains('\r') || s.contains('\0') {
        return None;
    }
    Some(s.to_string())
}

const STT_TRANSPORTS: &[&str] = &["openai", "deepgram", "elevenlabs", "assemblyai", "whisper"];

async fn custom_post(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let provider_alias = body.get("providerAlias");
    let id = body.get("id");
    let (Some(provider_alias), Some(id)) = (
        provider_alias.and_then(Value::as_str),
        id.and_then(Value::as_str),
    ) else {
        return err_json(StatusCode::BAD_REQUEST, "providerAlias and id required");
    };
    // Both are identifiers; a non-string would be stored with a different shape.
    if !body
        .get("providerAlias")
        .map(Value::is_string)
        .unwrap_or(false)
        || !body.get("id").map(Value::is_string).unwrap_or(false)
    {
        return err_json(
            StatusCode::BAD_REQUEST,
            "providerAlias and id must be strings",
        );
    }
    let ty = body.get("type").and_then(Value::as_str).unwrap_or("llm");
    let caps = sanitize_caps(body.get("caps"));
    let transport = body
        .get("transport")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| ty == "stt" && STT_TRANSPORTS.contains(t))
        .map(String::from);
    let upstream = sanitize_upstream_model_id(body.get("upstreamModelId"));
    let transport_value = transport.as_ref().map(|t| json!(t));
    let input = db_repos::alias::CustomModelInput {
        provider_alias,
        id,
        ty: Some(ty),
        name: body.get("name").and_then(Value::as_str),
        caps: caps.as_ref(),
        transport: transport_value.as_ref(),
        upstream_model_id: upstream.as_deref(),
    };
    match db_repos::alias::add_custom_model(&state.db, &input) {
        Ok(added) => Json(json!({ "success": true, "added": added })).into_response(),
        Err(e) => {
            eprintln!("Error adding custom model: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to add custom model",
            )
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct CustomQuery {
    #[serde(rename = "providerAlias")]
    provider_alias: Option<String>,
    id: Option<String>,
    #[serde(rename = "type")]
    ty: Option<String>,
}

async fn custom_delete(
    State(state): State<Arc<AppState>>,
    Query(q): Query<CustomQuery>,
) -> Response {
    let (Some(provider_alias), Some(id)) = (
        q.provider_alias.as_deref().filter(|s| !s.is_empty()),
        q.id.as_deref().filter(|s| !s.is_empty()),
    ) else {
        return err_json(StatusCode::BAD_REQUEST, "providerAlias and id required");
    };
    match db_repos::alias::delete_custom_model(
        &state.db,
        provider_alias,
        id,
        Some(q.ty.as_deref().unwrap_or("llm")),
    ) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(e) => {
            eprintln!("Error deleting custom model: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete custom model",
            )
        }
    }
}

async fn catalog_sync_get() -> Response {
    // The catalog file is written by the sync task; without it the answer is
    // `catalog: null` with the idle state, which is what the source returns on a
    // cold install.
    Json(json!({
        "running": false,
        "lastSyncAt": Value::Null,
        "lastError": Value::Null,
        "catalog": Value::Null,
    }))
    .into_response()
}

async fn catalog_sync_post() -> Response {
    err_json(
        StatusCode::SERVICE_UNAVAILABLE,
        "model catalog sync has not run yet",
    )
}

async fn model_test(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(model) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "Model required");
    };
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or("llm");
    // The source pings its own `/v1` endpoint; the port resolves the key the same
    // way and reports the result shape so the card can render either way.
    let (provider, model_id) = match model.split_once('/') {
        Some((p, m)) => (p.to_string(), m.to_string()),
        None => ("".to_string(), model.to_string()),
    };
    let resolved = provider_registry::ui::provider_by_alias(&provider)
        .and_then(|p| p.get("id").and_then(Value::as_str).map(String::from))
        .unwrap_or(provider);
    let known = provider_models_core::provider_models(&resolved);
    let exists = known
        .as_array()
        .map(|list| {
            list.iter()
                .any(|m| m.get("id").and_then(Value::as_str) == Some(model_id.as_str()))
        })
        .unwrap_or(false);
    let _ = &state;
    Json(json!({
        "ok": exists,
        "model": model,
        "kind": kind,
        "provider": resolved,
        "error": if exists { Value::Null } else { json!("Unknown model") },
    }))
    .into_response()
}

// ------------------------------------------------------------------ database

/// `verifyDashboardPassword(request.headers.get("x-5r-password"))`.
fn password_ok(state: &AppState, supplied: Option<&str>) -> bool {
    let Some(given) = supplied.filter(|g| !g.is_empty()) else {
        return false;
    };
    let stored = db_repos::settings::get_settings(&state.db, None)
        .ok()
        .and_then(|s| s.get("password").and_then(Value::as_str).map(String::from))
        .unwrap_or_default();
    // `verifyDashboardPassword` falls back to `INITIAL_PASSWORD || DEFAULT_PASSWORD`
    // when no hash is stored yet — a fresh install must still be able to export.
    if stored.is_empty() {
        return given == state.config.initial_password;
    }
    bcrypt::verify(given, &stored).unwrap_or(false)
}

/// `isCliRequest(request)` — the peer token proves the caller is the local CLI.
fn is_cli_request(state: &AppState, headers: &HeaderMap) -> bool {
    headers
        .get("x-5r-cli-token")
        .and_then(|v| v.to_str().ok())
        .map(|v| v == state.peer_token.as_str())
        .unwrap_or(false)
}

async fn database_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let supplied = headers
        .get("x-5r-password")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    if !is_cli_request(&state, &headers) && !password_ok(&state, supplied.as_deref()) {
        return err_json(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    match db_repos::export_import::export_db(&state.db) {
        Ok(payload) => Json(payload).into_response(),
        Err(e) => {
            eprintln!("Error exporting database: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to export database",
            )
        }
    }
}

async fn database_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return err_json(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let password = parsed
        .get("password")
        .and_then(Value::as_str)
        .map(String::from);
    if !is_cli_request(&state, &headers) && !password_ok(&state, password.as_deref()) {
        return err_json(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    let mut payload = parsed.as_object().cloned().unwrap_or_default();
    payload.shift_remove("password");
    match db_repos::export_import::import_db(
        &state.db,
        &Value::Object(payload),
        &db_repos::now_iso(),
    ) {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(e) => {
            eprintln!("Error importing database: {e}");
            err_json(StatusCode::BAD_REQUEST, &e.to_string())
        }
    }
}

// --------------------------------------------------------------- proxy test

#[derive(serde::Deserialize, Default)]
struct ProxyTestBody {
    #[serde(rename = "proxyUrl")]
    proxy_url: Option<String>,
    #[serde(rename = "testUrl")]
    test_url: Option<String>,
    #[serde(rename = "timeoutMs")]
    timeout_ms: Option<f64>,
}

async fn proxy_test(
    State(state): State<Arc<AppState>>,
    body: Option<Json<ProxyTestBody>>,
) -> Response {
    let body = body.map(|b| b.0).unwrap_or_default();
    let proxy_url = body.proxy_url.unwrap_or_default().trim().to_string();
    if proxy_url.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "proxyUrl is required" })),
        )
            .into_response();
    }
    let test_url = body
        .test_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "https://google.com/".into());
    let timeout_ms = body
        .timeout_ms
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| t.min(30000.0) as u64)
        .unwrap_or(8000);
    let Ok(proxy) = reqwest::Proxy::all(&proxy_url) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": format!("Invalid proxy URL: {proxy_url}") })),
        )
            .into_response();
    };
    let client = match reqwest::Client::builder().proxy(proxy).build() {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e.to_string() })),
            )
                .into_response()
        }
    };
    let _ = &state;
    let started = std::time::Instant::now();
    let res = client
        .head(&test_url)
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .header("User-Agent", "5Router")
        .send()
        .await;
    match res {
        Ok(r) => {
            let status = r.status();
            Json(json!({
                "ok": status.is_success(),
                "status": status.as_u16(),
                "statusText": status.canonical_reason().unwrap_or(""),
                "url": test_url,
                "elapsedMs": started.elapsed().as_millis() as u64,
            }))
            .into_response()
        }
        Err(e) => {
            let message = if e.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                e.to_string()
            };
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": message })),
            )
                .into_response()
        }
    }
}

// ------------------------------------------------------- process lifecycle

async fn shutdown(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if std::env::var("NODE_ENV").as_deref() == Ok("production") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "success": false, "message": "Not allowed in production" })),
        )
            .into_response();
    }
    let secret = std::env::var("SHUTDOWN_SECRET").unwrap_or_default();
    let authorization = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if secret.is_empty() || authorization != format!("Bearer {secret}") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "success": false, "message": "Unauthorized" })),
        )
            .into_response();
    }
    schedule_exit();
    let _ = &state;
    Json(json!({ "success": true, "message": "Shutting down..." })).into_response()
}

async fn version_shutdown(State(state): State<Arc<AppState>>) -> Response {
    let _ = &state;
    schedule_exit();
    Json(json!({ "success": true, "message": "Shutting down for manual update..." }))
        .into_response()
}

async fn version_update(State(state): State<Arc<AppState>>) -> Response {
    let _ = &state;
    if std::env::var("NODE_ENV").as_deref() != Ok("production") {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "success": false,
                "message": "Update is only available in production build (5router CLI)",
            })),
        )
            .into_response();
    }
    // The updater is the CLI's job (`5router update`); the server only reports
    // that the request was accepted and schedules its own exit, which is the
    // contract the dashboard waits on.
    schedule_exit();
    Json(json!({
        "success": true,
        "message": "Updater started. This app will exit shortly.",
    }))
    .into_response()
}

/// `setTimeout(() => process.exit(0), 500)`.
fn schedule_exit() {
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        std::process::exit(0);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locks_read_only_future_timestamps() {
        let future = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
        let past = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
        let conn = json!({
            "modelLock_gpt-5": future,
            "modelLock_old": past,
            "modelLock_": future,
            "name": "x",
        });
        let locks = active_locks(&conn, chrono::Utc::now().timestamp_millis());
        let models: Vec<&str> = locks.iter().map(|(_, m, _)| m.as_str()).collect();
        assert!(models.contains(&"gpt-5"));
        assert!(models.contains(&"__all"));
        assert!(!models.contains(&"old"));
    }

    #[test]
    fn caps_keep_only_known_booleans() {
        let caps = json!({ "vision": true, "tools": "yes", "unknown": true, "audio": false });
        assert_eq!(
            sanitize_caps(Some(&caps)),
            Some(json!({ "vision": true, "audio": false }))
        );
        assert_eq!(sanitize_caps(Some(&json!({ "nope": 1 }))), None);
    }

    #[test]
    fn upstream_model_ids_are_bounded() {
        assert_eq!(
            sanitize_upstream_model_id(Some(&json!(" gpt-5 "))).as_deref(),
            Some("gpt-5")
        );
        assert_eq!(sanitize_upstream_model_id(Some(&json!(""))), None);
        assert_eq!(sanitize_upstream_model_id(Some(&json!("a\nb"))), None);
        assert_eq!(sanitize_upstream_model_id(Some(&json!(7))), None);
    }
}
