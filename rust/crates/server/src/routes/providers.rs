//! `/api/providers*` — connection CRUD, the paged client view, and the two
//! validation endpoints (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `providers/route.js` | [`router`] `GET`/`POST` |
//! | `providers/[id]/route.js` | [`router`] `{id}` |
//! | `providers/client/route.js` | [`client_router`] |
//! | `providers/validate/route.js` | [`validate_router`] |
//! | `providers/test-batch/route.js` | [`test_batch_router`] |
//! | `providers/web-login/route.js` | [`web_login_router`] |
//! | `providers/kilo/free-models/route.js` | [`kilo_router`] |
//! | `providers/suggested-models/route.js` | [`suggested_router`] |
//! | `providers/[id]/models`, `overrides`, `test`, `test-models` | [`detail_router`] |
//!
//! # Security notes
//!
//! * Every response goes through [`to_response`] / [`sanitize`]: `apiKey`,
//!   `accessToken`, `refreshToken`, `idToken` and the `sessionToken` /
//!   `opendesignControlKey` fields inside `providerSpecificData` never leave the
//!   process. The one exception is the AWS credential form, whose session token
//!   the dashboard needs to show that a credential is set — matching
//!   `toProviderConnectionResponse`.
//! * The validate endpoints make an **outbound** request with a caller-supplied
//!   URL and key. Remote callers are SSRF-filtered with `ssrf-guard-core`
//!   (`assertPublicUrl`); a loopback caller is allowed to reach a self-hosted
//!   node, exactly as `isLocalRequest(request)` does in the source.
//! * Test/validate endpoints never echo the caller's API key back.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use db_repos::connections::{
    create_provider_connection, delete_provider_connection, get_provider_connection_by_id,
    get_provider_connections, update_provider_connection, ConnFilter,
};
use db_repos::nodes::{get_provider_node_by_id, get_provider_nodes};
use db_repos::proxy_pools::get_proxy_pool_by_id;
use provider_registry::ui;

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/providers", get(list).post(create))
        .route(
            "/api/providers/{id}",
            get(get_one).put(update).delete(remove),
        )
}

pub fn client_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/providers/client", get(client))
}

pub fn validate_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/providers/validate", post(validate))
}

pub fn test_batch_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/providers/test-batch", post(test_batch))
}

pub fn web_login_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/providers/web-login",
        get(web_login_status)
            .post(web_login)
            .delete(web_login_cancel),
    )
}

pub fn kilo_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/providers/kilo/free-models", get(kilo_free_models))
}

pub fn suggested_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/providers/suggested-models", get(suggested_models))
}

pub fn detail_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/providers/{id}/models", get(detail_models))
        .route(
            "/api/providers/{id}/overrides",
            get(get_overrides).put(put_overrides),
        )
        .route("/api/providers/{id}/test", post(test_one))
        .route("/api/providers/{id}/test-models", post(test_models))
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// `toProviderConnectionResponse` — strips credentials, then re-attaches
/// `providerSpecificData` only when the caller may see it.
///
/// **Deliberate divergence (security).** `providerConnectionResponse.js` returns
/// the destructured PSD on the non-AWS branch when the connection merely *has* a
/// PSD and no `opendesignControlKey` — its `sessionToken` then reaches the
/// browser. `accessToken`/`refreshToken`/`apiKey` are stripped on every other
/// path, so that branch is an oversight rather than the intended contract: this
/// port drops the PSD entirely on that branch. A credential is never weakened to
/// match a source bug; the removed oracle crosscheck records the
/// one field that differs and why.
pub fn to_response(connection: &Value) -> Value {
    let mut safe = connection.as_object().cloned().unwrap_or_default();
    safe.shift_remove("apiKey");
    safe.shift_remove("accessToken");
    safe.shift_remove("refreshToken");
    safe.shift_remove("idToken");
    // The source destructures PSD out of `safe` before deciding whether to
    // return it, so the early return carries no PSD at all.
    safe.shift_remove("providerSpecificData");

    let Some(psd) = connection
        .get("providerSpecificData")
        .and_then(Value::as_object)
    else {
        return Value::Object(safe);
    };
    // `const { sessionToken, opendesignControlKey, ...providerSpecificData }`
    // then `if (!usesAwsCredentialForm(provider) && opendesignControlKey ===
    // undefined) return safe;` — so a non-AWS connection keeps no PSD at all, and
    // the AWS branch returns the PSD *without* those two credential fields.
    let provider = connection
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    let has_control_key = psd.contains_key("opendesignControlKey");
    if !ui::uses_aws_credential_form(provider) && !has_control_key {
        return Value::Object(safe);
    }
    let mut kept = psd.clone();
    kept.shift_remove("sessionToken");
    kept.shift_remove("opendesignControlKey");
    safe.insert("providerSpecificData".into(), Value::Object(kept));
    Value::Object(safe)
}

/// `normalizeProviderSpecificData(provider, body, psd)`.
fn normalize_psd(provider: &str, body: &Value, psd: Option<&Value>) -> Option<Value> {
    let mut next = psd.and_then(Value::as_object).cloned().unwrap_or_default();
    if provider == "ollama-local" {
        let base = next
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| {
                body.get("baseUrl")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .or_else(|| {
                body.get("baseURL")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .or_else(|| {
                body.get("ollamaHostUrl")
                    .and_then(Value::as_str)
                    .map(String::from)
            })
            .unwrap_or_default();
        let base = base.trim();
        if !base.is_empty() {
            next.insert("baseUrl".into(), Value::String(base.to_string()));
        }
    }
    if next.is_empty() {
        None
    } else {
        Some(Value::Object(next))
    }
}

struct ProxyConfig {
    has_any_proxy_field: bool,
    enabled: bool,
    url: String,
    no_proxy: String,
    error: Option<&'static str>,
}

fn normalize_proxy_config(body: &Value, require_any_field: bool) -> ProxyConfig {
    let has_any = [
        "connectionProxyEnabled",
        "connectionProxyUrl",
        "connectionNoProxy",
    ]
    .iter()
    .any(|k| body.get(*k).is_some());
    if require_any_field && !has_any {
        return ProxyConfig {
            has_any_proxy_field: false,
            enabled: false,
            url: String::new(),
            no_proxy: String::new(),
            error: None,
        };
    }
    let enabled = body.get("connectionProxyEnabled") == Some(&Value::Bool(true));
    let url = body
        .get("connectionProxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let no_proxy = body
        .get("connectionNoProxy")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if enabled && url.is_empty() {
        return ProxyConfig {
            has_any_proxy_field: true,
            enabled,
            url,
            no_proxy,
            error: Some("Connection proxy URL is required when connection proxy is enabled"),
        };
    }
    ProxyConfig {
        has_any_proxy_field: has_any,
        enabled,
        url,
        no_proxy,
        error: None,
    }
}

fn valid_provider(provider: &str) -> bool {
    ui::is_apikey_provider(provider)
        || ui::is_free_tier(provider)
        || ui::supports_apikey_mode(provider)
        || ui::is_web_cookie_provider(provider)
        || ui::is_openai_compatible(provider)
        || ui::is_anthropic_compatible(provider)
        || ui::is_custom_embedding(provider)
}

async fn list(State(state): State<Arc<AppState>>) -> Response {
    let conns = match get_provider_connections(&state.db, &ConnFilter::default()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error fetching providers: {e}");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch providers",
            );
        }
    };
    let nodes = get_provider_nodes(&state.db, None).unwrap_or_default();
    let mut node_names = Map::new();
    for node in &nodes {
        if let (Some(id), Some(name)) = (
            node.get("id").and_then(Value::as_str),
            node.get("name").and_then(Value::as_str),
        ) {
            node_names.insert(id.to_string(), Value::String(name.to_string()));
        }
    }

    let safe: Vec<Value> = conns
        .iter()
        .map(|c| {
            let provider = c.get("provider").and_then(Value::as_str).unwrap_or("");
            let mut out = to_response(c);
            let compatible =
                ui::is_openai_compatible(provider) || ui::is_anthropic_compatible(provider);
            if compatible {
                let name = c
                    .get("name")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or_else(|| {
                        node_names
                            .get(provider)
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                    .or_else(|| {
                        c.get("providerSpecificData")
                            .and_then(|p| p.get("nodeName"))
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                    .unwrap_or_else(|| provider.to_string());
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("name".into(), Value::String(name));
                }
            }
            out
        })
        .collect();

    Json(json!({ "connections": safe })).into_response()
}

async fn create(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    if !body.is_object() {
        return err_json(StatusCode::BAD_REQUEST, "Invalid request body");
    }
    let provider =
        ui::normalize_provider_id(body.get("provider").and_then(Value::as_str).unwrap_or(""));
    let api_key = body.get("apiKey").and_then(Value::as_str).unwrap_or("");
    let proxy = normalize_proxy_config(&body, false);
    if let Some(e) = proxy.error {
        return err_json(StatusCode::BAD_REQUEST, e);
    }

    let proxy_pool_id = match normalize_proxy_pool_id(&state, body.get("proxyPoolId")) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, e),
    };

    let is_web_cookie = ui::is_web_cookie_provider(&provider);
    if provider.is_empty() || !valid_provider(&provider) {
        return err_json(StatusCode::BAD_REQUEST, "Invalid provider");
    }
    let substitute = ui::api_key_optional_with(&provider);
    // `!!body.providerSpecificData?.[apiKeySubstitute]` — JS truthiness, so a
    // falsy value (`0`, `false`, `""`, null) does not count as a substitute.
    let has_substitute = substitute
        .as_deref()
        .map(|f| {
            body.get("providerSpecificData")
                .and_then(|p| p.get(f))
                .map(db_repos::js_truthy)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    if api_key.is_empty() && provider != "ollama-local" && !has_substitute {
        let label = if is_web_cookie {
            "Cookie value"
        } else {
            "API Key"
        };
        return err_json(StatusCode::BAD_REQUEST, &format!("{label} is required"));
    }

    let name = body
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| body.get("displayName").and_then(Value::as_str))
        .map(String::from)
        .or_else(|| ui::provider_name(&provider));
    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return err_json(StatusCode::BAD_REQUEST, "Name is required");
    };

    let mut psd = normalize_psd(
        &provider,
        &body,
        body.get("providerSpecificData").filter(|v| !v.is_null()),
    );

    // Compatible nodes are the source of truth for their own prefix/baseUrl.
    if ui::is_openai_compatible(&provider)
        || ui::is_anthropic_compatible(&provider)
        || ui::is_custom_embedding(&provider)
    {
        let node = match get_provider_node_by_id(&state.db, &provider) {
            Ok(Some(n)) => n,
            Ok(None) => {
                let what = if ui::is_openai_compatible(&provider) {
                    "OpenAI Compatible"
                } else if ui::is_anthropic_compatible(&provider) {
                    "Anthropic Compatible"
                } else {
                    "Custom Embedding"
                };
                return err_json(StatusCode::NOT_FOUND, &format!("{what} node not found"));
            }
            Err(_) => {
                return err_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to create provider",
                )
            }
        };
        let mut m = Map::new();
        m.insert(
            "prefix".into(),
            node.get("prefix").cloned().unwrap_or(Value::Null),
        );
        if ui::is_openai_compatible(&provider) {
            m.insert(
                "apiType".into(),
                node.get("apiType").cloned().unwrap_or(Value::Null),
            );
        }
        m.insert(
            "baseUrl".into(),
            node.get("baseUrl").cloned().unwrap_or(Value::Null),
        );
        m.insert(
            "nodeName".into(),
            node.get("name").cloned().unwrap_or(Value::Null),
        );
        psd = Some(Value::Object(m));
    }

    let mut merged = psd.and_then(|v| v.as_object().cloned()).unwrap_or_default();
    merged.insert("connectionProxyEnabled".into(), Value::Bool(proxy.enabled));
    merged.insert("connectionProxyUrl".into(), Value::String(proxy.url));
    merged.insert("connectionNoProxy".into(), Value::String(proxy.no_proxy));
    if let Some(pool) = &proxy_pool_id {
        merged.insert("proxyPoolId".into(), Value::String(pool.clone()));
    }

    let allow_overwrite = body.get("id").is_some()
        || body.get("allowOverwrite") == Some(&Value::Bool(true))
        || body.get("overwrite") == Some(&Value::Bool(true));

    let created = create_provider_connection(
        &state.db,
        &json!({
            "provider": provider,
            "authType": if is_web_cookie { "cookie" } else { "apikey" },
            "name": name,
            "apiKey": api_key,
            "priority": body.get("priority").and_then(Value::as_i64).filter(|p| *p != 0).unwrap_or(1),
            "globalPriority": body.get("globalPriority").cloned().unwrap_or(Value::Null),
            "defaultModel": body.get("defaultModel").cloned().unwrap_or(Value::Null),
            "providerSpecificData": Value::Object(merged),
            "isActive": true,
            "testStatus": body.get("testStatus").and_then(Value::as_str).unwrap_or("unknown"),
            "allowOverwrite": allow_overwrite,
        }),
        &db_repos::now_iso(),
    );

    match created {
        Ok(conn) => (
            StatusCode::CREATED,
            Json(json!({ "connection": to_response(&conn) })),
        )
            .into_response(),
        Err(db_repos::connections::ConnectionError::NameConflict(conflict)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": conflict.message,
                "code": "PROVIDER_NAME_CONFLICT",
                "existingId": conflict.existing_id,
                "existingName": conflict.existing_name,
            })),
        )
            .into_response(),
        Err(e) => {
            eprintln!("Error creating provider: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to create provider",
            )
        }
    }
}

/// `normalizeProxyPoolId` — `None` for "no pool", `Err` for a missing pool.
fn normalize_proxy_pool_id(
    state: &AppState,
    raw: Option<&Value>,
) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = match raw {
        Value::Null => return Ok(None),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "__none__" || trimmed == "\"\"" {
        return Ok(None);
    }
    match get_proxy_pool_by_id(&state.db, trimmed) {
        Ok(Some(_)) => Ok(Some(trimmed.to_string())),
        _ => Err("Proxy pool not found"),
    }
}

async fn get_one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_provider_connection_by_id(&state.db, &id) {
        Ok(Some(conn)) => Json(json!({ "connection": to_response(&conn) })).into_response(),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(e) => {
            eprintln!("Error fetching connection: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch connection",
            )
        }
    }
}

async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let existing = match get_provider_connection_by_id(&state.db, &id) {
        Ok(Some(c)) => c,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update connection",
            )
        }
    };
    let proxy = normalize_proxy_config(&body, true);
    if let Some(e) = proxy.error {
        return err_json(StatusCode::BAD_REQUEST, e);
    }
    let has_pool_field = body.get("proxyPoolId").is_some();
    let proxy_pool_id = if has_pool_field {
        match normalize_proxy_pool_id(&state, body.get("proxyPoolId")) {
            Ok(v) => v,
            Err(e) => return err_json(StatusCode::BAD_REQUEST, e),
        }
    } else {
        None
    };

    let mut update_data = Map::new();
    for key in [
        "name",
        "priority",
        "globalPriority",
        "defaultModel",
        "isActive",
        "testStatus",
        "lastError",
        "lastErrorAt",
    ] {
        if let Some(v) = body.get(key) {
            update_data.insert(key.into(), v.clone());
        }
    }
    let api_key = body.get("apiKey").and_then(Value::as_str).unwrap_or("");
    if !api_key.is_empty() && existing.get("authType").and_then(Value::as_str) == Some("apikey") {
        update_data.insert("apiKey".into(), Value::String(api_key.to_string()));
    }

    let incoming_psd = body.get("providerSpecificData");
    let should_merge = existing.get("providerSpecificData").is_some()
        || incoming_psd.is_some()
        || proxy.has_any_proxy_field
        || has_pool_field;
    if should_merge {
        let provider = existing
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_aws = ui::uses_aws_credential_form(provider);
        let mut merged = existing
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut incoming = incoming_psd
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        // An empty password field means "keep the saved credential"; null removes it.
        if is_aws && incoming.get("sessionToken") == Some(&Value::String(String::new())) {
            incoming.shift_remove("sessionToken");
        }
        for (k, v) in incoming {
            merged.insert(k, v);
        }
        if is_aws && merged.get("sessionToken") == Some(&Value::Null) {
            merged.shift_remove("sessionToken");
        }
        if proxy.has_any_proxy_field {
            merged.insert("connectionProxyEnabled".into(), Value::Bool(proxy.enabled));
            merged.insert("connectionProxyUrl".into(), Value::String(proxy.url));
            merged.insert("connectionNoProxy".into(), Value::String(proxy.no_proxy));
        }
        if has_pool_field {
            match proxy_pool_id {
                None => {
                    merged.shift_remove("proxyPoolId");
                }
                Some(p) => {
                    merged.insert("proxyPoolId".into(), Value::String(p));
                }
            }
        }
        update_data.insert("providerSpecificData".into(), Value::Object(merged));
    }

    match update_provider_connection(
        &state.db,
        &id,
        &Value::Object(update_data),
        &db_repos::now_iso(),
    ) {
        Ok(Some(conn)) => Json(json!({ "connection": to_response(&conn) })).into_response(),
        Ok(None) => err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(e) => {
            eprintln!("Error updating connection: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to update connection",
            )
        }
    }
}

async fn remove(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match delete_provider_connection(&state.db, &id) {
        Ok(true) => Json(json!({ "message": "Connection deleted successfully" })).into_response(),
        Ok(false) => err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(e) => {
            eprintln!("Error deleting connection: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to delete connection",
            )
        }
    }
}

// ---------------------------------------------------------------- client view

const SAFE_FIELDS: &[&str] = &[
    "id",
    "provider",
    "authType",
    "name",
    "email",
    "displayName",
    "priority",
    "globalPriority",
    "isActive",
    "defaultModel",
    "testStatus",
    "lastError",
    "lastErrorAt",
    "errorCode",
    "expiresAt",
    "lastUsedAt",
    "consecutiveUseCount",
    "createdAt",
    "updatedAt",
];

const SAFE_PSD_FIELDS: &[&str] = &[
    "baseUrl",
    "azureEndpoint",
    "deployment",
    "apiVersion",
    "accountId",
    "region",
    "projectId",
    "resourceUrl",
    "proxyPoolId",
    "connectionProxyEnabled",
    "connectionProxyUrl",
    "connectionNoProxy",
    "githubLogin",
    "githubName",
    "githubEmail",
    "githubUserId",
    "username",
    "firstName",
    "lastName",
    "authMethod",
    "authKind",
    "profileArn",
];

fn mask_name(name: &Value) -> Value {
    let Some(s) = name.as_str() else {
        return name.clone();
    };
    if s.chars().count() <= 16 {
        return name.clone();
    }
    // `/[a-zA-Z0-9_-]{32,}/` — a long unbroken token in the name is a secret.
    let bytes: Vec<char> = s.chars().collect();
    let mut run = 0usize;
    for c in &bytes {
        if c.is_ascii_alphanumeric() || *c == '_' || *c == '-' {
            run += 1;
            if run >= 32 {
                let head: String = bytes.iter().take(8).collect();
                return Value::String(format!("{head}***"));
            }
        } else {
            run = 0;
        }
    }
    name.clone()
}

fn sanitize(c: &Value) -> Value {
    let mut safe = Map::new();
    for f in SAFE_FIELDS {
        if let Some(v) = c.get(*f) {
            safe.insert((*f).to_string(), v.clone());
        }
    }
    if let Some(name) = safe.get("name").cloned() {
        if !name.is_null() {
            safe.insert("name".into(), mask_name(&name));
        }
    }
    if let Some(psd) = c.get("providerSpecificData").and_then(Value::as_object) {
        let mut kept = Map::new();
        for f in SAFE_PSD_FIELDS {
            if let Some(v) = psd.get(*f) {
                kept.insert((*f).to_string(), v.clone());
            }
        }
        safe.insert("providerSpecificData".into(), Value::Object(kept));
    }
    Value::Object(safe)
}

fn is_usage_eligible(c: &Value) -> bool {
    let provider = c.get("provider").and_then(Value::as_str).unwrap_or("");
    ui::is_usage_supported(provider)
        && (c.get("authType").and_then(Value::as_str) == Some("oauth")
            || is_lease_connection(c)
            || ui::is_usage_apikey(provider))
}

/// `isLeaseConnection` from `minimaxCodeLease.js` — a lease-backed MiniMax code
/// connection carries `providerSpecificData.leaseId`.
fn is_lease_connection(c: &Value) -> bool {
    c.get("providerSpecificData")
        .and_then(|p| p.get("leaseId"))
        .is_some_and(|v| !v.is_null())
}

#[derive(serde::Deserialize, Default)]
struct ClientQuery {
    provider: Option<String>,
    #[serde(rename = "accountStatus")]
    account_status: Option<String>,
    sort: Option<String>,
    page: Option<String>,
    #[serde(rename = "pageSize")]
    page_size: Option<String>,
}

fn positive_int(raw: Option<String>, fallback: usize) -> usize {
    match raw.and_then(|s| s.trim().parse::<i64>().ok()) {
        Some(n) if n > 0 => n as usize,
        _ => fallback,
    }
}

async fn client(State(state): State<Arc<AppState>>, Query(q): Query<ClientQuery>) -> Response {
    let conns = match get_provider_connections(&state.db, &ConnFilter::default()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error fetching providers for client: {e}");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch providers",
            );
        }
    };

    let provider = q.provider.unwrap_or_else(|| "all".into());
    let account_status = q.account_status.unwrap_or_else(|| "all".into());
    let sort = q.sort.unwrap_or_else(|| "priority".into());
    let page = positive_int(q.page, 1);
    let page_size = positive_int(q.page_size, 20).min(500);

    let eligible: Vec<&Value> = conns.iter().filter(|c| is_usage_eligible(c)).collect();

    let mut provider_options: Vec<String> = eligible
        .iter()
        .filter_map(|c| c.get("provider").and_then(Value::as_str).map(String::from))
        .collect();
    provider_options.sort();
    provider_options.dedup();

    let provider_filtered: Vec<&Value> = eligible
        .iter()
        .copied()
        .filter(|c| {
            provider == "all"
                || c.get("provider").and_then(Value::as_str) == Some(provider.as_str())
        })
        .collect();

    let account_filtered: Vec<&Value> = provider_filtered
        .iter()
        .copied()
        .filter(|c| {
            let active = c.get("isActive").map(db_repos::js_truthy).unwrap_or(true);
            match account_status.as_str() {
                "active" => active,
                "inactive" => !active,
                _ => true,
            }
        })
        .collect();

    let mut sorted: Vec<&Value> = account_filtered.clone();
    let provider_of = |c: &Value| {
        c.get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if sort == "provider" {
        sorted.sort_by(|a, b| {
            ui::usage_order(&provider_of(a))
                .cmp(&ui::usage_order(&provider_of(b)))
                .then_with(|| provider_of(a).cmp(&provider_of(b)))
        });
    } else {
        let priority_of = |c: &Value| {
            c.get("priority")
                .and_then(Value::as_f64)
                .unwrap_or(f64::from(i32::MAX))
        };
        sorted.sort_by(|a, b| {
            priority_of(a)
                .partial_cmp(&priority_of(b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| provider_of(a).cmp(&provider_of(b)))
        });
    }

    let total = sorted.len();
    let total_pages = std::cmp::max(1, total.div_ceil(page_size));
    let current_page = page.min(total_pages);
    let offset = (current_page - 1) * page_size;
    let page_conns: Vec<Value> = sorted
        .iter()
        .skip(offset)
        .take(page_size)
        .map(|c| sanitize(c))
        .collect();

    Json(json!({
        "connections": page_conns,
        "providerOptions": provider_options,
        "pagination": {
            "page": current_page,
            "pageSize": page_size,
            "total": total,
            "totalPages": total_pages,
        },
        "totals": {
            "eligibleConnections": eligible.len(),
            "providerFilteredConnections": provider_filtered.len(),
        },
    }))
    .into_response()
}

// ------------------------------------------------------------------ validation

/// Is the caller on the loopback? `isLocalRequest(request)`.
///
/// The guard re-stamps `x-5r-real-ip` from the TCP peer, so this header is the
/// only trustworthy source of the caller's address; a client-supplied
/// `X-Forwarded-For` was already stripped.
fn caller_is_local(headers: &http::HeaderMap) -> bool {
    headers
        .get("x-5r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|ip| ip == "127.0.0.1" || ip == "::1" || ip == "::ffff:127.0.0.1")
        .unwrap_or(false)
}

fn parse_url(raw: &str) -> Option<reqwest::Url> {
    reqwest::Url::parse(raw).ok()
}

async fn get_with_timeout(
    client: &reqwest::Client,
    url: &str,
    headers: Vec<(&'static str, String)>,
) -> Result<reqwest::Response, String> {
    let mut req = client.get(url).timeout(std::time::Duration::from_secs(10));
    for (k, v) in headers {
        req = req.header(k, v);
    }
    req.send().await.map_err(|e| describe_net_error(&e))
}

fn describe_net_error(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "Request timeout (>10s) - provider node not responding".into();
    }
    if e.is_connect() {
        return if e.to_string().contains("dns") || e.to_string().contains("resolve") {
            "DNS lookup failed - invalid domain or network issue".into()
        } else {
            "Connection refused - provider node offline or unreachable".into()
        };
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

async fn validate(
    State(state): State<Arc<AppState>>,
    headers: http::HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    // AWS-signed providers have no bearer key for the generic probes below, which
    // would reject Bedrock outright and send `bedrock-xai` to a literal
    // `{region}` host. `probeBedrockCredentials({ apiKey, providerSpecificData })`.
    if let Some(provider) = body.get("provider").and_then(Value::as_str) {
        if ui::uses_aws_credential_form(provider) {
            let mut credentials = body.clone();
            if let Some(psd) = body.get("providerSpecificData").cloned() {
                credentials["providerSpecificData"] = psd;
            }
            let (valid, error) = bedrock_probe(&state, &credentials).await;
            return Json(json!({ "valid": valid, "error": error })).into_response();
        }
    }
    let base_url = body.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let api_key = body.get("apiKey").and_then(Value::as_str).unwrap_or("");
    if base_url.is_empty() || api_key.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Base URL and API key required");
    }
    let Some(url) = parse_url(base_url) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid URL format");
    };
    if !caller_is_local(&headers) && ssrf_guard_core::assert_public_url(url.as_str()).is_err() {
        return err_json(StatusCode::BAD_REQUEST, "URL not allowed");
    }
    let kind = body.get("type").and_then(Value::as_str).unwrap_or("");
    let model_id = body
        .get("modelId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let http = &state.http;

    match kind {
        "custom-embedding" => {
            let base = base_url.trim().trim_end_matches('/');
            if model_id.is_empty() {
                return Json(json!({ "valid": false, "error": "Model ID required for embedding validation" }))
                    .into_response();
            }
            let res = http
                .post(format!("{base}/embeddings"))
                .timeout(std::time::Duration::from_secs(10))
                .bearer_auth(api_key)
                .json(&json!({ "model": model_id, "input": "ping" }))
                .send()
                .await;
            match res {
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
            }
        }
        "anthropic-compatible" => {
            let mut base = base_url.trim().trim_end_matches('/').to_string();
            if base.ends_with("/messages") {
                base.truncate(base.len() - "/messages".len());
            }
            let res = get_with_timeout(
                http,
                &format!("{base}/models"),
                vec![
                    ("x-api-key", api_key.to_string()),
                    ("anthropic-version", "2023-06-01".into()),
                    ("Authorization", format!("Bearer {api_key}")),
                ],
            )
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
                    anthropic_chat_fallback(http, &base, api_key, &model_id).await
                }
                Err(msg) => Json(json!({ "valid": false, "error": msg })).into_response(),
            }
        }
        _ => {
            let base = base_url.trim().trim_end_matches('/');
            let res = get_with_timeout(
                http,
                &format!("{base}/models"),
                vec![("Authorization", format!("Bearer {api_key}"))],
            )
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
                        .bearer_auth(api_key)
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
                            Json(
                                json!({ "valid": false, "error": chat_error(s), "method": "chat" }),
                            )
                            .into_response()
                        }
                        Err(e) => Json(json!({ "valid": false, "error": describe_net_error(&e) }))
                            .into_response(),
                    }
                }
                Err(msg) => Json(json!({ "valid": false, "error": msg })).into_response(),
            }
        }
    }
}

async fn anthropic_chat_fallback(
    http: &reqwest::Client,
    base: &str,
    api_key: &str,
    model_id: &str,
) -> Response {
    let res = http
        .post(format!("{base}/chat/completions"))
        .timeout(std::time::Duration::from_secs(10))
        .bearer_auth(api_key)
        .header("x-api-key", api_key)
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "model": model_id,
            "messages": [{ "role": "user", "content": "ping" }],
            "max_tokens": 1,
        }))
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            Json(json!({ "valid": true, "method": "chat" })).into_response()
        }
        Ok(r) => {
            let s = r.status().as_u16();
            Json(json!({ "valid": false, "error": chat_error(s), "method": "chat" }))
                .into_response()
        }
        Err(e) => Json(json!({ "valid": false, "error": describe_net_error(&e) })).into_response(),
    }
}

// ------------------------------------------------------------------- remaining

/// `FREE_PROVIDERS` / `OAUTH_PROVIDERS` / `APIKEY_PROVIDERS` live in the registry
/// as `authType` + `noAuth`; this is `getAuthGroup`'s fallback order.
fn auth_group(provider: &str, connection: Option<&Value>) -> &'static str {
    if let Some(auth_type) = connection
        .and_then(|c| c.get("authType"))
        .and_then(Value::as_str)
        .filter(|a| !a.is_empty())
    {
        if auth_type == "oauth" {
            return if provider_registry::ui::is_free_tier(provider) {
                "free"
            } else {
                "oauth"
            };
        }
        // `apikey` / `cookie` / anything else is its own group name, but the
        // batch modes only know the four below.
        return match auth_type {
            "apikey" | "api_key" => "apikey",
            "cookie" => "apikey",
            _ => "apikey",
        };
    }
    if provider_registry::ui::is_free_tier(provider) {
        return "free";
    }
    if provider_registry::ui::is_apikey_provider(provider) {
        return "apikey";
    }
    "oauth"
}

fn is_compatible_provider(provider: &str) -> bool {
    provider_registry::ui::is_openai_compatible(provider)
        || provider_registry::ui::is_anthropic_compatible(provider)
}

async fn test_batch(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
    if mode.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "mode is required");
    }
    let provider_id = body.get("providerId").and_then(Value::as_str).unwrap_or("");

    let all = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: None,
            is_active: Some(true),
        },
    )
    .unwrap_or_default();

    let selected: Vec<Value> = match mode {
        "provider" if !provider_id.is_empty() => all
            .iter()
            .filter(|c| c.get("provider").and_then(Value::as_str) == Some(provider_id))
            .cloned()
            .collect(),
        "oauth" => all
            .iter()
            .filter(|c| auth_group(provider_of(c), Some(c)) == "oauth")
            .cloned()
            .collect(),
        "free" => all
            .iter()
            .filter(|c| auth_group(provider_of(c), Some(c)) == "free")
            .cloned()
            .collect(),
        "apikey" => all
            .iter()
            .filter(|c| auth_group(provider_of(c), Some(c)) == "apikey")
            .cloned()
            .collect(),
        "compatible" => all
            .iter()
            .filter(|c| is_compatible_provider(provider_of(c)))
            .cloned()
            .collect(),
        "all" => all.clone(),
        _ => {
            return err_json(
                StatusCode::BAD_REQUEST,
                "Invalid mode. Use: provider, oauth, free, apikey, compatible, all",
            )
        }
    };

    let tested_at = db_repos::now_iso();
    let mut results: Vec<Value> = Vec::with_capacity(selected.len());
    for conn in &selected {
        let id = conn
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let provider = provider_of(conn).to_string();
        let connection_name = conn
            .get("name")
            .or_else(|| conn.get("email"))
            .and_then(Value::as_str)
            .unwrap_or(&provider)
            .to_string();
        let auth_type = conn
            .get("authType")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| auth_group(&provider, Some(conn)).to_string());
        let outcome = probe_connection(&state, &id).await;
        results.push(json!({
            "provider": provider,
            "connectionId": id,
            "connectionName": connection_name,
            "authType": auth_type,
            "valid": outcome.valid,
            "latencyMs": outcome.latency_ms,
            "error": outcome.error,
            "diagnosis": outcome.diagnosis,
            "statusCode": outcome.status_code,
            "testedAt": outcome.tested_at.unwrap_or_else(|| tested_at.clone()),
        }));
    }
    let passed = results.iter().filter(|r| r["valid"] == json!(true)).count();
    Json(json!({
        "mode": mode,
        "providerId": if provider_id.is_empty() { Value::Null } else { json!(provider_id) },
        "results": results,
        "testedAt": tested_at,
        "summary": {
            "total": results.len(),
            "passed": passed,
            "failed": results.len() - passed,
        },
    }))
    .into_response()
}

fn provider_of(conn: &Value) -> &str {
    conn.get("provider").and_then(Value::as_str).unwrap_or("")
}

struct ProbeOutcome {
    valid: bool,
    latency_ms: u64,
    error: Option<String>,
    diagnosis: Option<Value>,
    status_code: Option<u16>,
    tested_at: Option<String>,
    /// `refreshed` in the source's `testSingleConnection` result.
    refreshed: bool,
}

/// The `testApiKeyConnection` cases with a bespoke probe and **no** registry
/// `validateUrl`: OpenAI (`testUtils.js:645`), Gemini (`:662`, key as query
/// param), Deepgram (`:822`, `Token` header), Xiaomi MiMo Token Plan (`:891`).
///
/// `scheme` selects the auth header at the call site: `bearer`, `token`, or
/// `none` (the key already rides the URL). `None` means the provider is not one
/// of these; the registry `validateUrl` path then applies as before.
fn explicit_stt_probe(provider: &str, secret: &str) -> Option<(String, &'static str)> {
    match provider {
        "openai" => Some(("https://api.openai.com/v1/models".to_string(), "bearer")),
        "gemini" => Some((
            format!("https://generativelanguage.googleapis.com/v1/models?key={secret}"),
            "none",
        )),
        "deepgram" => Some(("https://api.deepgram.com/v1/projects".to_string(), "token")),
        "xiaomi-tokenplan" => Some((
            "https://token-plan-sgp.xiaomimimo.com/v1/models".to_string(),
            "bearer",
        )),
        _ => None,
    }
}

/// `testSingleConnection(id)` — probe the connection's validate URL with the
/// stored credential and record the verdict on the connection.
/// `probeBedrockCredentials(credentials, fetchFn)` — resolve, sign, then report.
///
/// The request is a `GET` on the control-plane host with `redirect: error`, and
/// the transport is the connection's own proxy, so a pool-bound connection is
/// tested the way it will actually be used.
async fn bedrock_probe(state: &Arc<AppState>, conn: &Value) -> (bool, Option<String>) {
    let env = aws_core::AwsEnv::from_process();
    let now = crate::usage::now_ms_i64();
    let (url, headers) = match aws_core::bedrock_probe_request(Some(conn), &env, now) {
        aws_core::ProbeOutcome::Request { url, headers } => (url, headers),
        // Resolution failures are exactly what the user must fix.
        aws_core::ProbeOutcome::Invalid(message) => return (false, Some(message)),
    };
    // Tests pin the control-plane host; production passes the URL through.
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::chat_host_url(&url).unwrap_or(url);
    let proxy =
        crate::usage::proxy::ProxyOptions::for_usage_route(state, conn.get("providerSpecificData"));
    let client = match proxy.client_no_redirect(&url) {
        Ok(Some(client)) => client,
        Ok(None) => state.http.clone(),
        Err(message) => return (false, Some(message)),
    };
    let mut request = client.get(&url).timeout(std::time::Duration::from_millis(
        config_core::aws::BEDROCK_PROBE_TIMEOUT_MS as u64,
    ));
    for (name, value) in &headers {
        request = request.header(name.as_str(), value.as_str());
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = response.status().is_success();
            let error_type = response
                .headers()
                .get(config_core::aws::BEDROCK_ERROR_TYPE_HEADER)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let message = if ok {
                None
            } else {
                response.json::<Value>().await.ok().and_then(|body| {
                    body.get("message")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
            };
            aws_core::bedrock_probe_verdict(ok, status, error_type.as_deref(), message.as_deref())
        }
        // A timeout is the source's own message; anything else surfaces as-is.
        Err(error) if error.is_timeout() => {
            (false, Some("AWS credential probe timed out".to_string()))
        }
        Err(error) => (false, Some(error.to_string())),
    }
}

async fn probe_connection(state: &Arc<AppState>, id: &str) -> ProbeOutcome {
    let started = std::time::Instant::now();
    let conn = match get_provider_connection_by_id(&state.db, id) {
        Ok(Some(c)) => c,
        Ok(None) => {
            return ProbeOutcome {
                valid: false,
                latency_ms: 0,
                error: Some("Connection not found".into()),
                diagnosis: None,
                status_code: None,
                tested_at: None,
                refreshed: false,
            }
        }
        Err(_) => {
            return ProbeOutcome {
                valid: false,
                latency_ms: 0,
                error: Some("Failed to test connection".into()),
                diagnosis: None,
                status_code: None,
                tested_at: None,
                refreshed: false,
            }
        }
    };
    let provider = provider_of(&conn).to_string();

    // Web-cookie providers: a session probe is the only meaningful test — the
    // generic key probe has no way to read a cookie header. An inconclusive
    // probe keeps the connection active, so a network hiccup cannot mark a
    // healthy session broken.
    if crate::services::web_identity::has_probe(&provider) {
        let credential = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let identity =
            crate::services::web_identity::fetch(&state.http, &provider, credential).await;
        let valid = identity.status() != "invalid";
        let error = match identity.status() {
            "valid" => None,
            "invalid" => identity.error().map(str::to_string),
            _ => Some(format!(
                "Could not verify the session: {}",
                identity.error().unwrap_or("unknown")
            )),
        };
        let now = db_repos::now_iso();
        let _ = update_provider_connection(
            &state.db,
            id,
            &json!({
                "testStatus": if valid { "active" } else { "error" },
                "lastError": error,
                "lastErrorAt": if valid { Value::Null } else { Value::String(now.clone()) },
            }),
            &now,
        );
        return ProbeOutcome {
            valid,
            latency_ms: started.elapsed().as_millis() as u64,
            error,
            diagnosis: None,
            status_code: None,
            tested_at: None,
            refreshed: false,
        };
    }

    // AWS-signed providers have no bearer key for the generic probe below, which
    // would reject Bedrock outright — and send `bedrock-xai` to a literal
    // `{region}` host. `probeBedrockCredentials(connection, fetchWithConnectionProxy)`.
    if ui::uses_aws_credential_form(&provider) {
        let (valid, error) = bedrock_probe(state, &conn).await;
        let now = db_repos::now_iso();
        let _ = update_provider_connection(
            &state.db,
            id,
            &json!({
                "testStatus": if valid { "active" } else { "error" },
                "lastError": error,
                "lastErrorAt": if valid { Value::Null } else { Value::String(now.clone()) },
            }),
            &now,
        );
        return ProbeOutcome {
            valid,
            latency_ms: started.elapsed().as_millis() as u64,
            error,
            diagnosis: None,
            status_code: None,
            tested_at: None,
            refreshed: false,
        };
    }

    // OpenAI-compatible / Anthropic-compatible nodes have no `validateUrl` in the
    // registry; probe their own base URL like the source's `testApiKeyConnection`.
    // (ADR parity: without this every compatible node's "Test" reported
    // "Provider test not supported".)
    if ui::is_openai_compatible(&provider) {
        let base_url = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("baseUrl"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if base_url.is_empty() {
            let now = db_repos::now_iso();
            let _ = update_provider_connection(
                &state.db,
                id,
                &json!({
                    "testStatus": "error",
                    "lastError": "Missing base URL",
                    "lastErrorAt": now.clone(),
                }),
                &now,
            );
            return ProbeOutcome {
                valid: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some("Missing base URL".into()),
                diagnosis: None,
                status_code: None,
                tested_at: Some(now),
                refreshed: false,
            };
        }
        let secret = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let url = format!("{base_url}/models");
        let mut req = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10));
        if !secret.is_empty() {
            req = req.bearer_auth(secret);
        }
        return match req.send().await {
            Ok(r) => {
                let status = r.status().as_u16();
                let valid = r.status().is_success();
                let error = if valid {
                    None
                } else {
                    Some("Invalid API key or base URL".to_string())
                };
                let now = db_repos::now_iso();
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": if valid { "active" } else { "error" },
                        "lastError": error.clone(),
                        "lastErrorAt": if valid { Value::Null } else { Value::String(now.clone()) },
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error,
                    diagnosis: None,
                    status_code: Some(status),
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
            Err(e) => {
                let message = describe_net_error(&e);
                let now = db_repos::now_iso();
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": "error",
                        "lastError": message.clone(),
                        "lastErrorAt": now.clone(),
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error: Some(message),
                    diagnosis: None,
                    status_code: None,
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
        };
    }

    if ui::is_anthropic_compatible(&provider) {
        let mut base_url = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("baseUrl"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if base_url.is_empty() {
            let now = db_repos::now_iso();
            let _ = update_provider_connection(
                &state.db,
                id,
                &json!({
                    "testStatus": "error",
                    "lastError": "Missing base URL",
                    "lastErrorAt": now.clone(),
                }),
                &now,
            );
            return ProbeOutcome {
                valid: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some("Missing base URL".into()),
                diagnosis: None,
                status_code: None,
                tested_at: Some(now),
                refreshed: false,
            };
        }
        if base_url.ends_with("/messages") {
            base_url = base_url[..base_url.len() - 9]
                .trim_end_matches('/')
                .to_string();
        }
        let url = format!("{base_url}/v1/messages");
        let secret = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let default_model = conn
            .get("defaultModel")
            .and_then(Value::as_str)
            .unwrap_or("claude-3-haiku-20240307");
        let mut req = state
            .http
            .post(&url)
            .timeout(std::time::Duration::from_secs(10));
        if !secret.is_empty() {
            req = req
                .header("x-api-key", secret)
                .header("anthropic-version", "2023-06-01")
                .bearer_auth(secret);
        }
        let probe_body = json!({
            "model": default_model,
            "max_tokens": 1,
            "messages": [{"role": "user", "content": "test"}]
        });
        return match req.json(&probe_body).send().await {
            Ok(r) => {
                let status = r.status().as_u16();
                // 400/529 still confirm the key is accepted; only 401/403 mean bad.
                let valid = status != 401 && status != 403;
                let error = if valid {
                    None
                } else {
                    Some("Invalid API key or base URL".to_string())
                };
                let now = db_repos::now_iso();
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": if valid { "active" } else { "error" },
                        "lastError": error.clone(),
                        "lastErrorAt": if valid { Value::Null } else { Value::String(now.clone()) },
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error,
                    diagnosis: None,
                    status_code: Some(status),
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
            Err(e) => {
                let message = describe_net_error(&e);
                let now = db_repos::now_iso();
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": "error",
                        "lastError": message.clone(),
                        "lastErrorAt": now.clone(),
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error: Some(message),
                    diagnosis: None,
                    status_code: None,
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
        };
    }

    // Providers whose `testApiKeyConnection` case names its own probe endpoint —
    // these have no registry `validateUrl`, so without this they answered
    // "Provider test not supported" while the source tested them.
    let secret = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
    if let Some((url, scheme)) = explicit_stt_probe(&provider, secret) {
        let mut req = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10));
        req = match scheme {
            "bearer" if !secret.is_empty() => req.bearer_auth(secret),
            "token" if !secret.is_empty() => {
                req.header(header::AUTHORIZATION, format!("Token {secret}"))
            }
            _ => req,
        };
        let now = db_repos::now_iso();
        return match req.send().await {
            Ok(r) => {
                let status = r.status().as_u16();
                let valid = r.status().is_success();
                let error = if valid {
                    None
                } else {
                    Some("Invalid API key".to_string())
                };
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": if valid { "active" } else { "error" },
                        "lastError": error,
                        "lastErrorAt": if valid { Value::Null } else { Value::String(now.clone()) },
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error,
                    diagnosis: None,
                    status_code: Some(status),
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
            Err(e) => {
                let message = describe_net_error(&e);
                let _ = update_provider_connection(
                    &state.db,
                    id,
                    &json!({
                        "testStatus": "error",
                        "lastError": message.clone(),
                        "lastErrorAt": now.clone(),
                    }),
                    &now,
                );
                ProbeOutcome {
                    valid: false,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error: Some(message),
                    diagnosis: None,
                    status_code: None,
                    tested_at: Some(now),
                    refreshed: false,
                }
            }
        };
    }

    let Some(url) = provider_registry::provider_config(&provider).and_then(|c| {
        c.get("validateUrl")
            .and_then(Value::as_str)
            .map(String::from)
    }) else {
        // `testSingleConnection` reports an explicit failure here, never a
        // success: an untested account is not a working one.
        return ProbeOutcome {
            valid: false,
            latency_ms: started.elapsed().as_millis() as u64,
            error: Some("Provider test not supported".into()),
            diagnosis: None,
            status_code: None,
            tested_at: None,
            refreshed: false,
        };
    };
    // `testSingleConnection` refreshes an OAuth connection before probing, so a
    // token that expired since the last call does not read as a dead account.
    let (conn, refreshed) = if conn.get("authType").and_then(Value::as_str) == Some("oauth") {
        let (fresh, did) = crate::services::token_refresh::ensure_fresh_credentials(
            state, &provider, &conn, false,
        )
        .await;
        (fresh, did)
    } else {
        (conn, false)
    };
    let secret = conn
        .get("apiKey")
        .or_else(|| conn.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or("");

    let mut request = state
        .http
        .get(&url)
        .timeout(std::time::Duration::from_secs(10));
    if !secret.is_empty() {
        request = if provider_registry::ui::is_anthropic_compatible(&provider)
            || provider_registry::provider_config(&provider)
                .and_then(|c| {
                    c.get("authType")
                        .and_then(Value::as_str)
                        .map(|a| a == "key")
                })
                .unwrap_or(false)
        {
            request.header("x-api-key", secret)
        } else {
            request.bearer_auth(secret)
        };
    }

    match request.send().await {
        Ok(r) => {
            let status = r.status().as_u16();
            let valid = r.status().is_success();
            let _ = update_provider_connection(
                &state.db,
                id,
                &json!({
                    "testStatus": if valid { "active" } else { "error" },
                    "lastError": if valid { Value::Null } else { Value::String(format!("HTTP {status}")) },
                    "lastErrorAt": if valid { Value::Null } else { Value::String(db_repos::now_iso()) },
                }),
                &db_repos::now_iso(),
            );
            ProbeOutcome {
                valid,
                latency_ms: started.elapsed().as_millis() as u64,
                error: if valid {
                    None
                } else {
                    Some(format!("HTTP {status}"))
                },
                diagnosis: if valid {
                    None
                } else {
                    Some(json!({
                        "type": "auth_error",
                        "source": "upstream",
                        "code": status,
                        "message": format!("HTTP {status}"),
                    }))
                },
                status_code: Some(status),
                tested_at: None,
                refreshed,
            }
        }
        Err(e) => {
            let message = describe_net_error(&e);
            let _ = update_provider_connection(
                &state.db,
                id,
                &json!({
                    "testStatus": "error",
                    "lastError": message,
                    "lastErrorAt": db_repos::now_iso(),
                }),
                &db_repos::now_iso(),
            );
            ProbeOutcome {
                valid: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(message.clone()),
                diagnosis: Some(json!({
                    "type": "network_error",
                    "source": "local",
                    "code": Value::Null,
                    "message": message,
                })),
                status_code: None,
                tested_at: None,
                refreshed,
            }
        }
    }
}

/// `POST /api/providers/web-login` — start a headed browser session.
///
/// Answers **202** at once and lets the caller poll `GET ?provider=`. A profile
/// already open for another provider is a 500 with the source's actionable
/// message (Chromium refuses a second launch on one persistent profile).
async fn web_login(State(state): State<Arc<AppState>>, Json(body): Json<Value>) -> Response {
    let provider = body
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let profile = match body.get("profile").and_then(Value::as_str).map(str::trim) {
        Some(p) if !p.is_empty() => p.to_string(),
        _ => "default".to_string(),
    };
    if config_core::web_login_config::get_web_login_config(&provider).is_none() {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("Web login not supported for \"{provider}\""),
        );
    }
    match state
        .web_logins
        .start(&provider, &profile, &state.config.data_dir)
    {
        Ok(session) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "provider": session.provider_id,
                "profile": session.profile,
                "status": session.status.as_str(),
            })),
        )
            .into_response(),
        Err(message) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

/// `WEB_LOGIN_CONFIGS` keys, in source order — the providers that offer a
/// browser login at all.
pub const WEB_LOGIN_PROVIDERS: [&str; 6] = [
    "grok-web",
    "chatgpt-web",
    "gemini-web",
    "muse-web",
    "deepseek-web",
    "uc-web",
];

/// `listWebLoginProfiles()` — directory names under `<data>/browser-profiles`,
/// excluding the internal `web-login` profile, sorted.
pub fn list_web_login_profiles(data_dir: &str) -> Vec<String> {
    let root = std::path::Path::new(data_dir).join("browser-profiles");
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name != "web-login")
        .collect();
    out.sort();
    out
}

#[derive(serde::Deserialize, Default)]
struct WebLoginQuery {
    provider: Option<String>,
}

/// `GET /api/providers/web-login` — the supported provider list, or one
/// provider's session status.
///
/// The status answer is where a finished capture becomes a connection: the
/// first poll after `status: "success"` probes the credential for the account's
/// email and writes (or refreshes) the connection row. A probe that says
/// **invalid** is treated as the probe rejecting the request shape rather than
/// the user's fresh session being stale, exactly as the source notes — the
/// capture itself is authoritative.
async fn web_login_status(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WebLoginQuery>,
) -> Response {
    let Some(provider) = q.provider.as_deref().filter(|p| !p.is_empty()) else {
        return Json(json!({
            "providers": WEB_LOGIN_PROVIDERS,
            "profiles": list_web_login_profiles(&state.config.data_dir),
        }))
        .into_response();
    };
    let Some(mut session) = state.web_logins.status(provider) else {
        return err_json(StatusCode::NOT_FOUND, "No login session for this provider");
    };

    if let Some(unsaved) = state.web_logins.take_unsaved(provider) {
        match save_login(&state, &unsaved).await {
            Ok((id, email)) => state.web_logins.mark_saved(provider, &id, &email),
            Err(message) => {
                state.web_logins.fail(provider, &message);
            }
        }
        // Re-read so the reply carries whatever the save just changed.
        if let Some(updated) = state.web_logins.status(provider) {
            session = updated;
        }
    }

    let preview = session.credential.as_deref().map(|credential| {
        // `${credential.slice(0, 10)}…`
        let head: String = credential.chars().take(10).collect();
        format!("{head}…")
    });

    Json(json!({
        "provider": session.provider_id,
        "status": session.status.as_str(),
        "profile": session.profile,
        "error": session.error,
        "connectionId": session.saved_connection_id,
        "email": session.account_email,
        "credentialPreview": preview,
    }))
    .into_response()
}

/// The identity probe + connection write of `GET ?provider=`.
///
/// Returns the connection id and the account email, or the message that should
/// become the session's error.
async fn save_login(
    state: &Arc<AppState>,
    session: &crate::services::web_login::LoginSession,
) -> Result<(String, String), String> {
    const AUTH_METHOD: &str = "web-login";
    let provider = session.provider_id.as_str();
    let credential = session
        .credential
        .as_deref()
        .ok_or_else(|| "The captured session is empty".to_string())?;

    let identity = crate::services::web_identity::fetch(&state.http, provider, credential).await;
    if let Some(error) = identity.error() {
        if identity.status() == "invalid" {
            let message = if error.is_empty() {
                "The captured session was rejected".to_string()
            } else {
                error.to_string()
            };
            return Err(message);
        }
        // Unknown: the network failed, so the capture stands but the account
        // name stays unknown.
    }
    let email = identity.email().to_string();
    let provider_name =
        provider_registry::ui::provider_name(provider).unwrap_or(provider.to_string());
    let name = if email.is_empty() {
        provider_name
    } else {
        email.clone()
    };

    let config = config_core::web_login_config::get_web_login_config(provider);
    let mut provider_specific = Map::new();
    provider_specific.insert("authMethod".into(), json!(AUTH_METHOD));
    if config.and_then(|c| c.credential_from) == Some("localStorageValue") {
        provider_specific.insert("tokenSource".into(), json!("localStorage"));
    }

    let mut rows: Vec<Value> = get_provider_connections(
        &state.db,
        &ConnFilter {
            provider: Some(provider),
            is_active: None,
        },
    )
    .unwrap_or_default()
    .into_iter()
    .filter(|connection| {
        connection
            .get("providerSpecificData")
            .and_then(|psd| psd.get("authMethod"))
            .and_then(Value::as_str)
            == Some(AUTH_METHOD)
    })
    .collect();
    // `sort((a,b) => new Date(b.updatedAt||0) - new Date(a.updatedAt||0))`
    rows.sort_by(|a, b| {
        let a = a.get("updatedAt").and_then(Value::as_str).unwrap_or("");
        let b = b.get("updatedAt").and_then(Value::as_str).unwrap_or("");
        b.cmp(a)
    });

    // Match by account email so a second Google account keeps its own row; with
    // no email, fall back to the single web-login row this button created.
    let existing = if !email.is_empty() {
        rows.iter()
            .find(|connection| connection.get("email").and_then(Value::as_str) == Some(&email))
            .cloned()
    } else if rows.len() == 1 {
        Some(rows[0].clone())
    } else {
        None
    };

    let now = db_repos::now_iso();
    match existing {
        Some(existing) => {
            let id = existing
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            // `{...existing.providerSpecificData, ...providerSpecificData}`
            let mut merged_psd = existing
                .get("providerSpecificData")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let incoming = provider_specific.clone();
            if let Some(target) = merged_psd.as_object_mut() {
                for (key, value) in incoming {
                    target.insert(key, value);
                }
            }
            let mut update = Map::new();
            update.insert("apiKey".into(), Value::String(credential.to_string()));
            update.insert("name".into(), Value::String(name));
            update.insert(
                "email".into(),
                if email.is_empty() {
                    existing.get("email").cloned().unwrap_or(Value::Null)
                } else {
                    Value::String(email.clone())
                },
            );
            update.insert("providerSpecificData".into(), merged_psd);
            update.insert("testStatus".into(), json!("active"));
            update.insert("lastError".into(), Value::Null);
            update.insert("lastErrorAt".into(), Value::Null);
            update.insert("isActive".into(), json!(true));
            let updated = update_provider_connection(&state.db, &id, &Value::Object(update), &now)
                .map_err(|error| format!("Failed to save connection: {error}"))?;
            let saved_id = updated
                .as_ref()
                .and_then(|connection| connection.get("id"))
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();

            // A same-account login twice used to leave a stale duplicate row.
            if !email.is_empty() {
                for duplicate in &rows {
                    if duplicate.get("id").and_then(Value::as_str) == Some(id.as_str()) {
                        continue;
                    }
                    if duplicate.get("email").and_then(Value::as_str) == Some(email.as_str()) {
                        drop(delete_provider_connection(&state.db, &id_of(duplicate)));
                    }
                }
            }
            Ok((saved_id, email))
        }
        None => {
            let mut data = Map::new();
            data.insert("provider".into(), Value::String(provider.to_string()));
            data.insert("authType".into(), json!("cookie"));
            data.insert("name".into(), Value::String(name));
            data.insert(
                "email".into(),
                if email.is_empty() {
                    Value::Null
                } else {
                    Value::String(email.clone())
                },
            );
            data.insert("apiKey".into(), Value::String(credential.to_string()));
            data.insert("priority".into(), json!(1));
            data.insert(
                "providerSpecificData".into(),
                Value::Object(provider_specific),
            );
            data.insert("isActive".into(), json!(true));
            // Harvested from a live logged-in session, so it is known good.
            data.insert("testStatus".into(), json!("active"));
            data.insert("allowOverwrite".into(), json!(false));
            match create_provider_connection(&state.db, &Value::Object(data), &now) {
                Ok(connection) => Ok((id_of(&connection), email)),
                Err(db_repos::connections::ConnectionError::NameConflict(conflict)) => {
                    Err(format!(
                        "A connection named \"{}\" already exists — edit or delete it first",
                        conflict.existing_name
                    ))
                }
                Err(error) => Err(format!("Failed to save connection: {error}")),
            }
        }
    }
}

fn id_of(connection: &Value) -> String {
    connection
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// `DELETE /api/providers/web-login` — `cancelWebLogin(provider)`.
async fn web_login_cancel(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WebLoginQuery>,
) -> Response {
    let Some(provider) = q.provider.as_deref().filter(|p| !p.is_empty()) else {
        return err_json(StatusCode::BAD_REQUEST, "provider is required");
    };
    Json(json!({ "cancelled": state.web_logins.cancel(provider) })).into_response()
}

/// `GET /api/providers/kilo/free-models` — Kilo's free catalogue, 1h cached,
/// and the expired cache is still served when the upstream is down.
async fn kilo_free_models(State(state): State<Arc<AppState>>) -> Response {
    const URL: &str = "https://api.kilo.ai/api/gateway/models";
    const TTL_MS: u64 = 60 * 60 * 1000;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let cached = state
        .kilo_models_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    if let Some(cache) = &cached {
        if now.saturating_sub(cache.fetched_at) < TTL_MS {
            return Json(json!({ "models": cache.models, "cached": true })).into_response();
        }
    }

    let fetched = state
        .http
        .get(URL)
        .timeout(std::time::Duration::from_secs(10))
        .header(axum::http::header::ACCEPT, "application/json")
        .send()
        .await;
    let models = match fetched {
        Ok(r) if r.status().is_success() => {
            let json: Value = r.json().await.unwrap_or_else(|_| json!({}));
            let free: Vec<Value> = json
                .get("data")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|m| m.get("isFree") == Some(&Value::Bool(true)))
                .map(|m| {
                    json!({
                        "id": m.get("id").cloned().unwrap_or(Value::Null),
                        "name": m.get("name").cloned().unwrap_or(Value::Null),
                        "isFree": true,
                        "context_length": m.get("context_length").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect();
            *state
                .kilo_models_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(crate::state::KiloModelsCache {
                models: free.clone(),
                fetched_at: now,
            });
            return Json(json!({ "models": free, "cached": false })).into_response();
        }
        Ok(r) => format!("Kilo API returned {}", r.status().as_u16()),
        Err(e) => e.to_string(),
    };

    // A stale cache beats an error.
    if let Some(cache) = cached {
        return Json(json!({
            "models": cache.models,
            "cached": true,
            "warning": models,
        }))
        .into_response();
    }
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "models": [],
            "error": format!("Failed to fetch Kilo models: {models}"),
        })),
    )
        .into_response()
}

/// `FILTERS` from `providers/suggested-models/filters.js`, one function each.
fn filter_catalog(kind: &str, models: &[Value]) -> Option<Vec<Value>> {
    let sorter_desc = |mut v: Vec<Value>| {
        v.sort_by(|a, b| {
            b.get("contextLength")
                .and_then(Value::as_u64)
                .unwrap_or(0)
                .cmp(&a.get("contextLength").and_then(Value::as_u64).unwrap_or(0))
        });
        v
    };
    Some(match kind {
        "openrouter-free" => sorter_desc(
            models
                .iter()
                .filter(|m| {
                    m.pointer("/pricing/prompt") == Some(&json!("0"))
                        && m.pointer("/pricing/completion") == Some(&json!("0"))
                        && m.get("context_length").and_then(Value::as_u64).unwrap_or(0) >= 200_000
                })
                .map(|m| {
                    json!({
                        "id": m.get("id").cloned().unwrap_or(Value::Null),
                        "name": m.get("name").cloned().unwrap_or(Value::Null),
                        "contextLength": m.get("context_length").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect(),
        ),
        "opencode-free" => models
            .iter()
            .filter(|m| {
                let id = m.get("id").and_then(Value::as_str).unwrap_or("");
                (id.ends_with("-free") || id == "big-pickle") && id != "deepseek-v4-flash-free"
            })
            .map(|m| json!({"id": m.get("id").cloned().unwrap_or(Value::Null), "name": m.get("id").cloned().unwrap_or(Value::Null)}))
            .collect(),
        "opencode-go" => models
            .iter()
            .filter(|m| m.get("id").is_some_and(Value::is_string))
            .map(|m| json!({"id": m.get("id").cloned().unwrap_or(Value::Null), "name": m.get("id").cloned().unwrap_or(Value::Null)}))
            .collect(),
        "mimo-free" => models
            .iter()
            .filter(|m| {
                m.get("id").and_then(Value::as_str).is_some_and(|id| id.starts_with("mimo"))
                    || m.get("name")
                        .and_then(Value::as_str)
                        .is_some_and(|n| n.to_ascii_lowercase().contains("mimo"))
            })
            .map(|m| {
                json!({
                    "id": m.get("id").cloned().unwrap_or(Value::Null),
                    "name": m.get("name").or_else(|| m.get("id")).cloned().unwrap_or(Value::Null),
                })
            })
            .collect(),
        "minimax-code" => {
            // `{providers:[{providerId:"minimax", config:{models:{<id>:{…}}}}]}`
            let env = models.first().cloned().unwrap_or(Value::Null);
            let provider = env
                .get("providers")
                .and_then(Value::as_array)
                .and_then(|list| {
                    list.iter().find(|p| p.get("providerId").and_then(Value::as_str) == Some("minimax"))
                });
            let mut out: Vec<Value> = provider
                .and_then(|p| p.pointer("/config/models"))
                .and_then(Value::as_object)
                .map(|models| {
                    models
                        .iter()
                        .filter(|(id, m)| !id.trim().is_empty() && m.is_object())
                        .map(|(id, m)| {
                            json!({
                                "id": id,
                                "name": m.get("name").and_then(Value::as_str).unwrap_or(id),
                                "contextLength": m.pointer("/limit/context")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            out.sort_by(|a, b| {
                b.get("contextLength").and_then(Value::as_u64).unwrap_or(0)
                    .cmp(&a.get("contextLength").and_then(Value::as_u64).unwrap_or(0))
            });
            out
        }
        "airforce-free" => {
            let mut out: Vec<Value> = models
                .iter()
                .filter(|m| {
                    let free = m.get("tier").and_then(Value::as_str) == Some("free")
                        || m.get("id").and_then(Value::as_str).is_some_and(|i| i.ends_with(":free"));
                    let chat = m.get("supports_chat") == Some(&Value::Bool(true));
                    let kind_ok = match m.get("media_type").and_then(Value::as_str) {
                        None => true,
                        Some(k) => k == "chat" || k == "text",
                    };
                    free && chat && kind_ok
                })
                .map(|m| {
                    json!({
                        "id": m.get("id").cloned().unwrap_or(Value::Null),
                        "name": m.get("name").or_else(|| m.get("id")).cloned().unwrap_or(Value::Null),
                        "contextLength": m.get("context_length").cloned().unwrap_or(Value::Null),
                    })
                })
                .collect();
            out.sort_by(|a, b| {
                a.get("id").and_then(Value::as_str).unwrap_or("")
                    .cmp(b.get("id").and_then(Value::as_str).unwrap_or(""))
            });
            out
        }
        "nous-free" => models
            .iter()
            .filter(|m| {
                m.get("pricing").is_none()
                    || m.pointer("/pricing/prompt").and_then(Value::as_str) == Some("0")
            })
            .filter_map(|m| {
                let id = m.get("id").and_then(Value::as_str)?;
                let name = m.get("name").and_then(Value::as_str).unwrap_or(id);
                Some(json!({"id": id, "name": name}))
            })
            .collect(),
        _ => return None,
    })
}

async fn suggested_models(
    State(state): State<Arc<AppState>>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let (Some(url), Some(kind)) = (q.get("url"), q.get("type")) else {
        return err_json(StatusCode::BAD_REQUEST, "Missing url or type");
    };
    if filter_catalog(kind, &[]).is_none() {
        return err_json(StatusCode::BAD_REQUEST, "Unknown filter type");
    }

    let res = state
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await;
    let Ok(res) = res else {
        return Json(json!({ "data": [] })).into_response();
    };
    if !res.status().is_success() {
        return Json(json!({ "data": [] })).into_response();
    }
    let json: Value = res.json().await.unwrap_or(Value::Null);
    let raw = json
        .get("data")
        .or_else(|| json.get("models"))
        .cloned()
        .unwrap_or(json);
    // Object-shaped catalogs ride in as a single-element array.
    let list: Vec<Value> = match raw {
        Value::Array(items) => items,
        Value::Object(_) => vec![raw],
        _ => Vec::new(),
    };
    let data = filter_catalog(kind, &list).unwrap_or_default();
    Json(json!({ "data": data })).into_response()
}

async fn detail_models(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let conn = match get_provider_connection_by_id(&state.db, &id) {
        Ok(Some(conn)) => conn,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch models"),
    };
    let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");

    if ui::is_openai_compatible(provider) {
        let base_url = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("baseUrl"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if base_url.is_empty() {
            return err_json(
                StatusCode::BAD_REQUEST,
                "No base URL configured for OpenAI compatible provider",
            );
        }
        let secret = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let url = format!("{base_url}/models");
        let mut req = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10));
        if !secret.is_empty() {
            req = req.bearer_auth(secret);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    return (
                        status,
                        Json(json!({
                            "error": format!("Failed to fetch models: {}", status.as_u16())
                        })),
                    )
                        .into_response();
                }
                let data = resp.json::<Value>().await.unwrap_or(Value::Null);
                let models = data
                    .get("data")
                    .or_else(|| data.get("models"))
                    .cloned()
                    .unwrap_or_else(|| if data.is_array() { data } else { json!([]) });
                Json(json!({
                    "provider": provider,
                    "connectionId": id,
                    "models": models,
                }))
                .into_response()
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": format!("Failed to fetch models: {e}")
                })),
            )
                .into_response(),
        }
    } else if ui::is_anthropic_compatible(provider) {
        let mut base_url = conn
            .get("providerSpecificData")
            .and_then(|p| p.get("baseUrl"))
            .and_then(Value::as_str)
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .unwrap_or_default();
        if base_url.is_empty() {
            return err_json(
                StatusCode::BAD_REQUEST,
                "No base URL configured for Anthropic compatible provider",
            );
        }
        if base_url.ends_with("/messages") {
            base_url = base_url[..base_url.len() - 9]
                .trim_end_matches('/')
                .to_string();
        }
        let url = format!("{base_url}/models");
        let secret = conn.get("apiKey").and_then(Value::as_str).unwrap_or("");
        let mut req = state
            .http
            .get(&url)
            .timeout(std::time::Duration::from_secs(10));
        if !secret.is_empty() {
            req = req
                .header("x-api-key", secret)
                .header("anthropic-version", "2023-06-01")
                .bearer_auth(secret);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                if !status.is_success() {
                    return (
                        status,
                        Json(json!({
                            "error": format!("Failed to fetch models: {}", status.as_u16())
                        })),
                    )
                        .into_response();
                }
                let data = resp.json::<Value>().await.unwrap_or(Value::Null);
                let models = data
                    .get("data")
                    .or_else(|| data.get("models"))
                    .cloned()
                    .unwrap_or_else(|| if data.is_array() { data } else { json!([]) });
                Json(json!({
                    "provider": provider,
                    "connectionId": id,
                    "models": models,
                }))
                .into_response()
            }
            Err(e) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": format!("Failed to fetch models: {e}")
                })),
            )
                .into_response(),
        }
    } else {
        Json(json!({
            "models": provider_models_core::provider_models(provider),
        }))
        .into_response()
    }
}

/// `providers/[id]/overrides/route.js` validation constants.
const MAX_HEADERS: usize = 20;
const MAX_HEADER_VALUE_LENGTH: usize = 8192;
const BLOCKED_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "connection",
    "transfer-encoding",
    "authorization",
    "cookie",
];

/// RFC 7230 token subset (`HEADER_NAME_RE`).
fn valid_header_name(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `normalizeOverride({headers})` — `Ok(None)` means "clear the override".
fn normalize_override(body: &Value) -> Result<Option<Value>, String> {
    let Some(headers) = body.get("headers").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(map) = headers.as_object() else {
        return Err("headers must be an object".into());
    };
    let entries: Vec<(&String, &Value)> = map
        .iter()
        .filter(|(_, v)| !(v.is_null() || v.as_str() == Some("")))
        .collect();
    if entries.len() > MAX_HEADERS {
        return Err(format!("Too many headers (max {MAX_HEADERS})"));
    }
    // `preserve_order` keeps the caller's order, as `Object.entries` does.
    let mut clean = Map::new();
    for (name, value) in entries {
        if !valid_header_name(name) {
            return Err(format!("Invalid header name: {name}"));
        }
        let Some(text) = value.as_str() else {
            return Err(format!("Invalid value for header {name}"));
        };
        if text.contains('\r') || text.contains('\n') {
            return Err(format!("Invalid value for header {name}"));
        }
        if text.len() > MAX_HEADER_VALUE_LENGTH {
            return Err(format!(
                "Header {name} value too long (max {MAX_HEADER_VALUE_LENGTH})"
            ));
        }
        if BLOCKED_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
            return Err(format!("Header {name} cannot be overridden"));
        }
        clean.insert(name.clone(), Value::String(text.to_string()));
    }
    Ok(if clean.is_empty() {
        None
    } else {
        Some(json!({ "headers": clean }))
    })
}

/// `(chatSettings.providerOverrides || {})[provider]?.headers` — what the
/// executor merges last over the registry headers (`base.js` ~133).
pub fn header_overrides_for(state: &AppState, provider: &str) -> Option<Map<String, Value>> {
    let settings = db_repos::settings::get_settings(&state.db, None).ok()?;
    let canonical = provider_models_core::resolve_provider_alias(provider);
    settings
        .get("providerOverrides")?
        .get(&canonical)?
        .get("headers")?
        .as_object()
        .cloned()
}

/// `GET /api/providers/[id]/overrides` — `id` is a **provider** id (alias
/// allowed), not a connection id. The source keys `settings.providerOverrides`
/// by the canonical registry id and returns the registry's built-in transport
/// headers alongside, so the dashboard can pre-fill what the provider sends.
async fn get_overrides(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let canonical = provider_models_core::resolve_provider_alias(&id);
    let settings = match db_repos::settings::get_settings(&state.db, None) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error getting provider overrides: {e}");
            return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to get overrides");
        }
    };
    let headers = settings
        .get("providerOverrides")
        .and_then(|o| o.get(&canonical))
        .and_then(|o| o.get("headers"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let builtin = provider_registry::provider_config(&canonical)
        .and_then(|c| c.get("headers").cloned())
        .unwrap_or_else(|| json!({}));
    Json(json!({ "headers": headers, "builtinHeaders": builtin })).into_response()
}

/// `PUT /api/providers/[id]/overrides` — body `{ headers }`. An empty payload
/// clears the override.
async fn put_overrides(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let canonical = provider_models_core::resolve_provider_alias(&id);
    let override_value = match normalize_override(&body) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, &e),
    };
    let current = match db_repos::settings::get_settings(&state.db, None) {
        Ok(s) => s,
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save overrides",
            )
        }
    };
    let mut next = current
        .get("providerOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let headers = match &override_value {
        Some(v) => {
            next.insert(canonical, v.clone());
            v.get("headers").cloned().unwrap_or_else(|| json!({}))
        }
        None => {
            next.shift_remove(&canonical);
            json!({})
        }
    };
    match db_repos::settings::update_settings(
        &state.db,
        &json!({ "providerOverrides": Value::Object(next) }),
        None,
    ) {
        Ok(_) => Json(json!({ "headers": headers })).into_response(),
        Err(e) => {
            eprintln!("Error saving provider overrides: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to save overrides",
            )
        }
    }
}

/// `POST /api/providers/[id]/test` — the source returns exactly
/// `{ valid, error, refreshed }` and a 404 only for a missing connection.
///
/// A provider with no `validateUrl` is **not** a success: `testSingleConnection`
/// answers `{ valid: false, error: "Provider test not supported" }` for it, and
/// reporting success would tell the dashboard an untested account works.
async fn test_one(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    match get_provider_connection_by_id(&state.db, &id) {
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to test connection",
            )
        }
        Ok(Some(_)) => {}
    }

    // The probe is shared with `/test-batch`, so both report the same verdict
    // and both refresh an OAuth token first, as `testSingleConnection` does.
    let outcome = probe_connection(&state, &id).await;
    if !outcome.valid
        && outcome.error.as_deref() == Some("Connection not found")
        && outcome.status_code.is_none()
    {
        return err_json(StatusCode::NOT_FOUND, "Connection not found");
    }
    Json(json!({
        "valid": outcome.valid,
        "error": outcome.error,
        "refreshed": outcome.refreshed,
    }))
    .into_response()
}

async fn test_models(State(state): State<Arc<AppState>>, Path(id): Path<String>) -> Response {
    let conn = match get_provider_connection_by_id(&state.db, &id) {
        Ok(Some(c)) => c,
        Ok(None) => return err_json(StatusCode::NOT_FOUND, "Connection not found"),
        Err(_) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to test models"),
    };
    let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
    Json(json!({
        "provider": provider,
        "models": provider_models_core::provider_models(provider),
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn() -> Value {
        json!({
            "id": "c1", "provider": "openai", "authType": "apikey", "name": "Office key",
            "apiKey": "sk-secret", "accessToken": "tok", "refreshToken": "rt", "idToken": "it",
            "providerSpecificData": { "sessionToken": "s", "opendesignControlKey": "k", "baseUrl": "https://x" },
        })
    }

    #[test]
    fn explicit_stt_probe_matches_the_source_cases() {
        let (url, scheme) = explicit_stt_probe("openai", "k").unwrap();
        assert_eq!(url, "https://api.openai.com/v1/models");
        assert_eq!(scheme, "bearer");

        let (url, scheme) = explicit_stt_probe("gemini", "gk").unwrap();
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1/models?key=gk"
        );
        assert_eq!(scheme, "none");

        let (url, scheme) = explicit_stt_probe("deepgram", "dk").unwrap();
        assert_eq!(url, "https://api.deepgram.com/v1/projects");
        assert_eq!(scheme, "token");

        let (url, scheme) = explicit_stt_probe("xiaomi-tokenplan", "xk").unwrap();
        assert_eq!(url, "https://token-plan-sgp.xiaomimimo.com/v1/models");
        assert_eq!(scheme, "bearer");

        // A provider with a registry validateUrl stays outside this path.
        assert!(explicit_stt_probe("groq", "k").is_none());
        assert!(explicit_stt_probe("openrouter", "k").is_none());
        // An empty secret still yields the URL (Gemini's `?key=` being empty is
        // the source's own call — it does not refuse to test).
        assert!(explicit_stt_probe("gemini", "").is_some());
    }

    /// `!!body.providerSpecificData?.[apiKeySubstitute]` is JS truthiness: a
    /// falsy substitute does not satisfy the API-key requirement, so Bedrock with
    /// `profile: ""` (or `false`) is still a 400.
    #[test]
    fn api_key_substitute_follows_js_truthiness() {
        let truthy = |v: Value| db_repos::js_truthy(&v);
        assert!(truthy(json!("my-profile")));
        assert!(!truthy(json!("")));
        assert!(!truthy(json!(0)));
        assert!(!truthy(json!(false)));
        assert!(!truthy(Value::Null));

        // The substitute only counts when the declared field is present and truthy.
        let declared = ui::api_key_optional_with("bedrock");
        assert_eq!(declared.as_deref(), Some("profile"));
        let body = json!({"providerSpecificData": {"profile": ""}});
        let has = declared
            .as_deref()
            .map(|f| {
                body.get("providerSpecificData")
                    .and_then(|p| p.get(f))
                    .map(db_repos::js_truthy)
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        assert!(!has, "empty profile must not satisfy the key requirement");
    }

    #[test]
    fn response_drops_credentials() {
        let out = to_response(&conn());
        assert!(out.get("apiKey").is_none());
        assert!(out.get("accessToken").is_none());
        assert!(out.get("refreshToken").is_none());
        assert!(out.get("idToken").is_none());
    }

    #[test]
    fn non_aws_response_drops_psd_entirely() {
        // A non-AWS provider with no control key returns `safe` untouched: the
        // dashboard gets no `providerSpecificData` at all. (`conn()` carries a
        // control key, so this fixture is built without one.)
        let mut c = conn();
        c["providerSpecificData"] = json!({ "sessionToken": "s", "baseUrl": "https://x" });
        let out = to_response(&c);
        assert!(out.get("providerSpecificData").is_none());
    }

    #[test]
    fn aws_response_keeps_psd_but_not_the_control_key() {
        let mut c = conn();
        c["provider"] = json!("bedrock");
        let out = to_response(&c);
        let psd = out["providerSpecificData"].as_object().unwrap();
        // `sessionToken` / `opendesignControlKey` are destructured out of the
        // source object, so neither comes back — the other PSD fields do.
        assert!(!psd.contains_key("sessionToken"));
        assert!(!psd.contains_key("opendesignControlKey"));
        assert_eq!(psd["baseUrl"], json!("https://x"));
    }

    #[test]
    fn a_control_key_forces_the_psd_through_without_it() {
        let mut c = conn();
        c["providerSpecificData"] = json!({ "opendesignControlKey": "k", "baseUrl": "https://x" });
        let out = to_response(&c);
        let psd = out["providerSpecificData"].as_object().unwrap();
        assert!(!psd.contains_key("opendesignControlKey"));
        assert_eq!(psd["baseUrl"], json!("https://x"));
    }

    #[test]
    fn sanitize_keeps_only_safe_fields() {
        let out = sanitize(&conn());
        assert!(out.get("apiKey").is_none());
        assert_eq!(out["id"], json!("c1"));
        let psd = out["providerSpecificData"].as_object().unwrap();
        assert!(psd.contains_key("baseUrl"));
        assert!(!psd.contains_key("sessionToken"));
    }

    #[test]
    fn mask_name_hides_long_tokens() {
        let long = Value::String(format!("user{}", "a".repeat(40)));
        assert_eq!(mask_name(&long), json!("useraaaa***"));
        assert_eq!(mask_name(&json!("short name")), json!("short name"));
        let spaced = Value::String("a fairly long name with spaces ok".into());
        assert_eq!(mask_name(&spaced), spaced);
    }

    #[test]
    fn proxy_config_requires_url_when_enabled() {
        let body = json!({ "connectionProxyEnabled": true });
        let cfg = normalize_proxy_config(&body, false);
        assert!(cfg.error.is_some());
        let body = json!({ "connectionProxyEnabled": false, "connectionProxyUrl": " http://p " });
        let cfg = normalize_proxy_config(&body, false);
        assert_eq!(cfg.url, "http://p");
        assert!(cfg.error.is_none());
    }

    #[test]
    fn provider_validation_accepts_the_source_set() {
        assert!(valid_provider("openai"));
        assert!(valid_provider("ollama"));
        assert!(valid_provider("openai-compatible-chat-abc"));
        assert!(!valid_provider("not-a-provider"));
    }

    #[test]
    fn usage_eligibility_matches_the_six_rules() {
        let oauth = json!({ "provider": "codex", "authType": "oauth" });
        assert!(is_usage_eligible(&oauth));
        let apikey_unsupported = json!({ "provider": "openai", "authType": "apikey" });
        assert!(!is_usage_eligible(&apikey_unsupported));
        let apikey_supported = json!({ "provider": "deepseek", "authType": "apikey" });
        assert!(is_usage_eligible(&apikey_supported));
        let lease = json!({
            "provider": "minimax-code", "authType": "apikey",
            "providerSpecificData": { "leaseId": "L1" }
        });
        assert!(is_usage_eligible(&lease));
    }

    #[test]
    fn suggested_filters_keep_only_their_catalogue() {
        let models = vec![
            json!({"id":"a","name":"A","pricing":{"prompt":"0","completion":"0"},"context_length":300000}),
            json!({"id":"b","name":"B","pricing":{"prompt":"1","completion":"1"},"context_length":300000}),
            json!({"id":"c","name":"C","pricing":{"prompt":"0","completion":"0"},"context_length":1000}),
        ];
        let out = filter_catalog("openrouter-free", &models).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["id"], "a");

        let out = filter_catalog(
            "opencode-free",
            &[
                json!({"id":"x-free"}),
                json!({"id":"big-pickle"}),
                json!({"id":"deepseek-v4-flash-free"}),
                json!({"id":"plain"}),
            ],
        )
        .unwrap();
        let ids: Vec<&str> = out.iter().filter_map(|m| m["id"].as_str()).collect();
        assert_eq!(ids, vec!["x-free", "big-pickle"]);

        assert!(filter_catalog("nope", &[]).is_none());
    }

    #[test]
    fn minimax_catalog_reads_the_nested_model_map() {
        let env = json!({
            "providers": [{
                "providerId": "minimax",
                "config": {"models": {
                    "m1": {"name": "M1", "limit": {"context": 200000}},
                    "m2": {"name": "M2", "limit": {"context": 100}},
                }},
            }]
        });
        let out = filter_catalog("minimax-code", &[env]).unwrap();
        assert_eq!(out[0]["id"], "m1");
        assert_eq!(out[1]["id"], "m2");
    }

    #[test]
    fn auth_group_prefers_the_connection_but_falls_back_to_the_registry() {
        // An oauth connection on a free-tier provider is grouped as "free".
        let conn = json!({"authType": "oauth"});
        assert_eq!(auth_group("openrouter", Some(&conn)), "free");
        // With no connection the registry decides: a listed API-key provider.
        assert_eq!(auth_group("anthropic", None), "apikey");
        // A provider in neither list falls back to "oauth", as in the source.
        assert_eq!(auth_group("some-unlisted-provider", None), "oauth");
        // A compatible provider id is grouped by the last fallback.
        assert_eq!(auth_group("openai-compatible-chat-x", None), "oauth");
    }
}
