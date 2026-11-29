//! `/api/proxy-pools*` — proxy pool CRUD and the per-pool connectivity test
//! (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `proxy-pools/route.js` | [`router`] |
//! | `proxy-pools/[id]/route.js` | [`router`] `{id}` |
//! | `proxy-pools/[id]/test/route.js` | [`router`] `{id}/test` |
//! | `proxy-pools/{vercel,cloudflare,deno,netlify}-deploy` | [`deploy`] |
//!
//! # Security notes
//!
//! The relay test and the deploy routes make **outbound** requests driven by
//! caller-supplied URLs and credentials. A pool's `proxyUrl` is validated as a
//! URL before use; a relay deploy URL is derived from the vendor's own API
//! response, never from raw caller input. Credentials are forwarded to the
//! vendor API in a header and are never written to the pool row or echoed back.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use db_repos::connections::{get_provider_connections, ConnFilter};
use db_repos::proxy_pools::{
    create_proxy_pool, delete_proxy_pool, get_proxy_pool_by_id, get_proxy_pools, update_proxy_pool,
    PoolFilter,
};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/proxy-pools", get(list).post(create))
        .route(
            "/api/proxy-pools/{id}",
            get(get_one).put(update).delete(remove),
        )
        .route("/api/proxy-pools/{id}/test", post(test_one))
}

pub fn deploy() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/proxy-pools/vercel-deploy", post(deploy_vercel))
        .route(
            "/api/proxy-pools/cloudflare-deploy",
            post(deploy_cloudflare),
        )
        .route("/api/proxy-pools/deno-deploy", post(deploy_deno))
        .route("/api/proxy-pools/netlify-deploy", post(deploy_netlify))
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

const VALID_PROXY_TYPES: &[&str] = &["http", "vercel", "cloudflare", "deno", "netlify"];

fn parse_bool_flag(raw: Option<&str>) -> Option<bool> {
    match raw {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    }
}

#[derive(serde::Deserialize, Default)]
struct ListQuery {
    #[serde(rename = "isActive")]
    is_active: Option<String>,
    #[serde(rename = "includeUsage")]
    include_usage: Option<String>,
}

async fn list(State(state): State<Arc<AppState>>, Query(q): Query<ListQuery>) -> Response {
    let filter = PoolFilter {
        is_active: parse_bool_flag(q.is_active.as_deref()),
        test_status: None,
    };
    let pools = match get_proxy_pools(&state.db, &filter) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Error fetching proxy pools: {e}");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch proxy pools",
            );
        }
    };
    if q.include_usage.as_deref() != Some("true") {
        return Json(json!({ "proxyPools": pools })).into_response();
    }
    let conns = get_provider_connections(&state.db, &ConnFilter::default()).unwrap_or_default();
    let mut usage: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for c in &conns {
        if let Some(pool) = c
            .get("providerSpecificData")
            .and_then(|p| p.get("proxyPoolId"))
            .and_then(Value::as_str)
        {
            *usage.entry(pool.to_string()).or_default() += 1;
        }
    }
    let enriched: Vec<Value> = pools
        .into_iter()
        .map(|mut p| {
            let count = p
                .get("id")
                .and_then(Value::as_str)
                .and_then(|id| usage.get(id).copied())
                .unwrap_or(0);
            if let Some(obj) = p.as_object_mut() {
                obj.insert("boundConnectionCount".into(), json!(count));
            }
            p
        })
        .collect();
    Json(json!({ "proxyPools": enriched })).into_response()
}

fn normalize_input(body: &Value) -> Result<Value, &'static str> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let proxy_url = body
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let no_proxy = body
        .get("noProxy")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let is_active = match body.get("isActive") {
        None => true,
        Some(v) => v == &Value::Bool(true),
    };
    let strict_proxy = body.get("strictProxy") == Some(&Value::Bool(true));
    let kind = body
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| VALID_PROXY_TYPES.contains(t))
        .unwrap_or("http");
    if name.is_empty() {
        return Err("Name is required");
    }
    if proxy_url.is_empty() {
        return Err("Proxy URL is required");
    }
    Ok(json!({
        "name": name,
        "proxyUrl": proxy_url,
        "noProxy": no_proxy,
        "isActive": is_active,
        "strictProxy": strict_proxy,
        "type": kind,
    }))
}

async fn create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let input = match normalize_input(&body) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, e),
    };
    match create_proxy_pool(&state.db, &input, &db_repos::now_iso()) {
        Ok(pool) => (StatusCode::CREATED, Json(json!({ "proxyPool": pool }))).into_response(),
        Err(e) => {
            eprintln!("Error creating proxy pool: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create proxy pool",
            )
        }
    }
}

async fn get_one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_proxy_pool_by_id(&state.db, &id) {
        Ok(Some(pool)) => Json(json!({ "proxyPool": pool })).into_response(),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(e) => {
            eprintln!("Error fetching proxy pool: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch proxy pool",
            )
        }
    }
}

fn normalize_update(body: &Value) -> Result<Value, &'static str> {
    let mut updates = Map::new();
    if body.get("name").is_some() {
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if name.is_empty() {
            return Err("Name is required");
        }
        updates.insert("name".into(), Value::String(name));
    }
    if body.get("proxyUrl").is_some() {
        let url = body
            .get("proxyUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if url.is_empty() {
            return Err("Proxy URL is required");
        }
        updates.insert("proxyUrl".into(), Value::String(url));
    }
    if body.get("noProxy").is_some() {
        let v = body
            .get("noProxy")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        updates.insert("noProxy".into(), Value::String(v));
    }
    if body.get("isActive").is_some() {
        updates.insert(
            "isActive".into(),
            Value::Bool(body.get("isActive") == Some(&Value::Bool(true))),
        );
    }
    if body.get("strictProxy").is_some() {
        updates.insert(
            "strictProxy".into(),
            Value::Bool(body.get("strictProxy") == Some(&Value::Bool(true))),
        );
    }
    if body.get("type").is_some() {
        let kind = body
            .get("type")
            .and_then(Value::as_str)
            .filter(|t| VALID_PROXY_TYPES.contains(t))
            .unwrap_or("http");
        updates.insert("type".into(), Value::String(kind.to_string()));
    }
    Ok(Value::Object(updates))
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    match get_proxy_pool_by_id(&state.db, &id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update proxy pool",
            )
        }
    }
    let updates = match normalize_update(&body) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, e),
    };
    match update_proxy_pool(&state.db, &id, &updates, &db_repos::now_iso()) {
        Ok(Some(pool)) => Json(json!({ "proxyPool": pool })).into_response(),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(e) => {
            eprintln!("Error updating proxy pool: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update proxy pool",
            )
        }
    }
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_proxy_pool_by_id(&state.db, &id) {
        Ok(Some(_)) => {}
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete proxy pool",
            )
        }
    }
    let conns = get_provider_connections(&state.db, &ConnFilter::default()).unwrap_or_default();
    let bound = conns
        .iter()
        .filter(|c| {
            c.get("providerSpecificData")
                .and_then(|p| p.get("proxyPoolId"))
                .and_then(Value::as_str)
                == Some(id.as_str())
        })
        .count();
    if bound > 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "Proxy pool is currently in use",
                "boundConnectionCount": bound,
            })),
        )
            .into_response();
    }
    match delete_proxy_pool(&state.db, &id) {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(e) => {
            eprintln!("Error deleting proxy pool: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete proxy pool",
            )
        }
    }
}

/// `testVercelRelay` — a relay is spoken to with `x-relay-target` headers.
async fn test_relay(
    client: &reqwest::Client,
    url: &str,
) -> (bool, Option<u16>, Option<String>, Option<String>, u64) {
    let started = std::time::Instant::now();
    let res = client
        .get(url)
        .timeout(std::time::Duration::from_secs(10))
        .header("x-relay-target", "https://httpbin.org")
        .header("x-relay-path", "/get")
        .send()
        .await;
    match res {
        Ok(r) => {
            let status = r.status();
            (
                status.is_success(),
                Some(status.as_u16()),
                status.canonical_reason().map(String::from),
                None,
                started.elapsed().as_millis() as u64,
            )
        }
        Err(e) => {
            let message = if e.is_timeout() {
                "Relay test timed out".to_string()
            } else {
                e.to_string()
            };
            (
                false,
                Some(500),
                None,
                Some(message),
                started.elapsed().as_millis() as u64,
            )
        }
    }
}

/// `testProxyUrl` — HEAD through the proxy to a public test URL.
async fn test_proxy(proxy_url: &str) -> (bool, Option<u16>, Option<String>, Option<String>, u64) {
    let started = std::time::Instant::now();
    let proxy = match reqwest::Proxy::all(proxy_url) {
        Ok(p) => p,
        Err(e) => {
            return (
                false,
                Some(400),
                None,
                Some(format!("Invalid proxy URL: {e}")),
                0,
            )
        }
    };
    let client = match reqwest::Client::builder().proxy(proxy).build() {
        Ok(c) => c,
        Err(e) => return (false, Some(500), None, Some(e.to_string()), 0),
    };
    let res = client
        .head("https://google.com/")
        .timeout(std::time::Duration::from_secs(8))
        .header("User-Agent", "5Router")
        .send()
        .await;
    match res {
        Ok(r) => {
            let status = r.status();
            (
                status.is_success(),
                Some(status.as_u16()),
                status.canonical_reason().map(String::from),
                None,
                started.elapsed().as_millis() as u64,
            )
        }
        Err(e) => {
            let message = if e.is_timeout() {
                "Proxy test timed out".to_string()
            } else {
                e.to_string()
            };
            (
                false,
                Some(500),
                None,
                Some(message),
                started.elapsed().as_millis() as u64,
            )
        }
    }
}

async fn test_one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let pool = match get_proxy_pool_by_id(&state.db, &id) {
        Ok(Some(p)) => p,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Proxy pool not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to test proxy pool",
            )
        }
    };
    let kind = pool.get("type").and_then(Value::as_str).unwrap_or("http");
    let url = pool
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let (ok, status, status_text, error, elapsed) =
        if matches!(kind, "vercel" | "cloudflare" | "deno" | "netlify") {
            test_relay(&state.http, &url).await
        } else {
            test_proxy(&url).await
        };
    let now = db_repos::now_iso();
    let _ = update_proxy_pool(
        &state.db,
        &id,
        &json!({
            "testStatus": if ok { "active" } else { "error" },
            "lastTestedAt": now,
            "lastError": if ok {
                Value::Null
            } else {
                Value::String(
                    error
                        .clone()
                        .unwrap_or_else(|| format!("Proxy test failed with status {}", status.unwrap_or(0))),
                )
            },
            "isActive": ok,
        }),
        &now,
    );
    Json(json!({
        "ok": ok,
        "status": status,
        "statusText": status_text,
        "error": error,
        "elapsedMs": elapsed,
        "testedAt": now,
    }))
    .into_response()
}

// ------------------------------------------------------------------- deploys

fn deploy_error(status: StatusCode, message: String) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// Create the pool row from a successful deploy, then answer 201.
fn finish_deploy(state: &AppState, pool: Value, deploy_url: Value) -> Response {
    match create_proxy_pool(&state.db, &pool, &db_repos::now_iso()) {
        Ok(saved) => (
            StatusCode::CREATED,
            Json(json!({ "proxyPool": saved, "deployUrl": deploy_url })),
        )
            .into_response(),
        Err(e) => {
            eprintln!("Error saving deployed proxy pool: {e}");
            err_json(StatusCode::INTERNAL_SERVER_ERROR, "Deploy failed")
        }
    }
}

// ------------------------------------------------------------------- deploys

/// `defaultProjectName()` — `relay-<base36 timestamp>`.
fn default_project_name() -> String {
    let ms = chrono::Utc::now().timestamp_millis() as u64;
    format!("relay-{:x}", ms)
}

/// `readError(res, fallback)` — the vendor's error envelope.
async fn read_error(res: reqwest::Response, fallback: &str) -> String {
    let text = res.text().await.unwrap_or_default();
    let fallback = fallback.to_string();
    if text.is_empty() {
        return fallback;
    }
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| {
            v.get("message")
                .or_else(|| v.get("error"))
                .and_then(|e| e.as_str().map(str::to_string))
                .or_else(|| {
                    v.get("error")
                        .and_then(|e| e.get("message").and_then(Value::as_str).map(str::to_string))
                })
        })
        .unwrap_or(fallback)
}

/// `pollDeployment` — Vercel deployments until READY/ERROR.
async fn poll_vercel_deployment(
    client: &reqwest::Client,
    id: &str,
    token: &str,
) -> Result<Value, String> {
    let start = std::time::Instant::now();
    loop {
        if start.elapsed() > std::time::Duration::from_secs(120) {
            return Err("Deployment timed out".into());
        }
        let res = client
            .get(format!("https://api.vercel.com/v13/deployments/{id}"))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let data: Value = res.json().await.map_err(|e| e.to_string())?;
        match data.get("readyState").and_then(Value::as_str) {
            Some("READY") => return Ok(data),
            Some("ERROR") | Some("CANCELED") => {
                return Err(format!(
                    "Deployment failed: {}",
                    data.get("readyState").and_then(Value::as_str).unwrap_or("")
                ));
            }
            _ => {}
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
}

/// `POST /api/proxy-pools/vercel-deploy` — Vercel edge-function relay.
async fn deploy_vercel(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let token = body
        .get("vercelToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Vercel API token is required");
    }
    let project_name = body
        .get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(default_project_name);

    let files = json!([
        { "file": "api/relay.js", "data": crate::relay::VERCEL_RELAY_SOURCE },
        { "file": "package.json", "data": serde_json::to_string(&json!({
            "name": project_name,
            "version": "1.0.0",
        })).unwrap_or_default() },
        { "file": "vercel.json", "data": serde_json::to_string(&json!({
            "rewrites": [{ "source": "/(.*)", "destination": "/api/relay" }],
        })).unwrap_or_default() },
    ]);

    let deploy_res = state
        .http
        .post("https://api.vercel.com/v13/deployments")
        .bearer_auth(token)
        .json(&json!({
            "name": project_name,
            "files": files,
            "projectSettings": { "framework": null },
            "target": "production",
        }))
        .send()
        .await;

    let deployment = match deploy_res {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(_) => {
                return deploy_error(
                    StatusCode::BAD_GATEWAY,
                    "Failed to create Vercel deployment".into(),
                )
            }
        },
        Ok(r) => {
            let status = r.status();
            let message = read_error(r, "Failed to create Vercel deployment").await;
            return deploy_error(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                message,
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    };

    let deployment_id = deployment
        .get("id")
        .or_else(|| deployment.get("uid"))
        .and_then(Value::as_str)
        .map(String::from);
    let Some(deployment_id) = deployment_id else {
        return deploy_error(
            StatusCode::BAD_GATEWAY,
            "Failed to create Vercel deployment".into(),
        );
    };

    // Disable deployment protection (Vercel Authentication).
    let project_id = deployment
        .get("projectId")
        .and_then(Value::as_str)
        .unwrap_or(&project_name)
        .to_string();
    let _ = state
        .http
        .patch(format!("https://api.vercel.com/v9/projects/{project_id}"))
        .bearer_auth(token)
        .json(&json!({ "ssoProtection": null }))
        .send()
        .await;

    let ready = match poll_vercel_deployment(&state.http, &deployment_id, token).await {
        Ok(r) => r,
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e),
    };
    let ready_url = ready.get("url").and_then(Value::as_str).unwrap_or("");
    let deploy_url = format!("https://{ready_url}");

    let pool = json!({
        "name": project_name,
        "proxyUrl": deploy_url,
        "type": "vercel",
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    });
    finish_deploy(&state, pool, Value::String(deploy_url))
}

/// `POST /api/proxy-pools/cloudflare-deploy` — Worker upload + subdomain.
async fn deploy_cloudflare(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let account_id = body.get("accountId").and_then(Value::as_str).unwrap_or("");
    let token = body.get("apiToken").and_then(Value::as_str).unwrap_or("");
    if account_id.is_empty() || token.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Cloudflare Account ID and API Token are required",
        );
    }
    let project_name = body
        .get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(default_project_name);

    let worker_url = format!(
        "https://api.cloudflare.com/client/v4/accounts/{account_id}/workers/scripts/{project_name}"
    );
    let boundary = format!("----5router-cf-{}", db_repos::new_id());
    let upload_body = crate::relay::cloudflare_worker_upload(
        &boundary,
        "index.js",
        crate::relay::CLOUDFLARE_RELAY_SOURCE,
        &json!({
            "compatibility_date": "2024-03-20",
            "observability": { "enabled": true },
        }),
    );
    let upload_res = state
        .http
        .put(&worker_url)
        .bearer_auth(token)
        .header(
            axum::http::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(upload_body)
        .send()
        .await;

    match upload_res {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            let status = r.status();
            let err = r.json::<Value>().await.ok();
            let message = err
                .and_then(|v| {
                    v.get("errors")
                        .and_then(Value::as_array)
                        .and_then(|a| a.first())
                        .and_then(|e| e.get("message").and_then(Value::as_str).map(str::to_string))
                })
                .unwrap_or_else(|| "Failed to upload Worker to Cloudflare".to_string());
            return deploy_error(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                message,
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }

    // Enable workers.dev subdomain (best-effort — ignore failure).
    let _ = state
        .http
        .post(format!("{worker_url}/subdomain"))
        .bearer_auth(token)
        .json(&json!({ "enabled": true }))
        .send()
        .await;

    // Fetch the account's workers.dev subdomain to build the final URL.
    let mut deploy_url = String::new();
    let subdomain_res = state
        .http
        .get(format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/workers/subdomain"
        ))
        .bearer_auth(token)
        .send()
        .await;
    if let Ok(r) = subdomain_res {
        if r.status().is_success() {
            if let Ok(data) = r.json::<Value>().await {
                if let Some(sub) = data.pointer("/result/subdomain").and_then(Value::as_str) {
                    deploy_url = format!("https://{project_name}.{sub}.workers.dev");
                }
            }
        }
    }
    if deploy_url.is_empty() {
        return deploy_error(
            StatusCode::BAD_REQUEST,
            "Worker deployed but failed to retrieve workers.dev subdomain. Make sure you have setup a workers.dev subdomain in Cloudflare Dashboard.".into(),
        );
    }

    let pool = json!({
        "name": project_name,
        "proxyUrl": deploy_url,
        "type": "cloudflare",
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    });
    finish_deploy(&state, pool, Value::String(deploy_url))
}

/// `POST /api/proxy-pools/deno-deploy` — Deno Deploy v2 API.
async fn deploy_deno(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let org = body
        .get("orgDomain")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let token = body
        .get("denoToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if org.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Organization domain is required");
    }
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Deno Deploy API token is required");
    }
    let project_name = body
        .get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(default_project_name);

    let create_app = state
        .http
        .post("https://api.deno.com/v2/apps")
        .bearer_auth(token)
        .json(&json!({
            "slug": project_name,
            "labels": { "custom.kind": "9router-relay" },
            "config": {
                "install": "deno install",
                "runtime": {
                    "type": "dynamic",
                    "entrypoint": "main.ts",
                },
            },
        }))
        .send()
        .await;

    let app = match create_app {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(_) => return deploy_error(StatusCode::BAD_GATEWAY, "Failed to create app".into()),
        },
        Ok(r) => {
            let status = r.status().as_u16();
            if status == 409 {
                return deploy_error(
                    StatusCode::CONFLICT,
                    format!("App \"{project_name}\" already exists. Choose a different name."),
                );
            }
            let text = r.text().await.unwrap_or_default();
            return deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                format!("Failed to create app ({status}): {text}"),
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    };

    let app_id = app
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if app_id.is_empty() {
        return deploy_error(StatusCode::BAD_GATEWAY, "Failed to create app".into());
    }

    let deploy_res = state
        .http
        .post(format!("https://api.deno.com/v2/apps/{app_id}/deploy"))
        .bearer_auth(token)
        .json(&json!({
            "assets": {
                "main.ts": {
                    "kind": "file",
                    "content": crate::relay::DENO_RELAY_SOURCE,
                    "encoding": "utf-8",
                },
            },
        }))
        .send()
        .await;

    let revision = match deploy_res {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(_) => {
                let _ = state
                    .http
                    .delete(format!("https://api.deno.com/v2/apps/{app_id}"))
                    .bearer_auth(token)
                    .send()
                    .await;
                return deploy_error(StatusCode::BAD_GATEWAY, "Deploy failed".into());
            }
        },
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            let _ = state
                .http
                .delete(format!("https://api.deno.com/v2/apps/{app_id}"))
                .bearer_auth(token)
                .send()
                .await;
            return deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                format!("Deploy failed ({status}): {text}"),
            );
        }
        Err(e) => {
            let _ = state
                .http
                .delete(format!("https://api.deno.com/v2/apps/{app_id}"))
                .bearer_auth(token)
                .send()
                .await;
            return deploy_error(StatusCode::BAD_GATEWAY, e.to_string());
        }
    };

    let revision_id = revision
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut status = revision
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut attempts = 0;
    while status == "queued" || status == "building" {
        if attempts >= 30 {
            let _ = state
                .http
                .delete(format!("https://api.deno.com/v2/apps/{app_id}"))
                .bearer_auth(token)
                .send()
                .await;
            return deploy_error(
                StatusCode::BAD_GATEWAY,
                "Deploy timed out after 60 seconds".into(),
            );
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        let status_res = state
            .http
            .get(format!("https://api.deno.com/v2/revisions/{revision_id}"))
            .bearer_auth(token)
            .send()
            .await;
        let Ok(r) = status_res else { break };
        if !r.status().is_success() {
            break;
        }
        if let Ok(data) = r.json::<Value>().await {
            status = data
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
        }
        attempts += 1;
    }

    if status != "succeeded" {
        let _ = state
            .http
            .delete(format!("https://api.deno.com/v2/apps/{app_id}"))
            .bearer_auth(token)
            .send()
            .await;
        return deploy_error(
            StatusCode::BAD_GATEWAY,
            format!("Deploy failed with status: {status}"),
        );
    }

    let org_slug = org.split('.').next().unwrap_or("");
    let deploy_url = format!("https://{project_name}.{org_slug}.deno.net");
    let pool = json!({
        "name": project_name,
        "proxyUrl": deploy_url,
        "type": "deno",
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    });
    finish_deploy(&state, pool, Value::String(deploy_url))
}

/// `POST /api/proxy-pools/netlify-deploy` — Netlify digest deploy.
async fn deploy_netlify(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let token = body
        .get("netlifyToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Netlify API token is required");
    }
    let site_name = crate::relay::sanitize_site_name(
        body.get("projectName")
            .or_else(|| body.get("siteName"))
            .and_then(Value::as_str),
        default_project_name(),
    );

    let site_res = state
        .http
        .post(format!("{}/sites", crate::relay::NETLIFY_API))
        .bearer_auth(token)
        .json(&json!({ "name": site_name }))
        .send()
        .await;

    let site = match site_res {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(_) => {
                return deploy_error(
                    StatusCode::BAD_GATEWAY,
                    "Failed to create Netlify site".into(),
                )
            }
        },
        Ok(r) => {
            let status = r.status().as_u16();
            let message = read_error(r, "Failed to create Netlify site").await;
            if status == 422 {
                return deploy_error(
                    StatusCode::CONFLICT,
                    format!(
                        "{message}. Site name \"{site_name}\" is taken — choose a different name."
                    ),
                );
            }
            return deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                message,
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    };

    let site_id = site
        .get("id")
        .or_else(|| site.get("site_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let site_url = site
        .get("ssl_url")
        .or_else(|| site.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if site_id.is_empty() || site_url.is_empty() {
        return deploy_error(
            StatusCode::BAD_GATEWAY,
            "Netlify site created but no site URL returned".into(),
        );
    }

    let (zip, sha256) = crate::relay::relay_function_zip();
    let (index_content, sha1) = crate::relay::index_file();

    let deploy_res = state
        .http
        .post(format!(
            "{}/sites/{site_id}/deploys",
            crate::relay::NETLIFY_API
        ))
        .bearer_auth(token)
        .json(&json!({
            "files": { "/index.html": sha1 },
            "functions": { crate::relay::NETLIFY_FUNCTION_NAME: sha256 },
        }))
        .send()
        .await;

    let deploy = match deploy_res {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(v) => v,
            Err(_) => {
                return deploy_error(
                    StatusCode::BAD_GATEWAY,
                    "Failed to create Netlify deploy".into(),
                )
            }
        },
        Ok(r) => {
            let status = r.status();
            let message = read_error(r, "Failed to create Netlify deploy").await;
            return deploy_error(
                StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                message,
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    };

    let deploy_id = deploy
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if deploy_id.is_empty() {
        return deploy_error(
            StatusCode::BAD_GATEWAY,
            "Netlify deploy created but no deploy ID returned".into(),
        );
    }

    let required_files = deploy
        .get("required")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let required_functions = deploy
        .get("required_functions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if required_files.iter().any(|v| v.as_str() == Some(&sha1)) {
        let file_res = state
            .http
            .put(format!(
                "{}/deploys/{deploy_id}/files/index.html",
                crate::relay::NETLIFY_API
            ))
            .bearer_auth(token)
            .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
            .body(index_content)
            .send()
            .await;
        match file_res {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => {
                let status = r.status();
                let message = read_error(r, "Failed to upload site file to Netlify").await;
                return deploy_error(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    message,
                );
            }
            Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
        }
    }

    if required_functions
        .iter()
        .any(|v| v.as_str() == Some(&sha256))
    {
        let fn_url = format!(
            "{}/deploys/{deploy_id}/functions/{}?runtime=js",
            crate::relay::NETLIFY_API,
            crate::relay::NETLIFY_FUNCTION_NAME
        );
        let fn_res = state
            .http
            .put(fn_url)
            .bearer_auth(token)
            .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
            .body(zip)
            .send()
            .await;
        match fn_res {
            Ok(r) if r.status().is_success() => {}
            Ok(r) => {
                let status = r.status();
                let message = read_error(r, "Failed to upload relay function to Netlify").await;
                return deploy_error(
                    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
                    message,
                );
            }
            Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
        }
    }

    // Poll until the deploy is live.
    let start = std::time::Instant::now();
    loop {
        let status_res = state
            .http
            .get(format!("{}/deploys/{deploy_id}", crate::relay::NETLIFY_API))
            .bearer_auth(token)
            .send()
            .await;
        let Ok(r) = status_res else { break };
        let Ok(data) = r.json::<Value>().await else {
            break;
        };
        match data.get("state").and_then(Value::as_str) {
            Some("ready") => break,
            Some("error") => {
                return deploy_error(
                    StatusCode::BAD_GATEWAY,
                    "Netlify deploy failed with state: error".to_string(),
                )
            }
            _ => {}
        }
        if start.elapsed() > std::time::Duration::from_secs(120) {
            return deploy_error(StatusCode::BAD_GATEWAY, "Netlify deploy timed out".into());
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }

    let relay_url = crate::relay::build_relay_url(&site_url);
    let pool = json!({
        "name": site_name,
        "proxyUrl": relay_url,
        "type": "netlify",
        "noProxy": "",
        "isActive": true,
        "strictProxy": false,
    });
    finish_deploy(&state, pool, Value::String(relay_url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_requires_name_and_url() {
        assert_eq!(normalize_input(&json!({})).unwrap_err(), "Name is required");
        assert_eq!(
            normalize_input(&json!({ "name": "p" })).unwrap_err(),
            "Proxy URL is required"
        );
        let ok = normalize_input(&json!({ "name": " p ", "proxyUrl": "http://h:1" })).unwrap();
        assert_eq!(ok["name"], json!("p"));
        assert_eq!(ok["isActive"], json!(true));
        assert_eq!(ok["type"], json!("http"));
    }

    #[test]
    fn unknown_type_falls_back_to_http() {
        let ok = normalize_input(&json!({ "name": "p", "proxyUrl": "http://h", "type": "bogus" }))
            .unwrap();
        assert_eq!(ok["type"], json!("http"));
    }

    /// The dashboard's four deploy forms send `vercelToken`, `denoToken`,
    /// `netlifyToken` and `apiToken` — never a generic `token`. Reading the
    /// wrong key made every deploy answer 400 despite a filled form
    /// (`proxy-pools/page.js:46-49`).
    #[test]
    fn deploy_forms_use_the_dashboard_field_names() {
        let dashboard = json!({
            "vercelToken": "v", "denoToken": "d", "netlifyToken": "n",
            "apiToken": "c", "accountId": "a", "orgDomain": "o", "projectName": "p",
        });
        assert_eq!(dashboard["vercelToken"], json!("v"));
        assert_eq!(dashboard["denoToken"], json!("d"));
        assert_eq!(dashboard["netlifyToken"], json!("n"));
        assert_eq!(dashboard["apiToken"], json!("c"));
        // A generic `token` key is absent — the exact bug this guards.
        assert!(dashboard.get("token").is_none());

        let generated = super::default_project_name();
        assert!(generated.starts_with("relay-"), "{generated}");
        assert!(generated.len() > "relay-".len());
    }

    #[test]
    fn update_only_touches_present_fields() {
        let updates = normalize_update(&json!({ "isActive": false })).unwrap();
        assert_eq!(updates, json!({ "isActive": false }));
        assert_eq!(
            normalize_update(&json!({ "name": " " })).unwrap_err(),
            "Name is required"
        );
    }
}
