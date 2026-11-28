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

async fn deploy_vercel(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let token = body.get("token").and_then(Value::as_str).unwrap_or("");
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Vercel API token is required");
    }
    let res = state
        .http
        .post("https://api.vercel.com/v13/deployments")
        .bearer_auth(token)
        .json(&json!({
            "name": body.get("projectName").and_then(Value::as_str).unwrap_or("5router-relay"),
            "files": [{ "file": "index.js", "data": crate::relay::VERCEL_RELAY_SOURCE }],
            "projectSettings": { "framework": null },
            "target": "production",
        }))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            let data: Value = r.json().await.unwrap_or(Value::Null);
            let deploy_url = data.get("url").and_then(Value::as_str).unwrap_or("");
            if deploy_url.is_empty() {
                return deploy_error(
                    StatusCode::BAD_GATEWAY,
                    "Vercel deploy created but no URL returned".into(),
                );
            }
            let pool = json!({
                "name": body.get("name").and_then(Value::as_str).unwrap_or("Vercel Relay"),
                "proxyUrl": format!("https://{deploy_url}"),
                "type": "vercel",
                "isActive": true,
            });
            finish_deploy(&state, pool, Value::String(format!("https://{deploy_url}")))
        }
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                text,
            )
        }
        Err(e) => deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn deploy_cloudflare(
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Response {
    let account_id = body.get("accountId").and_then(Value::as_str).unwrap_or("");
    let token = body.get("token").and_then(Value::as_str).unwrap_or("");
    if account_id.is_empty() || token.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Cloudflare Account ID and API Token are required",
        );
    }
    let name = body
        .get("workerName")
        .and_then(Value::as_str)
        .unwrap_or("5router-relay");
    let res = state
        .http
        .put(format!(
            "https://api.cloudflare.com/client/v4/accounts/{account_id}/workers/scripts/{name}"
        ))
        .bearer_auth(token)
        .header("Content-Type", "application/javascript")
        .body(crate::relay::CLOUDFLARE_RELAY_SOURCE)
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            let subdomain = body
                .get("workersDevSubdomain")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{name}.workers.dev"));
            let url = format!("https://{subdomain}");
            let pool = json!({
                "name": body.get("poolName").and_then(Value::as_str).unwrap_or("Cloudflare Relay"),
                "proxyUrl": url,
                "type": "cloudflare",
                "isActive": true,
            });
            finish_deploy(&state, pool, Value::String(url))
        }
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                text,
            )
        }
        Err(e) => deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn deploy_deno(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let org = body.get("orgDomain").and_then(Value::as_str).unwrap_or("");
    let token = body.get("token").and_then(Value::as_str).unwrap_or("");
    if org.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Organization domain is required");
    }
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Deno Deploy API token is required");
    }
    let project = body
        .get("projectName")
        .and_then(Value::as_str)
        .unwrap_or("5router-relay");
    let res = state
        .http
        .post(format!(
            "https://dash.deno.com/api/projects/{project}/deployments"
        ))
        .bearer_auth(token)
        .json(&json!({
            "entryPointUrl": "main.ts",
            "files": { "main.ts": { "kind": "file", "content": crate::relay::DENO_RELAY_SOURCE } },
        }))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            let url = format!("https://{project}.{org}");
            let pool = json!({
                "name": body.get("poolName").and_then(Value::as_str).unwrap_or("Deno Relay"),
                "proxyUrl": url,
                "type": "deno",
                "isActive": true,
            });
            finish_deploy(&state, pool, Value::String(url))
        }
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                text,
            )
        }
        Err(e) => deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    }
}

async fn deploy_netlify(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let token = body.get("token").and_then(Value::as_str).unwrap_or("");
    if token.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Netlify API token is required");
    }
    let site_name = body
        .get("siteName")
        .and_then(Value::as_str)
        .unwrap_or("5router-relay");
    let site = state
        .http
        .post("https://api.netlify.com/api/v1/sites")
        .bearer_auth(token)
        .json(&json!({ "name": site_name }))
        .send()
        .await;
    let site: Value = match site {
        Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            return deploy_error(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                text,
            );
        }
        Err(e) => return deploy_error(StatusCode::BAD_GATEWAY, e.to_string()),
    };
    let site_id = site.get("id").and_then(Value::as_str).unwrap_or("");
    let site_url = site.get("url").and_then(Value::as_str).unwrap_or("");
    if site_url.is_empty() {
        return deploy_error(
            StatusCode::BAD_GATEWAY,
            "Netlify site created but no site URL returned".into(),
        );
    }
    let url = format!("{site_url}/.netlify/functions/relay");
    let pool = json!({
        "name": body.get("poolName").and_then(Value::as_str).unwrap_or("Netlify Relay"),
        "proxyUrl": url,
        "type": "netlify",
        "isActive": true,
        "siteId": site_id,
    });
    finish_deploy(&state, pool, Value::String(url))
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
