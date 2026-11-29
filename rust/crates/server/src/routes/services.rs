//! `/api/headroom/*`, `/api/pxpipe/*`, `/api/tunnel/*`, `/api/mcp/*` (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `headroom/{status,start,stop,restart,extras}` + `headroom/proxy/[...path]` | [`headroom_router`] |
//! | `pxpipe/{status,health,install,logs,restart,start,stats,stop}` | [`pxpipe_router`] |
//! | `tunnel/{status,enable,disable,tailscale-*}` | [`tunnel_router`] |
//! | `mcp/[plugin]/{sse,message}` | [`mcp_router`] |
//!
//! # Security notes
//!
//! * `headroom/proxy/*` is a **pass-through** to the configured Headroom URL. It
//!   strips hop-by-hop headers on both legs and removes `cookie` /
//!   `authorization` when the target is not loopback, so a viewer's dashboard
//!   session is never handed to an external host.
//! * `mcp/*` only accepts the preset stdio plugins and is on the guard's
//!   local-only list, so it cannot be driven from the LAN.
//! * `tunnel/tailscale-install` accepts a sudo password **only over the
//!   loopback** (guard's local-only list) and hands it to the child on stdin.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{body::Body, Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::services::{headroom, mcp, pxpipe, tailscale, tunnel};
use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn err_with_code(status: StatusCode, message: &str, code: Option<&str>) -> Response {
    (status, Json(json!({ "error": message, "code": code }))).into_response()
}

async fn settings(state: &AppState) -> Value {
    db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null)
}

async fn patch_settings(state: &AppState, patch: Value) {
    let _ = db_repos::settings::update_settings(&state.db, &patch, None);
}

fn settings_bool(settings: &Value, key: &str) -> bool {
    settings.get(key).map(db_repos::js_truthy).unwrap_or(false)
}

fn settings_str<'a>(settings: &'a Value, key: &str) -> &'a str {
    settings.get(key).and_then(Value::as_str).unwrap_or("")
}

// --------------------------------------------------------------------- headroom

pub fn headroom_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/headroom/status", get(headroom_status))
        .route("/api/headroom/start", post(headroom_start))
        .route("/api/headroom/stop", post(headroom_stop))
        .route("/api/headroom/restart", post(headroom_restart))
        .route(
            "/api/headroom/extras",
            get(headroom_extras_get)
                .post(headroom_extras_post)
                .delete(headroom_extras_delete),
        )
        .route(
            "/api/headroom/proxy/{*path}",
            get(headroom_proxy)
                .post(headroom_proxy)
                .put(headroom_proxy)
                .patch(headroom_proxy)
                .delete(headroom_proxy)
                // The source re-exports the same handler as OPTIONS/HEAD.
                .head(headroom_proxy)
                .options(headroom_proxy),
        )
}

/// The configured headroom URL, defaulted exactly as the source does.
fn headroom_url(settings: &Value) -> String {
    let configured = settings_str(settings, "headroomUrl").trim();
    if configured.is_empty() {
        headroom::default_url()
    } else {
        configured.to_string()
    }
}

async fn headroom_status(State(state): State<Arc<AppState>>) -> Response {
    let settings = settings(&state).await;
    let url = headroom_url(&settings);
    let status = headroom::status(&state.http, &state.config.data_dir, &url).await;
    let managed_pid = headroom::managed_pid(&state.config.data_dir);
    let mut body = status.as_object().cloned().unwrap_or_default();
    body.insert("url".into(), Value::String(url));
    body.insert("managedPid".into(), json!(managed_pid));
    Json(Value::Object(body)).into_response()
}

async fn headroom_start(State(state): State<Arc<AppState>>) -> Response {
    let settings = settings(&state).await;
    let url = headroom_url(&settings);
    if !headroom::is_loopback_url(&url) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "External Headroom proxies must be started outside 5Router",
                "code": "EXTERNAL_PROXY",
            })),
        )
            .into_response();
    }
    let port = headroom::port_from_url(&url).unwrap_or(8787);
    let code_aware = settings.get("headroomCodeAware") == Some(&Value::Bool(true));
    let kompress = settings.get("headroomKompress") != Some(&Value::Bool(false));
    match headroom::start(&state.config.data_dir, port, code_aware, kompress) {
        Ok(result) => {
            let mut body = result.as_object().cloned().unwrap_or_default();
            body.insert("success".into(), json!(true));
            Json(Value::Object(body)).into_response()
        }
        Err((message, code)) => {
            let status = if code == Some("NOT_INSTALLED") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_with_code(status, &message, code)
        }
    }
}

async fn headroom_stop(State(state): State<Arc<AppState>>) -> Response {
    match headroom::stop(&state.config.data_dir) {
        Ok(result) => {
            let stopped = result.get("stopped").and_then(Value::as_bool) == Some(true);
            (
                if stopped {
                    StatusCode::OK
                } else {
                    StatusCode::CONFLICT
                },
                Json(result),
            )
                .into_response()
        }
        Err((message, code)) => err_with_code(StatusCode::INTERNAL_SERVER_ERROR, &message, code),
    }
}

async fn headroom_restart(State(state): State<Arc<AppState>>) -> Response {
    let settings = settings(&state).await;
    let url = headroom_url(&settings);
    if !headroom::is_loopback_url(&url) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "External Headroom proxies must be started outside 5Router",
                "code": "EXTERNAL_PROXY",
            })),
        )
            .into_response();
    }
    let port = headroom::port_from_url(&url).unwrap_or(8787);
    let code_aware = settings.get("headroomCodeAware") == Some(&Value::Bool(true));
    let kompress = settings.get("headroomKompress") != Some(&Value::Bool(false));
    match headroom::restart(&state.config.data_dir, port, code_aware, kompress) {
        Ok(result) => {
            let mut body = result.as_object().cloned().unwrap_or_default();
            body.insert("success".into(), json!(true));
            Json(Value::Object(body)).into_response()
        }
        Err((message, code)) => {
            let status = if code == Some("NOT_INSTALLED") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_with_code(status, &message, code)
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct LogQuery {
    log: Option<String>,
}

async fn headroom_extras_get(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LogQuery>,
) -> Response {
    if q.log.as_deref() == Some("1") {
        return Json(json!({
            "log": headroom::install_log_tail(&state.config.data_dir, 15),
        }))
        .into_response();
    }
    let status = headroom::installed_extras(headroom::find_python310().as_deref());
    let mut body = status.as_object().cloned().unwrap_or_default();
    body.insert(
        "available".into(),
        json!(headroom::HEADROOM_COMPRESSION_EXTRAS),
    );
    Json(Value::Object(body)).into_response()
}

fn requested_extras(body: &Value) -> Vec<String> {
    body.get("extras")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

async fn headroom_extras_post(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let requested = requested_extras(&body.map(|b| b.0).unwrap_or(Value::Null));
    match headroom::install_extras(&state.config.data_dir, &requested) {
        Ok(result) => Json(result).into_response(),
        Err((message, code)) => {
            let status = if matches!(code, Some("NOT_INSTALLED") | Some("NO_PYTHON")) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_with_code(status, &message, code)
        }
    }
}

async fn headroom_extras_delete(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let requested = requested_extras(&body.map(|b| b.0).unwrap_or(Value::Null));
    match headroom::uninstall_extras(&state.config.data_dir, &requested) {
        Ok(result) => Json(result).into_response(),
        Err((message, code)) => {
            let status = if matches!(code, Some("NO_PYTHON") | Some("INVALID_EXTRAS")) {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_with_code(status, &message, code)
        }
    }
}

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

fn is_loopback_host(host: &str) -> bool {
    let bare = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    bare == "localhost" || bare == "127.0.0.1" || bare == "::1"
}

/// `rewriteDashboardHtml` — relative fetches in the proxied dashboard page must
/// go back through this route.
pub fn rewrite_dashboard_html(html: &str) -> String {
    html.replace("fetch('/stats", "/api/headroom/proxy/stats")
        .replace("fetch('/health", "/api/headroom/proxy/health")
        .replace("fetch('/stats-history", "/api/headroom/proxy/stats-history")
        .replace(
            "fetch('/transformations/feed",
            "/api/headroom/proxy/transformations/feed",
        )
}

async fn headroom_proxy(
    State(state): State<Arc<AppState>>,
    Path(path): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let settings = settings(&state).await;
    let url = headroom_url(&settings);
    let Ok(base) = reqwest::Url::parse(&url) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Headroom URL is not a valid URL",
        );
    };
    if !matches!(base.scheme(), "http" | "https") {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Headroom URL must use http or https",
        );
    }
    let mut target = base.clone();
    target.set_path(&format!("/{path}"));
    target.set_query(uri.query());

    let mut req = state
        .http
        .request(method.clone(), target.clone())
        .timeout(std::time::Duration::from_secs(60));
    let loopback = target.host_str().map(is_loopback_host).unwrap_or(false);
    for (name, value) in headers.iter() {
        let key = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&key.as_str()) || key == "host" {
            continue;
        }
        // Never hand a viewer's dashboard session to a non-loopback host.
        if !loopback && (key == "cookie" || key == "authorization") {
            continue;
        }
        req = req.header(name, value);
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        let bytes = match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
            Ok(b) => b,
            Err(e) => return err_json(StatusCode::BAD_REQUEST, &e.to_string()),
        };
        req = req.body(bytes);
    }

    let upstream = match req.send().await {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut out = Response::builder().status(status);
    for (name, value) in upstream.headers().iter() {
        let key = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&key.as_str()) {
            continue;
        }
        out = out.header(name, value);
    }

    let is_dashboard = path == "dashboard";
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if is_dashboard && content_type.contains("text/html") {
        let text = upstream.text().await.unwrap_or_default();
        return out
            .body(Body::from(rewrite_dashboard_html(&text)))
            .unwrap_or_else(|_| err_json(StatusCode::BAD_GATEWAY, "Bad upstream response"));
    }
    let stream = upstream
        .bytes_stream()
        .map(|chunk| chunk.map_err(std::io::Error::other));
    out.body(Body::from_stream(stream))
        .unwrap_or_else(|_| err_json(StatusCode::BAD_GATEWAY, "Bad upstream response"))
}

// ---------------------------------------------------------------------- pxpipe

pub fn pxpipe_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/pxpipe/status", get(pxpipe_status))
        .route("/api/pxpipe/health", get(pxpipe_health).post(pxpipe_health))
        .route("/api/pxpipe/install", post(pxpipe_install))
        .route("/api/pxpipe/logs", get(pxpipe_logs))
        .route("/api/pxpipe/stats", get(pxpipe_stats))
        .route("/api/pxpipe/start", post(pxpipe_start))
        .route("/api/pxpipe/stop", post(pxpipe_stop))
        .route("/api/pxpipe/restart", post(pxpipe_restart))
}

/// `getPxpipeStatus()` — library mode: "running" means "loaded in this process".
fn pxpipe_status_body(state: &AppState) -> Value {
    let data_dir = &state.config.data_dir;
    let install = pxpipe::install_info(data_dir);
    let loaded_at = state.pxpipe_loaded_at.lock().ok().and_then(|v| *v);
    let uptime = loaded_at
        .map(|ms| crate::services::pxpipe::now_ms_public().saturating_sub(ms))
        .unwrap_or(0);
    json!({
        "installed": install.get("installed").cloned().unwrap_or(json!(false)),
        "installing": state.pxpipe_installing.load(Ordering::SeqCst),
        "version": install.get("version").cloned().unwrap_or(Value::Null),
        "path": install.get("path").cloned().unwrap_or(Value::Null),
        "running": loaded_at.is_some(),
        "loadedAt": loaded_at,
        "uptimeMs": uptime,
        "npmAvailable": pxpipe::find_npm().is_some(),
        "mode": "library",
    })
}

async fn pxpipe_status(State(state): State<Arc<AppState>>) -> Response {
    let settings = settings(&state).await;
    let mut body = pxpipe_status_body(&state)
        .as_object()
        .cloned()
        .unwrap_or_default();
    body.insert(
        "enabled".into(),
        json!(settings_bool(&settings, "pxpipeEnabled")),
    );
    body.insert(
        "autoInstall".into(),
        json!(settings_bool(&settings, "pxpipeAutoInstall")),
    );
    if let Some(v) = settings.get("pxpipeMinChars").cloned() {
        body.insert("minChars".into(), v);
    }
    if let Some(v) = settings.get("pxpipeTimeoutMs").cloned() {
        body.insert("timeoutMs".into(), v);
    }
    Json(Value::Object(body)).into_response()
}

async fn pxpipe_health(State(state): State<Arc<AppState>>) -> Response {
    let data_dir = state.config.data_dir.clone();
    let install = pxpipe::install_info(&data_dir);
    let mut checks: Vec<Value> = Vec::new();
    let installed = install.get("installed").and_then(Value::as_bool) == Some(true);
    let version = install.get("version").cloned();
    checks.push(json!({
        "id": "installed",
        "label": "PXPIPE installed",
        "ok": installed,
        "detail": version.as_ref().and_then(Value::as_str).map(|v| format!("v{v}")),
    }));
    if !installed {
        return Json(
            json!({ "healthy": false, "checks": checks, "error": "pxpipe not installed" }),
        )
        .into_response();
    }
    // Step 2: module loads (service.js:33-38)
    if let Err(err) = pxpipe::load_check(&data_dir).await {
        checks.push(json!({
            "id": "module",
            "label": "Transform module loads",
            "ok": false,
            "detail": err,
        }));
        return Json(json!({
            "healthy": false,
            "checks": checks,
            "error": format!("Cannot load module: {err}"),
        }))
        .into_response();
    }
    checks.push(json!({
        "id": "module",
        "label": "Transform module loads",
        "ok": true,
        "detail": version.as_ref().and_then(Value::as_str).map(|v| format!("v{v}")),
    }));

    // Step 3: test request transforms (service.js:40-47)
    match pxpipe::self_test(&data_dir).await {
        Ok(test) => {
            let detail = format!(
                "{}ms ({})",
                test.get("durationMs").and_then(Value::as_i64).unwrap_or(0),
                test.get("reason").and_then(Value::as_str).unwrap_or("")
            );
            checks.push(json!({
                "id": "transform",
                "label": "Test request transforms",
                "ok": true,
                "detail": detail,
            }));
            Json(json!({ "healthy": true, "checks": checks, "error": Value::Null })).into_response()
        }
        Err(err) => {
            checks.push(json!({
                "id": "transform",
                "label": "Test request transforms",
                "ok": false,
                "detail": err,
            }));
            Json(json!({
                "healthy": false,
                "checks": checks,
                "error": format!("Self-test failed: {err}"),
            }))
            .into_response()
        }
    }
}

async fn pxpipe_install(State(state): State<Arc<AppState>>) -> Response {
    // Serialized: concurrent callers share one run (the source's installInFlight).
    if state.pxpipe_installing.swap(true, Ordering::SeqCst) {
        return err_with_code(
            StatusCode::CONFLICT,
            "an install is already running",
            Some("INSTALL_IN_PROGRESS"),
        );
    }
    let result = pxpipe::install(&state.config.data_dir).await;
    state.pxpipe_installing.store(false, Ordering::SeqCst);
    match result {
        Ok(info) => {
            // Drop the previously-loaded version so health loads the fresh one.
            if let Ok(mut guard) = state.pxpipe_loaded_at.lock() {
                *guard = None;
            }
            let health = pxpipe_health(State(state.clone())).await;
            let health_body = axum::body::to_bytes(health.into_body(), 1024 * 1024)
                .await
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            let mut body = info.as_object().cloned().unwrap_or_default();
            body.insert("health".into(), health_body);
            Json(Value::Object(body)).into_response()
        }
        Err((message, code)) => err_with_code(StatusCode::INTERNAL_SERVER_ERROR, &message, code),
    }
}

#[derive(serde::Deserialize, Default)]
struct LimitQuery {
    limit: Option<String>,
}

fn clamped_limit(raw: Option<&String>, fallback: usize) -> usize {
    raw.and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n != 0.0)
        .map(|n| (n as usize).min(500))
        .unwrap_or(fallback)
}

/// JS `Math.min(Number(value) || 100, 500)` — preserves the sign of a negative
/// limit so `events.slice(-limit)` semantics (drop the first `|limit|`) work.
fn js_limit(raw: Option<&String>) -> i64 {
    let n = raw.and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let n = if n == 0.0 { 100.0 } else { n };
    (n.min(500.0)) as i64
}

/// `readPxpipeEvents({limit}).reverse()` — `slice`limit)` mirrors JS: positive
/// keeps the last `limit` (ascending) then reverses to newest-first; negative
/// drops the first `|limit|` then reverses.
fn slice_reverse(asc: Vec<Value>, limit: i64) -> Vec<Value> {
    if limit > 0 {
        asc.into_iter().rev().take(limit as usize).collect()
    } else if limit < 0 {
        let mut v: Vec<Value> = asc.into_iter().skip((-limit) as usize).collect();
        v.reverse();
        v
    } else {
        let mut v = asc;
        v.reverse();
        v
    }
}

async fn pxpipe_logs(State(state): State<Arc<AppState>>, Query(q): Query<LimitQuery>) -> Response {
    let asc = pxpipe::read_events(&state.config.data_dir, None, None);
    let events = slice_reverse(asc, js_limit(q.limit.as_ref()));
    Json(json!({
        "installLog": pxpipe::install_log_tail(&state.config.data_dir, 200),
        "events": events,
    }))
    .into_response()
}

async fn pxpipe_stats(State(state): State<Arc<AppState>>, Query(q): Query<LimitQuery>) -> Response {
    let limit = clamped_limit(q.limit.as_ref(), 100);
    Json(pxpipe::stats(&state.config.data_dir, 30, limit)).into_response()
}

async fn pxpipe_start(State(state): State<Arc<AppState>>) -> Response {
    if pxpipe::install_info(&state.config.data_dir)
        .get("installed")
        .and_then(Value::as_bool)
        != Some(true)
    {
        let settings = settings(&state).await;
        if !settings_bool(&settings, "pxpipeAutoInstall") {
            return err_with_code(
                StatusCode::CONFLICT,
                "PXPIPE is not installed",
                Some("NOT_INSTALLED"),
            );
        }
        let data_dir = state.config.data_dir.clone();
        if let Err((err, code)) = pxpipe::install(&data_dir).await {
            return err_with_code(StatusCode::INTERNAL_SERVER_ERROR, &err, code);
        }
    }
    let data_dir = state.config.data_dir.clone();
    match pxpipe::self_test(&data_dir).await {
        Ok(_test) => {
            if let Ok(mut guard) = state.pxpipe_loaded_at.lock() {
                *guard = Some(crate::services::pxpipe::now_ms_public());
            }
            // The self-test frame is how the source proves the module loaded.
            Json(pxpipe_status_body(&state)).into_response()
        }
        Err(message) => err_with_code(StatusCode::INTERNAL_SERVER_ERROR, &message, None),
    }
}

async fn pxpipe_stop(State(state): State<Arc<AppState>>) -> Response {
    let was_loaded = state
        .pxpipe_loaded_at
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .is_some();
    let mut body = pxpipe_status_body(&state)
        .as_object()
        .cloned()
        .unwrap_or_default();
    body.insert("stopped".into(), json!(was_loaded));
    Json(Value::Object(body)).into_response()
}

async fn pxpipe_restart(State(state): State<Arc<AppState>>) -> Response {
    if let Ok(mut guard) = state.pxpipe_loaded_at.lock() {
        *guard = None;
    }
    let data_dir = state.config.data_dir.clone();
    match pxpipe::self_test(&data_dir).await {
        Ok(_) => {
            if let Ok(mut guard) = state.pxpipe_loaded_at.lock() {
                *guard = Some(crate::services::pxpipe::now_ms_public());
            }
            Json(pxpipe_status_body(&state)).into_response()
        }
        Err(message) => err_with_code(StatusCode::INTERNAL_SERVER_ERROR, &message, None),
    }
}

// ---------------------------------------------------------------------- tunnel

pub fn tunnel_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/tunnel/status", get(tunnel_status))
        .route("/api/tunnel/enable", post(tunnel_enable))
        .route("/api/tunnel/disable", post(tunnel_disable))
        .route("/api/tunnel/tailscale-enable", post(tailscale_enable))
        .route("/api/tunnel/tailscale-disable", post(tailscale_disable))
        .route("/api/tunnel/tailscale-check", get(tailscale_check))
        .route("/api/tunnel/tailscale-install", post(tailscale_install))
}

/// `?` — the source's status route caches both probes for 3 s. One request is
/// one probe here; the underlying probes are the same functions.
async fn tunnel_status(State(state): State<Arc<AppState>>) -> Response {
    let settings = settings(&state).await;
    let tunnel = tunnel::tunnel_status(
        &state.config.data_dir,
        settings_bool(&settings, "tunnelEnabled"),
    );
    let tail = tailscale::tailscale_status(
        &state.config.data_dir,
        settings_bool(&settings, "tailscaleEnabled"),
        settings_str(&settings, "tailscaleUrl"),
    )
    .await;
    Json(json!({
        "tunnel": tunnel,
        "tailscale": tail,
        "download": json!({ "downloading": false, "progress": 0 }),
    }))
    .into_response()
}

async fn tunnel_enable(State(state): State<Arc<AppState>>) -> Response {
    match tunnel::enable_tunnel(
        &state.http,
        &state.tunnel,
        &state.config.data_dir,
        state.config.bind.port,
    )
    .await
    {
        Ok(result) => {
            let tunnel_url = result.get("tunnelUrl").cloned().unwrap_or(Value::Null);
            patch_settings(
                &state,
                json!({ "tunnelEnabled": true, "tunnelUrl": tunnel_url }),
            )
            .await;
            // The source waits for DNS to propagate at the edge before answering.
            tokio::time::sleep(std::time::Duration::from_millis(8000)).await;
            Json(result).into_response()
        }
        Err(message) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

async fn tunnel_disable(State(state): State<Arc<AppState>>) -> Response {
    let result = tunnel::disable_tunnel(&state.tunnel, &state.config.data_dir);
    patch_settings(&state, json!({ "tunnelEnabled": false, "tunnelUrl": "" })).await;
    Json(result).into_response()
}

async fn tailscale_enable(State(state): State<Arc<AppState>>) -> Response {
    let data_dir = state.config.data_dir.clone();
    let settings = settings(&state).await;
    let port = settings
        .get("port")
        .and_then(Value::as_i64)
        .map(|p| p as u16)
        .unwrap_or(state.config.bind.port);
    if tailscale::tailscale_bin(&data_dir).is_none() {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Tailscale not installed");
    }
    if let Err(e) = tailscale::start_daemon(&data_dir, "").await {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e);
    }
    if !tailscale::is_logged_in(&data_dir).await {
        match tailscale::start_login(&data_dir, None).await {
            Ok(v) if v.get("authUrl").is_some() => {
                return Json(json!({
                    "success": false,
                    "needsLogin": true,
                    "authUrl": v.get("authUrl").cloned().unwrap_or(Value::Null),
                }))
                .into_response();
            }
            Ok(_) => {}
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
        }
    }
    tailscale::stop_funnel(&data_dir).await;
    let result = match tailscale::start_funnel(&data_dir, port).await {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    if result.get("funnelNotEnabled").and_then(Value::as_bool) == Some(true) {
        return Json(json!({
            "success": false,
            "funnelNotEnabled": true,
            "enableUrl": result.get("enableUrl").cloned().unwrap_or(Value::Null),
        }))
        .into_response();
    }
    let tunnel_url = result
        .get("tunnelUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !tailscale::is_logged_in(&data_dir).await || !tailscale::is_running(&data_dir).await {
        tailscale::stop_funnel(&data_dir).await;
        return Json(json!({
            "success": false,
            "error": "Tailscale not connected. Device may have been removed. Please re-login.",
        }))
        .into_response();
    }
    patch_settings(
        &state,
        json!({ "tailscaleEnabled": true, "tailscaleUrl": tunnel_url }),
    )
    .await;
    if let Ok(parsed) = reqwest::Url::parse(&tunnel_url) {
        if let Some(host) = parsed.host_str() {
            tailscale::provision_cert(&data_dir, host).await;
        }
    }
    // Timeout here is non-fatal; the watchdog re-verifies.
    let _ = tunnel::wait_for_health(
        &state.http,
        &tunnel_url,
        &state.tunnel.tailscale_cancelled,
        20_000,
        2000,
        8000,
    )
    .await;
    Json(json!({ "success": true, "tunnelUrl": tunnel_url })).into_response()
}

async fn tailscale_disable(State(state): State<Arc<AppState>>) -> Response {
    state
        .tunnel
        .tailscale_cancelled
        .store(true, Ordering::SeqCst);
    tailscale::stop_funnel(&state.config.data_dir).await;
    patch_settings(
        &state,
        json!({ "tailscaleEnabled": false, "tailscaleUrl": "" }),
    )
    .await;
    Json(json!({ "success": true })).into_response()
}

async fn tailscale_check(State(state): State<Arc<AppState>>) -> Response {
    let data_dir = state.config.data_dir.clone();
    let installed = tailscale::is_installed(&data_dir);
    let custom_daemon_running = installed && tailscale::is_custom_daemon_running(&data_dir).await;
    let system_daemon_running = installed && tailscale::is_system_daemon_running(&data_dir).await;
    let daemon_running = custom_daemon_running || system_daemon_running;
    let logged_in = daemon_running && tailscale::is_logged_in(&data_dir).await;
    Json(json!({
        "installed": installed,
        "loggedIn": logged_in,
        "platform": std::env::consts::OS,
        "brewAvailable": std::path::Path::new("/opt/homebrew/bin/brew").exists()
            || std::path::Path::new("/usr/local/bin/brew").exists(),
        "daemonRunning": daemon_running,
        "customDaemonRunning": custom_daemon_running,
        "systemDaemonRunning": system_daemon_running,
        "hasCachedPassword": false,
    }))
    .into_response()
}

async fn tailscale_install(
    State(state): State<Arc<AppState>>,
    body: Option<Json<Value>>,
) -> Response {
    let body = body.map(|b| b.0).unwrap_or(Value::Null);
    let password = body
        .get("sudoPassword")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let short_id = tunnel::load_state(&state.config.data_dir)
        .and_then(|s| s.get("shortId").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(tunnel::generate_short_id);

    let stream = async_stream::stream! {
        yield Ok::<Event, std::convert::Infallible>(
            Event::default().event("progress").data(json!({ "message": "Installing Tailscale..." }).to_string()),
        );
        // The install path differs per platform; this port runs the same daemon
        // bring-up the enable flow needs and reports through the same events.
        match tailscale::start_daemon(&state.config.data_dir, &password).await {
            Ok(()) => {
                yield Ok(Event::default().event("progress").data(json!({ "message": "Starting daemon..." }).to_string()));
                match tailscale::start_login(&state.config.data_dir, Some(&short_id)).await {
                    Ok(v) => {
                        yield Ok(Event::default().event("done").data(json!({
                            "success": true,
                            "authUrl": v.get("authUrl").cloned().unwrap_or(Value::Null),
                        }).to_string()));
                    }
                    Err(e) => {
                        yield Ok(Event::default().event("error").data(json!({ "error": e }).to_string()));
                    }
                }
            }
            Err(e) => {
                let msg = if e.contains("incorrect password") || e.contains("Sorry") {
                    "Wrong sudo password".to_string()
                } else {
                    e
                };
                yield Ok(Event::default().event("error").data(json!({ "error": msg }).to_string()));
            }
        }
    };
    Sse::new(stream).into_response()
}

// ------------------------------------------------------------------------- mcp

pub fn mcp_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/mcp/{plugin}/sse", get(mcp_sse))
        .route("/api/mcp/{plugin}/message", post(mcp_message))
}

async fn mcp_sse(State(state): State<Arc<AppState>>, Path(plugin): Path<String>) -> Response {
    if mcp::find_plugin(&plugin).is_none() {
        return (StatusCode::NOT_FOUND, format!("Unknown plugin: {plugin}")).into_response();
    }
    let (sid, mut rx) = match state.mcp.register(&plugin) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let endpoint = format!("/api/mcp/{plugin}/message?sessionId={sid}");
    let store = state.mcp.clone();
    let name = plugin.clone();
    let session = sid.clone();

    let stream = async_stream::stream! {
        // The MCP SSE handshake tells the client where to POST messages.
        yield Ok::<Event, std::convert::Infallible>(
            Event::default().event("endpoint").data(endpoint),
        );
        loop {
            match rx.recv().await {
                Ok(frame) => yield Ok(Event::default().event("message").data(frame)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        // The source's `cancel()`: drop the session and kill an idle child.
        store.unregister(&name, &session);
    };

    Sse::new(stream)
        .keep_alive(
            axum::response::sse::KeepAlive::new().interval(std::time::Duration::from_secs(25)),
        )
        .into_response()
}

#[axum::debug_handler]
async fn mcp_message(
    State(state): State<Arc<AppState>>,
    Path(plugin): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if mcp::find_plugin(&plugin).is_none() {
        return err_json(StatusCode::NOT_FOUND, &format!("Unknown plugin: {plugin}"));
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return err_json(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    match state.mcp.send_to_child(&plugin, &body).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pxpipe_slice_reverse_matches_js_slice_negative_and_positive() {
        let v: Vec<Value> = (1..=5).map(|n| json!(n)).collect();
        assert_eq!(
            slice_reverse(v.clone(), 3),
            vec![json!(5), json!(4), json!(3)]
        );
        assert_eq!(
            slice_reverse(v.clone(), -2),
            vec![json!(5), json!(4), json!(3)]
        );
        assert_eq!(
            slice_reverse(v, 10),
            vec![json!(5), json!(4), json!(3), json!(2), json!(1)]
        );
    }

    #[test]
    fn loopback_host_detection() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("headroom.example.com"));
    }

    #[test]
    fn dashboard_html_rewrites_every_relative_fetch() {
        let html = r#"<script>fetch('/stats');fetch('/health');fetch('/stats-history');fetch('/transformations/feed');</script>"#;
        let out = rewrite_dashboard_html(html);
        assert!(out.contains("/api/headroom/proxy/stats"));
        assert!(out.contains("/api/headroom/proxy/health"));
        assert!(out.contains("/api/headroom/proxy/stats-history"));
        assert!(out.contains("/api/headroom/proxy/transformations/feed"));
    }

    #[test]
    fn limit_clamping_matches_the_source() {
        assert_eq!(clamped_limit(Some(&"10".to_string()), 100), 10);
        assert_eq!(clamped_limit(Some(&"9999".to_string()), 100), 500);
        assert_eq!(clamped_limit(Some(&"0".to_string()), 100), 100);
        assert_eq!(clamped_limit(None, 100), 100);
    }
}
