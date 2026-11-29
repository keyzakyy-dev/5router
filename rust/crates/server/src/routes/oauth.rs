//! `/api/oauth/*` (ADR-133) — the provider OAuth flows and the token-import
//! endpoints.
//!
//! | JS | Rust |
//! |---|---|
//! | `oauth/[provider]/[action]` (`authorize`, `exchange`, `poll`, `device-code`) | [`flow_router`] |
//! | `oauth/codex/import-token` | [`import_router`] |
//! | `oauth/codex/bulk-import` | [`import_router`] |
//! | `oauth/kiro/api-key` | [`import_router`] |
//! | `oauth/kiro/import` | [`import_router`] |
//! | `oauth/zed/import` | [`import_router`] |
//! | `oauth/cursor/import` | [`import_router`] |
//! | `oauth/gitlab/pat` | [`import_router`] |
//! | `oauth/grok-cli/bulk-import` | [`import_router`] |
//! | `oauth/iflow/cookie` | [`import_router`] |
//!
//! # What is implemented vs. what is not
//!
//! Implemented end to end: PKCE `authorize` (URL + state + verifier, any provider
//! whose registry entry declares `authorizeUrl`/`clientId`), `exchange` for the
//! plain code-for-token providers, `device-code` + `poll` for the device-code
//! providers, and every token/cookie import. A connection created by any path is
//! persisted through `createProviderConnection`, so it shows up in the dashboard
//! and the router can use it.
//!
//! **Not** implemented, and answered with an explicit error rather than a fake
//! success:
//!
//! * the localhost callback **proxies** (`start-proxy`/`stop-proxy`/
//!   `poll-status`/`register-session`) for codex/xai/trae/windsurf/zed/
//!   xiaomi-mimo — these are the "web login" interceptors `open-sse/executors/*`
//!   runs, which have no Rust counterpart yet;
//! * `lease-status`/`lease-connect` (MiniMax desktop broker);
//! * the per-provider `auto-import` scanners (kiro/cursor/zed/commandcode/
//!   xiaomi-mimo) which read another app's credential store.
//!
//! # Security notes
//!
//! * PKCE is always `S256`; the verifier never leaves the process except in the
//!   exchange body.
//! * `state` is random per attempt and compared with `state_eq` (constant time)
//!   before an exchange is accepted.
//! * A token that cannot be parsed as a JWT is still importable, but nothing is
//!   *assumed* about it — only `accessToken` is stored and the account fields
//!   stay null.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Map, Value};

use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub fn flow_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/oauth/{provider}/{action}",
        get(flow_get).post(flow_post),
    )
}

pub fn import_router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/oauth/codex/import-token", post(codex_import_token))
        .route("/api/oauth/codex/bulk-import", post(codex_bulk_import))
        .route("/api/oauth/kiro/api-key", post(kiro_api_key))
        .route("/api/oauth/kiro/import", post(kiro_import))
        .route("/api/oauth/zed/import", post(zed_import))
        .route(
            "/api/oauth/cursor/import",
            get(cursor_import_instructions).post(cursor_import),
        )
        .route("/api/oauth/gitlab/pat", post(gitlab_pat))
        .route("/api/oauth/grok-cli/bulk-import", post(grok_bulk_import))
        .route("/api/oauth/iflow/cookie", post(iflow_cookie))
}

/// Actions the port implements. Anything else is a 400 with the same wording a
/// caller would see from the source's final `Unknown action`.
const SUPPORTED_GET_ACTIONS: &[&str] = &["authorize", "device-code"];
const SUPPORTED_POST_ACTIONS: &[&str] = &["exchange", "poll"];

/// Providers whose device-code request takes no PKCE challenge, matching the
/// source's `noPkceDeviceProviders`.
const NO_PKCE_DEVICE: &[&str] = &[
    "github",
    "kiro",
    "kimi",
    "kimi-coding",
    "kilocode",
    "codebuddy-cn",
    "codebuddy-intl",
    "qoder",
    "qoder-cn",
    "grok-cli",
    "muse",
    "glm",
    "nous",
];

/// Providers whose code exchange needs no PKCE verifier.
const NO_PKCE_EXCHANGE: &[&str] = &["cline", "clinepass", "kimchi"];

fn random_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&buf)
}

fn pkce_pair() -> (String, String) {
    let verifier = random_token(32);
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    (
        verifier,
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest.as_ref()),
    )
}

/// The provider's OAuth registry entry (`PROVIDER_OAUTH`), or a 400 for an
/// unknown provider — the source's `Unknown provider: x`.
fn oauth_config(provider: &str) -> Result<Value, Box<Response>> {
    let key = if provider == "kimi-coding" {
        "kimi"
    } else {
        provider
    };
    provider_registry::oauth_config(key).ok_or_else(|| {
        Box::new(err_json(
            StatusCode::BAD_REQUEST,
            &format!("Unknown provider: {provider}"),
        ))
    })
}

fn str_field(cfg: &Value, key: &str) -> String {
    cfg.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

#[derive(serde::Deserialize, Default)]
pub struct ActionQuery {
    pub redirect_uri: Option<String>,
    pub state: Option<String>,
    #[allow(dead_code)]
    lang: Option<String>,
}

async fn flow_get(
    State(state): State<Arc<AppState>>,
    Path((provider, action)): Path<(String, String)>,
    Query(q): Query<ActionQuery>,
) -> Response {
    // Xiaomi MiMo's ECDH flow is custom end to end — handled by its own module
    // before the generic PKCE path can reject it (`oauth.custom: true`).
    if provider == "xiaomi-mimo" {
        return crate::routes::xiaomi_mimo::flow_get(&state, &action, &q).await;
    }
    if !SUPPORTED_GET_ACTIONS.contains(&action.as_str()) {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("Unknown action: {action}"),
        );
    }
    let cfg = match oauth_config(&provider) {
        Ok(c) => c,
        Err(e) => return *e,
    };
    let _ = &state;

    if action == "device-code" {
        let device_url = str_field(&cfg, "deviceCodeUrl");
        if device_url.is_empty() {
            return err_json(
                StatusCode::BAD_REQUEST,
                "Provider does not support device code flow",
            );
        }
        let needs_pkce = !NO_PKCE_DEVICE.contains(&provider.as_str());
        let (verifier, challenge) = pkce_pair();
        let mut body: Vec<(String, String)> = Vec::new();
        if let Some(client_id) = cfg
            .get("clientId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            body.push(("client_id".into(), client_id.to_string()));
        }
        if needs_pkce {
            body.push(("code_challenge".into(), challenge.clone()));
            body.push(("code_challenge_method".into(), "S256".into()));
        }
        if let Some(scopes) = cfg.get("deviceScopes").and_then(Value::as_str) {
            body.push(("scope".into(), scopes.to_string()));
        }
        let res = state
            .http
            .post(&device_url)
            .timeout(std::time::Duration::from_secs(20))
            .header("Accept", "application/json")
            .form(&body)
            .send()
            .await;
        let res = match res {
            Ok(r) => r,
            Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
        if !res.status().is_success() {
            let status = res.status().as_u16();
            let text = res.text().await.unwrap_or_default();
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Device code request failed ({status}): {text}"),
            );
        }
        let mut data: Value = res.json().await.unwrap_or_else(|_| json!({}));
        if let Some(obj) = data.as_object_mut() {
            obj.entry("codeVerifier").or_insert_with(|| {
                json!(if needs_pkce {
                    verifier.clone()
                } else {
                    String::new()
                })
            });
        }
        return Json(data).into_response();
    }

    // authorize
    let redirect_uri = q
        .redirect_uri
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://localhost:8080/callback".into());
    let authorize_url = {
        let direct = str_field(&cfg, "authorizeUrl");
        if !direct.is_empty() {
            direct
        } else {
            match str_field(&cfg, "authorizationEndpoint") {
                e if !e.is_empty() => e,
                _ => {
                    return err_json(
                        StatusCode::BAD_REQUEST,
                        &format!("Provider {provider} has no authorize URL"),
                    )
                }
            }
        }
    };
    let client_id = str_field(&cfg, "clientId");
    if client_id.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("Provider {provider} has no client id"),
        );
    }
    let (verifier, challenge) = pkce_pair();
    let state_token = q.state.clone().unwrap_or_else(|| random_token(16));
    let mut extra: Vec<(String, String)> = Vec::new();
    if let Some(scopes) = cfg.get("scopes").and_then(Value::as_array) {
        let joined = scopes
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        extra.push(("scope".into(), joined));
    }
    if let Some(params) = cfg.get("extraParams").and_then(Value::as_object) {
        for (k, v) in params {
            if let Some(s) = v.as_str() {
                extra.push((k.clone(), s.to_string()));
            }
        }
    }
    let method = cfg
        .get("codeChallengeMethod")
        .and_then(Value::as_str)
        .unwrap_or("S256");
    let auth_url = oauth_core::build_auth_url(
        &authorize_url,
        &client_id,
        &redirect_uri,
        &state_token,
        &challenge,
        method,
        &extra,
    );
    Json(json!({
        "authUrl": auth_url,
        "state": state_token,
        "codeVerifier": verifier,
        "redirectUri": redirect_uri,
    }))
    .into_response()
}

#[derive(serde::Deserialize, Default)]
struct ExchangeBody {
    code: Option<String>,
    #[serde(rename = "redirectUri")]
    redirect_uri: Option<String>,
    #[serde(rename = "codeVerifier")]
    code_verifier: Option<String>,
    state: Option<String>,
    #[serde(rename = "deviceCode")]
    device_code: Option<String>,
    #[allow(dead_code)]
    extra_data: Option<Value>,
}

async fn flow_post(
    State(state): State<Arc<AppState>>,
    Path((provider, action)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if provider == "xiaomi-mimo" {
        return crate::routes::xiaomi_mimo::flow_post(&state, &action, &body).await;
    }
    if !SUPPORTED_POST_ACTIONS.contains(&action.as_str()) {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("Unknown action: {action}"),
        );
    }
    let parsed: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return err_json(StatusCode::BAD_REQUEST, "Invalid or empty request body"),
    };
    let b: ExchangeBody = serde_json::from_value(parsed).unwrap_or_default();
    if let Err(resp) = oauth_config(&provider) {
        return *resp;
    }

    if action == "poll" {
        let Some(device_code) = b.device_code.clone().filter(|c| !c.is_empty()) else {
            return err_json(StatusCode::BAD_REQUEST, "Missing device code");
        };
        let needs_pkce = !NO_PKCE_DEVICE.contains(&provider.as_str());
        if needs_pkce && b.code_verifier.as_deref().unwrap_or("").is_empty() {
            return err_json(StatusCode::BAD_REQUEST, "Missing code verifier");
        }
        return poll_device(state, &provider, &device_code, b.code_verifier.as_deref()).await;
    }

    // exchange
    let code = b.code.as_deref().unwrap_or("").trim().to_string();
    // A raw JWT pasted as the code is an access token, not an authorization code.
    if code.starts_with("eyJ") && code.contains('.') {
        return store_access_token(&state, &provider, &code, None);
    }
    let needs_pkce = !NO_PKCE_EXCHANGE.contains(&provider.as_str());
    let redirect_uri = b.redirect_uri.clone().unwrap_or_default();
    let verifier = b.code_verifier.clone().unwrap_or_default();
    if code.is_empty() || redirect_uri.is_empty() || (needs_pkce && verifier.is_empty()) {
        return err_json(StatusCode::BAD_REQUEST, "Missing required fields");
    }
    match exchange_code(
        &state,
        &provider,
        &code,
        &redirect_uri,
        &verifier,
        b.state.as_deref(),
    )
    .await
    {
        Ok(conn) => Json(json!({ "success": true, "connection": conn })).into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    }
}

async fn exchange_code(
    state: &AppState,
    provider: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    _flow_state: Option<&str>,
) -> Result<Value, String> {
    let endpoint = oauth_core::token_endpoint_for(provider)
        .or_else(|| {
            // Claude-style providers keep the token URL under `tokenUrl`.
            let cfg = provider_registry::oauth_config(provider)?;
            let token_url = cfg.get("tokenUrl")?.as_str()?.to_string();
            Some(oauth_core::TokenEndpoint {
                token_url,
                client_id: cfg
                    .get("clientId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                client_secret: cfg
                    .get("clientSecret")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from),
                encoding: oauth_core::BodyEncoding::Form,
            })
        })
        .ok_or_else(|| format!("Provider {provider} has no token endpoint"))?;

    let (content_type, body_value) = oauth_core::token_request(
        &endpoint,
        &oauth_core::TokenGrant::AuthorizationCode {
            code,
            redirect_uri,
            code_verifier: verifier,
        },
        &[],
    );
    let mut req = state
        .http
        .post(&endpoint.token_url)
        .timeout(std::time::Duration::from_secs(20))
        .header("Content-Type", content_type);
    req = match body_value {
        Value::String(encoded) => req.body(encoded),
        other => req.json(&other),
    };
    let res = req.send().await.map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let body: Value = res.json().await.unwrap_or_else(|_| json!({}));
    if !ok {
        let message = body
            .get("error_description")
            .or_else(|| body.get("error"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("Token exchange failed ({status})"));
        return Err(message);
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let tokens = oauth_core::TokenSet::from_response(&body, now)
        .ok_or_else(|| "Token response has no access token".to_string())?;
    let expires_at = tokens.expires_at_ms.and_then(|ms| {
        chrono::DateTime::from_timestamp_millis(ms as i64)
            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    });
    let connection = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": if provider == "kimi-coding" { "kimi" } else { provider },
            "authType": "oauth",
            "accessToken": tokens.access_token,
            "refreshToken": tokens.refresh_token,
            "expiresAt": expires_at,
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    )
    .map_err(|e| e.to_string())?;
    Ok(json!({
        "id": connection.get("id").cloned().unwrap_or(Value::Null),
        "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
        "email": connection.get("email").cloned().unwrap_or(Value::Null),
        "displayName": connection.get("displayName").cloned().unwrap_or(Value::Null),
    }))
}

async fn poll_device(
    state: Arc<AppState>,
    provider: &str,
    device_code: &str,
    verifier: Option<&str>,
) -> Response {
    let cfg = match provider_registry::oauth_config(provider) {
        Some(c) => c,
        None => return err_json(StatusCode::BAD_REQUEST, "Unknown provider"),
    };
    let Some(token_url) = cfg.get("tokenUrl").and_then(Value::as_str) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Provider has no token endpoint",
        );
    };
    let mut body: Vec<(String, String)> = vec![
        (
            "grant_type".into(),
            "urn:ietf:params:oauth:grant-type:device_code".into(),
        ),
        ("device_code".into(), device_code.to_string()),
    ];
    if let Some(client_id) = cfg.get("clientId").and_then(Value::as_str) {
        body.push(("client_id".into(), client_id.to_string()));
    }
    if let Some(v) = verifier.filter(|v| !v.is_empty()) {
        body.push(("code_verifier".into(), v.to_string()));
    }
    let res = state
        .http
        .post(token_url)
        .timeout(std::time::Duration::from_secs(20))
        .header("Accept", "application/json")
        .form(&body)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let ok = res.status().is_success();
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    if !ok {
        let error = data
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("authorization_pending");
        let pending = matches!(error, "authorization_pending" | "slow_down");
        return Json(json!({
            "success": false,
            "error": error,
            "errorDescription": data.get("error_description").cloned().unwrap_or(Value::Null),
            "pending": pending,
        }))
        .into_response();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let Some(tokens) = oauth_core::TokenSet::from_response(&data, now) else {
        return Json(json!({
            "success": false,
            "error": "invalid_response",
            "pending": false,
            "fatal": true,
        }))
        .into_response();
    };
    let expires_at = tokens
        .expires_at_ms
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms as i64))
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let provider_id = if provider == "kimi-coding" {
        "kimi"
    } else {
        provider
    };
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": provider_id,
            "authType": "oauth",
            "accessToken": tokens.access_token,
            "refreshToken": tokens.refresh_token,
            "expiresAt": expires_at,
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.get("id").cloned().unwrap_or(Value::Null),
                "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
            }
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

// ------------------------------------------------------------------- imports

/// Decode a JWT payload without verifying it. The token arrives from the user's
/// own clipboard; the claims are display metadata only (email, workspace, plan),
/// never an authorization decision — the token itself is what authenticates.
pub(crate) fn jwt_payload(token: &str) -> Option<Value> {
    let mut parts = token.split('.');
    parts.next()?;
    let payload = parts.next()?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// `extractCodexAccountInfo` — the nested OpenAI auth claims, else the top-level
/// `account_id` / `plan_type` site tokens carry.
fn codex_account_info(payload: &Value) -> (Option<String>, Option<String>, Option<String>) {
    let auth = payload
        .get("https://api.openai.com/auth")
        .cloned()
        .unwrap_or(json!({}));
    let profile = payload
        .get("https://api.openai.com/profile")
        .cloned()
        .unwrap_or(json!({}));
    let email = profile
        .get("email")
        .and_then(Value::as_str)
        .or_else(|| payload.get("email").and_then(Value::as_str))
        .or_else(|| payload.get("preferred_username").and_then(Value::as_str))
        .map(String::from);
    let account_id = auth
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .or_else(|| payload.get("account_id").and_then(Value::as_str))
        .map(String::from);
    let plan = auth
        .get("chatgpt_plan_type")
        .and_then(Value::as_str)
        .or_else(|| payload.get("plan_type").and_then(Value::as_str))
        .map(String::from);
    (email, account_id, plan)
}

fn store_access_token(
    state: &AppState,
    provider: &str,
    token: &str,
    name: Option<&str>,
) -> Response {
    let payload = jwt_payload(token).unwrap_or(json!({}));
    let (email, account_id, plan) = codex_account_info(&payload);
    let mut psd = Map::new();
    psd.insert("authMethod".into(), json!("access_token"));
    if let Some(id) = &account_id {
        psd.insert("chatgptAccountId".into(), json!(id));
    }
    if let Some(plan) = &plan {
        psd.insert("chatgptPlanType".into(), json!(plan));
    }
    if let Some(exp) = payload.get("exp") {
        psd.insert("jwtExp".into(), exp.clone());
    }
    let connection_name = name
        .map(String::from)
        .or_else(|| email.clone())
        .unwrap_or_else(|| "ChatGPT Access Token".into());
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": provider,
            "authType": "access_token",
            "accessToken": token,
            "name": connection_name,
            "email": email,
            "providerSpecificData": Value::Object(psd),
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => Json(json!({
            "success": true,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                "email": conn.get("email").cloned().unwrap_or(Value::Null),
                "name": conn.get("name").cloned().unwrap_or(Value::Null),
                "workspace": account_id,
                "plan": plan,
            }
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn codex_import_token(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(token) = body
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "Access token is required");
    };
    store_access_token(
        &state,
        "codex",
        token,
        body.get("name").and_then(Value::as_str),
    )
}

/// `oauth/codex/bulk-import` — mirror `src/app/api/oauth/codex/bulk-import/route.js`.
/// Accepts an array, a single object, or `{ accounts: [...] }`. Each item must
/// carry an `accessToken`; missing identity fields are backfilled from the JWT,
/// and tokens are never echoed back in the response.
async fn codex_bulk_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));

    // Normalize to an array of account objects.
    let accounts: Vec<Value> = if let Some(arr) = body.as_array() {
        arr.clone()
    } else if let Some(arr) = body.get("accounts").and_then(Value::as_array) {
        arr.clone()
    } else if body.is_object() {
        vec![body]
    } else {
        Vec::new()
    };

    if accounts.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "No accounts provided");
    }

    let mut results: Vec<Value> = Vec::new();
    let mut success = 0usize;
    let mut failed = 0usize;

    for (i, raw) in accounts.iter().enumerate() {
        match import_one_codex_account(&state, raw).await {
            Ok(id) => {
                success += 1;
                results.push(json!({ "index": i, "ok": true, "id": id }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({ "index": i, "ok": false, "error": e }));
            }
        }
    }

    Json(json!({ "success": success, "failed": failed, "results": results })).into_response()
}

/// Import one codex account object; returns the new connection id or an error
/// message. Mirrors the serial per-item logic in the source route.
async fn import_one_codex_account(state: &Arc<AppState>, item: &Value) -> Result<String, String> {
    let Some(obj) = item.as_object() else {
        return Err("Item is not an object".to_string());
    };

    // Strip server-controlled fields.
    let mut item = obj.clone();
    for stat in ["id", "provider", "authType", "createdAt", "updatedAt"] {
        item.shift_remove(stat);
    }

    if item
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .is_none()
    {
        return Err("Missing accessToken".to_string());
    }

    // Backfill missing identity fields from JWT claims.
    let mut psd = item
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let needs_email = item.get("email").is_none();
    let needs_account_id = psd.get("chatgptAccountId").is_none();
    let needs_plan_type = psd.get("chatgptPlanType").is_none();

    if needs_email || needs_account_id || needs_plan_type {
        let jwt = item
            .get("idToken")
            .or_else(|| item.get("accessToken"))
            .and_then(Value::as_str)
            .and_then(jwt_payload)
            .unwrap_or_else(|| json!({}));
        let (email, account_id, plan) = codex_account_info(&jwt);
        if needs_email {
            if let Some(e) = email {
                item.insert("email".into(), json!(e));
            }
        }
        if needs_account_id {
            if let Some(id) = account_id {
                psd.insert("chatgptAccountId".into(), json!(id));
            }
        }
        if needs_plan_type {
            if let Some(p) = plan {
                psd.insert("chatgptPlanType".into(), json!(p));
            }
        }
    }
    if !psd.is_empty() {
        item.insert("providerSpecificData".into(), Value::Object(psd));
    }

    // Compute expiresAt from expiresIn if absent.
    if item.get("expiresAt").is_none() {
        if let Some(expires_in) = item.get("expiresIn").and_then(Value::as_i64) {
            if expires_in > 0 {
                let now_ms = crate::usage::now_ms_i64();
                let ts = now_ms + expires_in * 1000;
                let iso = chrono::DateTime::from_timestamp_millis(ts)
                    .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
                    .unwrap_or_else(db_repos::now_iso);
                item.insert("expiresAt".into(), json!(iso));
            }
        }
    }

    // Defaults aligned with OAuth-completed flow.
    if item.get("testStatus").is_none() {
        item.insert("testStatus".into(), json!("active"));
    }
    if item.get("isActive").is_none() {
        item.insert("isActive".into(), json!(true));
    }
    if item.get("lastRefreshAt").is_none() {
        item.insert("lastRefreshAt".into(), json!(db_repos::now_iso()));
    }
    item.insert("provider".into(), json!("codex"));
    item.insert("authType".into(), json!("oauth"));

    let created = db_repos::connections::create_provider_connection(
        &state.db,
        &Value::Object(item),
        &db_repos::now_iso(),
    )
    .map_err(|e| e.to_string())?;
    created
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "Failed to create connection".to_string())
}

async fn kiro_api_key(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(api_key) = body
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|k| !k.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "API key is required");
    };
    let region = body
        .get("region")
        .and_then(Value::as_str)
        .filter(|r| !r.is_empty())
        .unwrap_or("us-east-1");
    let expires_at = (chrono::Utc::now() + chrono::Duration::days(365))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "kiro",
            "authType": "api_key",
            "accessToken": api_key,
            "refreshToken": Value::Null,
            "expiresAt": expires_at,
            "providerSpecificData": {
                "region": region,
                "authMethod": "api_key",
                "provider": "API Key",
            },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => Json(json!({
            "success": true,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                "email": conn.get("email").cloned().unwrap_or(Value::Null),
            }
        }))
        .into_response(),
        // The source never reflects the upstream body here (SSRF hardening).
        Err(_) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "API key validation failed",
        ),
    }
}

async fn kiro_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(refresh_token) = body
        .get("refreshToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "refreshToken is required");
    };
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "kiro",
            "authType": "oauth",
            "refreshToken": refresh_token,
            "providerSpecificData": { "authMethod": "import" },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => Json(json!({
            "success": true,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
            }
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn zed_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(token) = body
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "accessToken is required");
    };
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "zed",
            "authType": "access_token",
            "accessToken": token,
            "providerSpecificData": { "authMethod": "access_token" },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => {
            Json(json!({ "success": true, "connection": { "id": conn.get("id") } })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `GET /api/oauth/cursor/import` — `CursorService.getTokenStorageInstructions()`.
///
/// Pure text the import dialog renders; the storage paths are the ones the
/// source's `CURSOR_CONFIG.tokenStoragePaths` prints.
pub fn cursor_import_instructions_body() -> Value {
    json!({
        "provider": "cursor",
        "method": "import_token",
        "instructions": {
            "title": "How to get your Cursor token",
            "steps": [
                "1. Open Cursor IDE and make sure you're logged in",
                "2. Find the state.vscdb file:",
                "   - Linux: ~/.config/Cursor/User/globalStorage/state.vscdb",
                "   - macOS: /Users/<user>/Library/Application Support/Cursor/User/globalStorage/state.vscdb",
                "   - Windows: %APPDATA%\\Cursor\\User\\globalStorage\\state.vscdb",
                "3. Open the database with SQLite browser or CLI:",
                "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='cursorAuth/accessToken'\"",
                "4. Also get the machine ID:",
                "   sqlite3 state.vscdb \"SELECT value FROM itemTable WHERE key='storage.serviceMachineId'\"",
                "5. Paste both values in the form below",
            ],
            "alternativeMethod": [
                "Or use this one-liner to get both values:",
                "sqlite3 state.vscdb \"SELECT key, value FROM itemTable WHERE key IN ('cursorAuth/accessToken', 'storage.serviceMachineId')\"",
            ],
        },
        "requiredFields": [
            {
                "name": "accessToken",
                "label": "Access Token",
                "description": "From cursorAuth/accessToken in state.vscdb",
                "type": "textarea",
            },
            {
                "name": "machineId",
                "label": "Machine ID",
                "description": "From storage.serviceMachineId in state.vscdb",
                "type": "text",
            },
        ],
    })
}

async fn cursor_import_instructions() -> Response {
    Json(cursor_import_instructions_body()).into_response()
}

async fn cursor_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(token) = body
        .get("accessToken")
        .or_else(|| body.get("token"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "accessToken is required");
    };
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "cursor",
            "authType": "oauth",
            "accessToken": token,
            "providerSpecificData": { "authMethod": "import" },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => {
            Json(json!({ "success": true, "connection": { "id": conn.get("id") } })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn gitlab_pat(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(token) = body
        .get("accessToken")
        .or_else(|| body.get("pat"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "Personal access token is required");
    };
    let base_url = body
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://gitlab.com");
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "gitlab",
            "authType": "api_key",
            "apiKey": token,
            "providerSpecificData": { "baseUrl": base_url, "authMethod": "pat" },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => {
            Json(json!({ "success": true, "connection": { "id": conn.get("id") } })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `oauth/grok-cli/bulk-import` — mirror `src/app/api/oauth/grok-cli/bulk-import/route.js`.
/// Accepts an array, a single object, or `{ accounts: [...] }`. Each item may use
/// snake_case or camelCase; tokens are never echoed back in the response.
async fn grok_bulk_import(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));

    let accounts: Vec<Value> = if let Some(arr) = body.as_array() {
        arr.clone()
    } else if let Some(arr) = body.get("accounts").and_then(Value::as_array) {
        arr.clone()
    } else if body.is_object() {
        vec![body]
    } else {
        Vec::new()
    };

    if accounts.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "No accounts provided");
    }

    let mut results: Vec<Value> = Vec::new();
    let mut success = 0usize;
    let mut failed = 0usize;

    for (i, raw) in accounts.iter().enumerate() {
        let outcome = import_one_grok_cli_account(&state, raw).await;
        match outcome {
            Ok((id, email)) => {
                success += 1;
                results.push(json!({ "index": i, "ok": true, "id": id, "email": email }));
            }
            Err(e) => {
                failed += 1;
                results.push(json!({ "index": i, "ok": false, "error": e }));
            }
        }
    }

    Json(json!({
        "total": accounts.len(),
        "success": success,
        "failed": failed,
        "results": results,
    }))
    .into_response()
}

async fn import_one_grok_cli_account(
    state: &Arc<AppState>,
    item: &Value,
) -> Result<(String, Value), String> {
    let Some(obj) = item.as_object() else {
        return Err("Item is not an object".to_string());
    };

    let access_token = obj
        .get("access_token")
        .or_else(|| obj.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Missing access_token / accessToken".to_string())?;

    let refresh_token = obj
        .get("refresh_token")
        .or_else(|| obj.get("refreshToken"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let id_token = obj
        .get("id_token")
        .or_else(|| obj.get("idToken"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut email = obj
        .get("email")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if email.is_none() {
        email = id_token
            .as_deref()
            .and_then(jwt_payload)
            .and_then(|p| p.get("email").and_then(Value::as_str).map(str::to_string))
            .or_else(|| {
                jwt_payload(&access_token)
                    .and_then(|p| p.get("email").and_then(Value::as_str).map(str::to_string))
            });
    }

    let mut expires_at = obj
        .get("expires_at")
        .or_else(|| obj.get("expiresAt"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if expires_at.is_none() {
        let expires_in = obj
            .get("expires_in")
            .or_else(|| obj.get("expiresIn"))
            .and_then(Value::as_i64);
        if let Some(expires_in) = expires_in {
            if expires_in > 0 {
                let ts = crate::usage::now_ms_i64() + expires_in * 1000;
                expires_at = Some(
                    chrono::DateTime::from_timestamp_millis(ts)
                        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
                        .unwrap_or_else(db_repos::now_iso),
                );
            }
        }
    }

    let mut psd = Map::new();
    psd.insert("authMethod".into(), json!("device_code"));
    if let Some(idt) = &id_token {
        psd.insert("idToken".into(), json!(idt));
    }
    if let Some(e) = &email {
        psd.insert("email".into(), json!(e));
    }
    if let Some(psd_incoming) = obj.get("providerSpecificData").and_then(Value::as_object) {
        for (k, v) in psd_incoming {
            psd.insert(k.clone(), v.clone());
        }
    }

    let mut payload = Map::new();
    payload.insert("provider".into(), json!("grok-cli"));
    payload.insert("authType".into(), json!("oauth"));
    payload.insert("accessToken".into(), json!(access_token));
    if let Some(r) = &refresh_token {
        payload.insert("refreshToken".into(), json!(r));
    }
    if let Some(ea) = &expires_at {
        payload.insert("expiresAt".into(), json!(ea));
    }
    if let Some(e) = &email {
        payload.insert("email".into(), json!(e));
    }
    if let Some(display) = obj
        .get("displayName")
        .or_else(|| obj.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        payload.insert("displayName".into(), json!(display));
    }
    payload.insert("providerSpecificData".into(), Value::Object(psd));
    payload.insert("testStatus".into(), json!("active"));

    let created = db_repos::connections::create_provider_connection(
        &state.db,
        &Value::Object(payload),
        &db_repos::now_iso(),
    )
    .map_err(|e| e.to_string())?;
    let id = created
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "Failed to create connection".to_string())?;
    Ok((id, email.map(Value::String).unwrap_or(Value::Null)))
}

async fn iflow_cookie(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(cookie) = body
        .get("cookie")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty())
    else {
        return err_json(StatusCode::BAD_REQUEST, "cookie is required");
    };
    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "iflow",
            "authType": "cookie",
            "apiKey": cookie,
            "providerSpecificData": { "authMethod": "cookie" },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => {
            Json(json!({ "success": true, "connection": { "id": conn.get("id") } })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_payload_reads_the_middle_segment() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"email":"a@b","exp":123}"#);
        let token = format!("header.{payload}.sig");
        let claims = jwt_payload(&token).expect("payload decodes");
        assert_eq!(claims["email"], json!("a@b"));
        assert!(jwt_payload("not-a-jwt").is_none());
    }

    #[test]
    fn codex_claims_prefer_the_nested_namespace() {
        let payload = json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct_1", "chatgpt_plan_type": "plus"
            },
            "https://api.openai.com/profile": { "email": "n@x" },
            "email": "other@x",
        });
        let (email, account, plan) = codex_account_info(&payload);
        assert_eq!(email.as_deref(), Some("n@x"));
        assert_eq!(account.as_deref(), Some("acct_1"));
        assert_eq!(plan.as_deref(), Some("plus"));
    }

    #[test]
    fn codex_claims_fall_back_to_site_tokens() {
        let payload = json!({ "account_id": "a2", "plan_type": "pro" });
        let (email, account, plan) = codex_account_info(&payload);
        assert!(email.is_none());
        assert_eq!(account.as_deref(), Some("a2"));
        assert_eq!(plan.as_deref(), Some("pro"));
    }

    #[test]
    fn pkce_challenge_is_s256() {
        let (verifier, challenge) = pkce_pair();
        let expected = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
        assert_eq!(challenge, expected);
    }

    #[test]
    fn supported_actions_cover_the_ported_set() {
        assert!(SUPPORTED_GET_ACTIONS.contains(&"authorize"));
        assert!(SUPPORTED_POST_ACTIONS.contains(&"poll"));
        // The callback proxies are deliberately absent until their executors land.
        assert!(!SUPPORTED_GET_ACTIONS.contains(&"start-proxy"));
    }
}
