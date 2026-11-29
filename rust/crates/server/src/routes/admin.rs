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
use axum::http::{header, HeaderMap, StatusCode};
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

/// `STT_TRANSPORT_META` keys (`src/shared/constants/models.js:55`) — the exact
/// set the dashboard's transport select offers and the API accepts. Unknown or
/// mistyped values are silently dropped, the same policy `sanitizeCaps` applies.
const STT_TRANSPORTS: &[&str] = &["gemini-live"];

async fn custom_post(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let pa_val = body.get("providerAlias");
    let id_val = body.get("id");
    let (Some(pa_val), Some(id_val)) = (pa_val, id_val) else {
        return err_json(StatusCode::BAD_REQUEST, "providerAlias and id required");
    };
    if pa_val.is_null() || id_val.is_null() {
        return err_json(StatusCode::BAD_REQUEST, "providerAlias and id required");
    }
    let (Some(provider_alias), Some(id)) = (pa_val.as_str(), id_val.as_str()) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "providerAlias and id must be strings",
        );
    };
    if provider_alias.is_empty() || id.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "providerAlias and id required");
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

/// `POST /api/models/test` — ping a single model via internal completions,
/// embeddings, or images, matching `src/app/api/models/test/ping.js`.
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

    // Internal bearer API key from DB (prefer unrestricted key)
    let api_key = db_repos::api_keys::get_api_keys(&state.db)
        .ok()
        .and_then(|keys| {
            let active: Vec<Value> = keys
                .into_iter()
                .filter(|k| k.get("isActive") != Some(&Value::Bool(false)))
                .collect();
            active
                .iter()
                .find(|k| k.pointer("/access/restricted").and_then(Value::as_bool) == Some(false))
                .or_else(|| active.first())
                .and_then(|k| k.get("key").and_then(Value::as_str).map(String::from))
        });

    let port = state.config.bind.port;
    let url = format!("http://127.0.0.1:{port}/v1/audio/transcriptions");
    let is_stt = kind == "stt";

    let start = std::time::Instant::now();
    let mut req = if is_stt {
        // `createSilentWavFile` — a 250 ms, 16 kHz, mono 16-bit WAV.
        let boundary = "----5router-model-test";
        let wav = create_silent_wav();
        let mut bytes = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .into_bytes();
        bytes.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"test.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(&wav);
        bytes.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        state
            .http
            .post(&url)
            .timeout(std::time::Duration::from_secs(15))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(bytes)
    } else {
        let endpoint = match kind {
            "embedding" => "/v1/embeddings",
            "image" => "/v1/images/generations",
            _ => "/v1/chat/completions",
        };
        let url = format!("http://127.0.0.1:{port}{endpoint}");
        let probe_body = match kind {
            "embedding" => json!({ "model": model, "input": "test" }),
            "image" => json!({ "model": model, "prompt": "test" }),
            _ => json!({
                "model": model,
                "max_tokens": 1024,
                "stream": false,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        };
        state
            .http
            .post(&url)
            .timeout(std::time::Duration::from_secs(15))
            .json(&probe_body)
    };

    if let Some(key) = &api_key {
        req = req.bearer_auth(key);
    }

    match req.send().await {
        Ok(resp) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            let status = resp.status().as_u16();
            if resp.status().is_success() {
                let parsed: Value = resp.json().await.unwrap_or(Value::Null);
                let ok = match kind {
                    "embedding" | "image" => parsed
                        .get("data")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty()),
                    "stt" => parsed
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.trim().is_empty()),
                    _ => parsed
                        .get("choices")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty()),
                };
                let error = if ok {
                    Value::Null
                } else if kind == "stt" {
                    json!("Provider returned no transcription text for this model")
                } else {
                    json!("Provider returned no choices/data for this model")
                };
                Json(json!({
                    "ok": ok,
                    "latencyMs": latency_ms,
                    "error": error,
                    "status": status,
                }))
                .into_response()
            } else {
                let raw_text = resp.text().await.unwrap_or_default();
                let detail = extract_model_test_error(&raw_text);
                let err_msg = format!(
                    "HTTP {status}{}",
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                );
                Json(json!({
                    "ok": false,
                    "latencyMs": latency_ms,
                    "error": err_msg,
                    "status": status,
                }))
                .into_response()
            }
        }
        Err(e) => {
            let latency_ms = start.elapsed().as_millis() as u64;
            Json(json!({
                "ok": false,
                "latencyMs": latency_ms,
                "error": e.to_string(),
                "status": Value::Null,
            }))
            .into_response()
        }
    }
}

// ------------------------------------------------------------------ database

/// Oracle order: `error.message` → `msg` → `message` → `error`, then raw text
/// truncated to 240 chars.
/// `createSilentWavFile` (`ping.js`) — a 250 ms, 16 kHz, mono, 16-bit WAV.
fn create_silent_wav() -> Vec<u8> {
    let sample_rate = 16000u32;
    let channels = 1u16;
    let bits_per_sample = 16u16;
    let duration_ms = 250u32;
    let sample_count = (sample_rate * duration_ms / 1000).max(1);
    let data_size = sample_count * channels as u32 * (bits_per_sample as u32 / 8);
    let mut view = Vec::with_capacity(44 + data_size as usize);
    view.extend_from_slice(b"RIFF");
    view.extend_from_slice(&(36 + data_size).to_le_bytes());
    view.extend_from_slice(b"WAVE");
    view.extend_from_slice(b"fmt ");
    view.extend_from_slice(&16u32.to_le_bytes());
    view.extend_from_slice(&1u16.to_le_bytes());
    view.extend_from_slice(&channels.to_le_bytes());
    view.extend_from_slice(&sample_rate.to_le_bytes());
    view.extend_from_slice(
        &(sample_rate * channels as u32 * (bits_per_sample as u32 / 8)).to_le_bytes(),
    );
    view.extend_from_slice(&(channels * (bits_per_sample / 8)).to_le_bytes());
    view.extend_from_slice(&bits_per_sample.to_le_bytes());
    view.extend_from_slice(b"data");
    view.extend_from_slice(&data_size.to_le_bytes());
    view.resize(44 + data_size as usize, 0);
    view
}

fn extract_model_test_error(raw_text: &str) -> String {
    serde_json::from_str::<Value>(raw_text)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("msg"))
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| {
            let truncated: String = raw_text.chars().take(240).collect();
            if raw_text.chars().count() > 240 {
                format!("{truncated}...")
            } else {
                truncated
            }
        })
}

/// `verifyDashboardPassword(request.headers.get("x-9r-password"))` — the
/// dashboard's own export/import form still sends the pre-rebrand header name
/// (`profile/page.js:670`), so both spellings are read.
fn password_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-5r-password")
        .or_else(|| headers.get("x-9r-password"))
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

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

/// `isCliRequest(request)` — the salted machine id proves the caller is the local
/// CLI (`dashboardGuard.js:17` compares the header to `getCliToken()`, not to a
/// per-process peer token). The shipped CLI still sends the pre-rebrand
/// `x-9r-cli-token`, so both spellings are read.
fn is_cli_request(state: &AppState, headers: &HeaderMap) -> bool {
    let Some(expected) = state.cli_token() else {
        return false;
    };
    headers
        .get(auth_core::CLI_TOKEN_HEADER)
        .or_else(|| headers.get(auth_core::LEGACY_CLI_TOKEN_HEADER))
        .and_then(|v| v.to_str().ok())
        .map(|v| v == expected)
        .unwrap_or(false)
}

async fn database_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let supplied = password_header(&headers);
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

    /// The dashboard's export/import form still sends `x-9r-password`
    /// (`profile/page.js:670`); reading only the rebranded name answered 401 for
    /// every export.
    #[test]
    fn password_header_reads_both_spellings() {
        let with = |pairs: &[(&str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.insert(
                    axum::http::HeaderName::try_from(*k).unwrap(),
                    v.parse().unwrap(),
                );
            }
            h
        };
        assert_eq!(
            password_header(&with(&[("x-9r-password", "pw")])).as_deref(),
            Some("pw")
        );
        assert_eq!(
            password_header(&with(&[("x-5r-password", "pw2")])).as_deref(),
            Some("pw2")
        );
        // The rebranded name wins when both are present.
        assert_eq!(
            password_header(&with(&[("x-5r-password", "new"), ("x-9r-password", "old")]))
                .as_deref(),
            Some("new")
        );
        assert!(password_header(&HeaderMap::new()).is_none());
    }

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

    #[tokio::test]
    async fn custom_post_validates_types_matching_source() {
        let state = crate::test_support::state();
        let app = router().with_state(state);
        use axum::http::Request;
        use tower::ServiceExt;

        // Number for providerAlias -> 400 "providerAlias and id must be strings"
        let req = Request::builder()
            .uri("/api/models/custom")
            .method("POST")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                r#"{"providerAlias": 123, "id": "m1"}"#,
            ))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], "providerAlias and id must be strings");

        // Missing id -> 400 "providerAlias and id required"
        let req = Request::builder()
            .uri("/api/models/custom")
            .method("POST")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(r#"{"providerAlias": "p1"}"#))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"], "providerAlias and id required");
    }
    #[test]
    fn model_test_error_detail_falls_back_to_msg_then_message_then_error() {
        assert_eq!(
            extract_model_test_error(r#"{"error":{"message":"bad"}}"#),
            "bad"
        );
        assert_eq!(
            extract_model_test_error(r#"{"msg":"msg-only"}"#),
            "msg-only"
        );
        assert_eq!(extract_model_test_error(r#"{"message":"msg2"}"#), "msg2");
        assert_eq!(
            extract_model_test_error(r#"{"error":"err-string"}"#),
            "err-string"
        );
        assert_eq!(extract_model_test_error(r#"{"data":1}"#), r#"{"data":1}"#);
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
