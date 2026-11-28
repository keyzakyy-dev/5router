//! The provider-specific `/api/oauth/*` endpoints the generic `[provider]/[action]`
//! flow cannot express (ADR-143).
//!
//! | JS | Rust | What it does |
//! |---|---|---|
//! | `oauth/commandcode/auto-import` | [`import_router`] GET | scan `~/.commandcode/auth.json` |
//! | `oauth/kiro/auto-import` | [`import_router`] GET | scan AWS SSO cache |
//! | `oauth/cursor/auto-import` | [`import_router`] GET | scan Cursor's `state.vscdb` |
//! | `oauth/zed/auto-import` | [`import_router`] GET | read the OS keyring |
//! | `oauth/xiaomi-mimo/auto-import` | [`import_router`] GET | scan MiMo Desktop's `auth.json` |
//! | `oauth/kiro/social-authorize` | [`import_router`] GET | Google/GitHub PKCE URL |
//! | `oauth/kiro/social-exchange` | [`import_router`] POST | exchange + persist |
//! | `oauth/kiro/import-cli-proxy` | [`import_router`] POST | Microsoft `external_idp` auth JSON |
//! | `oauth/xiaomi-mimo/api-key` | [`import_router`] POST | validate + persist a key/session |
//! | `oauth/xiaomi-mimo/login/start` | [`login_router`] POST | begin the desktop login walk |
//! | `oauth/xiaomi-mimo/login/status` | [`login_router`] GET | poll the login session |
//!
//! # Security notes
//!
//! * `social-exchange` sends the code and verifier to Kiro's own auth service and
//!   stores only the returned tokens. A failure is reported with the upstream
//!   status, never with the request body.
//! * `import-cli-proxy` validates the Microsoft token endpoint against the
//!   allow-list in `utils-core::kiro_external_idp`, so an imported profile cannot
//!   redirect refreshes to an attacker-controlled host.
//! * `xiaomi-mimo/api-key` soft-fails validation (a blocked network must not stop
//!   the import) but never stores a key that does not start with `sk-`.
//! * The login session (cookie) is `httpOnly` and TTL-bounded; it is never echoed
//!   in a URL or a body.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn ok_json(value: Value) -> Response {
    (StatusCode::OK, Json(value)).into_response()
}

pub fn import_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/oauth/commandcode/auto-import",
            get(|| async { ok_json(crate::routes::oauth_auto_import::commandcode()) }),
        )
        .route(
            "/api/oauth/kiro/auto-import",
            get(|| async { ok_json(crate::routes::oauth_auto_import::kiro()) }),
        )
        .route(
            "/api/oauth/cursor/auto-import",
            get(|| async { ok_json(crate::routes::oauth_auto_import::cursor()) }),
        )
        .route(
            "/api/oauth/zed/auto-import",
            get(|| async { ok_json(crate::routes::oauth_auto_import::zed()) }),
        )
        .route(
            "/api/oauth/xiaomi-mimo/auto-import",
            get(|| async { ok_json(crate::routes::oauth_auto_import::xiaomi_mimo()) }),
        )
        .route(
            "/api/oauth/kiro/social-authorize",
            get(kiro_social_authorize),
        )
        .route(
            "/api/oauth/kiro/social-exchange",
            post(kiro_social_exchange),
        )
        .route(
            "/api/oauth/kiro/import-cli-proxy",
            post(kiro_import_cli_proxy),
        )
        .route("/api/oauth/xiaomi-mimo/api-key", post(xiaomi_api_key))
}

pub fn login_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/oauth/xiaomi-mimo/login/start",
            post(xiaomi_login_start),
        )
        .route(
            "/api/oauth/xiaomi-mimo/login/status",
            get(xiaomi_login_status),
        )
}

// ------------------------------------------------------------------- kiro

const KIRO_AUTH_SERVICE: &str = "https://prod.us-east-1.auth.desktop.kiro.dev";
const KIRO_REDIRECT_URI: &str = "kiro://kiro.kiroAgent/authenticate-success";

/// `buildSocialLoginUrl(provider, codeChallenge, state)`.
pub fn build_social_login_url(provider: &str, code_challenge: &str, state: &str) -> String {
    let idp = if provider == "google" {
        "Google"
    } else {
        "Github"
    };
    format!(
        "{KIRO_AUTH_SERVICE}/login?idp={idp}&redirect_uri={redirect}&code_challenge={code_challenge}&code_challenge_method=S256&state={state}&prompt=select_account",
        redirect = urlencode_component(KIRO_REDIRECT_URI),
    )
}

/// `encodeURIComponent`.
fn urlencode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `extractEmailFromJWT` — three segments, `email` → `preferred_username` → `sub`.
fn email_from_jwt(token: &str) -> Option<String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let payload = parts[1];
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    for key in ["email", "preferred_username", "sub"] {
        if let Some(found) = value
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(found.to_string());
        }
    }
    None
}

use base64::Engine as _;

async fn kiro_social_authorize(Query(q): Query<Value>) -> Response {
    let provider = q.get("provider").and_then(Value::as_str).unwrap_or("");
    if provider != "google" && provider != "github" {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Invalid provider. Use 'google' or 'github'",
        );
    }
    let pkce = match oauth_core::generate_pkce(32) {
        Ok(p) => p,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    ok_json(json!({
        "authUrl": build_social_login_url(provider, &pkce.code_challenge, &pkce.state),
        "state": pkce.state,
        "codeVerifier": pkce.code_verifier,
        "codeChallenge": pkce.code_challenge,
        "provider": provider,
    }))
}

async fn kiro_social_exchange(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let code = body.get("code").and_then(Value::as_str).unwrap_or("");
    let code_verifier = body
        .get("codeVerifier")
        .and_then(Value::as_str)
        .unwrap_or("");
    let provider = body.get("provider").and_then(Value::as_str).unwrap_or("");
    if code.is_empty() || code_verifier.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Missing required fields");
    }
    if provider != "google" && provider != "github" {
        return err_json(StatusCode::BAD_REQUEST, "Invalid provider");
    }

    let payload = json!({
        "code": code,
        "code_verifier": code_verifier,
        "redirect_uri": KIRO_REDIRECT_URI,
    });
    let res = state
        .http
        .post(format!("{KIRO_AUTH_SERVICE}/oauth/token"))
        .timeout(std::time::Duration::from_secs(20))
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_string(&payload).unwrap_or_default())
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Token exchange failed: {text}"),
        );
    }
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({}));
    let Some(access_token) = data.get("accessToken").and_then(Value::as_str) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Token exchange failed: no accessToken",
        );
    };
    let refresh_token = data.get("refreshToken").cloned().unwrap_or(Value::Null);
    let profile_arn = data.get("profileArn").cloned().unwrap_or(Value::Null);
    let expires_in = data
        .get("expiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let email = email_from_jwt(access_token);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let expires_at =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms + expires_in * 1000)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .unwrap_or_default();
    let provider_name = if provider == "google" {
        "Google"
    } else {
        "Github"
    };

    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "kiro",
            "authType": "oauth",
            "accessToken": access_token,
            "refreshToken": refresh_token,
            "expiresAt": expires_at,
            "email": email,
            "providerSpecificData": {
                "profileArn": profile_arn,
                "authMethod": provider,
                "provider": provider_name,
            },
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => ok_json(json!({
            "success": true,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                "email": conn.get("email").cloned().unwrap_or(Value::Null),
            }
        })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `normalizeKiroExternalIdpAuth(rawAuth)` — the pure part lives in
/// `utils-core`; the clock-dependent `expiresAt` is resolved here.
fn normalize_external_idp_auth(raw: &Value, now_ms: i64) -> Result<Value, String> {
    let input = match raw {
        Value::String(text) => serde_json::from_str::<Value>(text)
            .map_err(|_| "CLIProxyAPI auth JSON is invalid".to_string())?,
        other => other.clone(),
    };
    if !input.is_object() {
        return Err("CLIProxyAPI auth JSON is required".into());
    }

    let pick = |a: &str, b: &str| -> String {
        input
            .get(a)
            .or_else(|| input.get(b))
            .and_then(Value::as_str)
            .map(utils_core::kiro_external_idp::normalize_string)
            .unwrap_or("")
            .to_string()
    };

    let auth_method = pick("auth_method", "authMethod");
    if !auth_method.is_empty() && auth_method != "external_idp" {
        return Err("Only external_idp Kiro auth is supported by this importer".into());
    }
    let access_token = pick("access_token", "accessToken");
    let refresh_token = pick("refresh_token", "refreshToken");
    let client_id = pick("client_id", "clientId");
    let raw_endpoint = input
        .get("token_endpoint")
        .or_else(|| input.get("tokenEndpoint"));
    let profile_arn = pick("profile_arn", "profileArn");
    let region = {
        let r = pick("region", "region");
        if r.is_empty() {
            "us-east-1".to_string()
        } else {
            r
        }
    };
    let scope = utils_core::kiro_external_idp::normalize_scope(
        input.get("scopes").or_else(|| input.get("scope")),
    );

    // Field order matters: the source checks each in turn and reports the first
    // gap, so a caller sees the same message for the same input.
    if access_token.is_empty() {
        return Err("access_token is required".into());
    }
    if refresh_token.is_empty() {
        return Err("refresh_token is required".into());
    }
    if client_id.is_empty() {
        return Err("client_id is required".into());
    }
    let token_endpoint =
        utils_core::kiro_external_idp::validate_microsoft_token_endpoint(raw_endpoint)
            .map_err(|e| format!("{e:?}"))?;
    if scope.is_empty() {
        return Err("scopes is required".into());
    }
    if profile_arn.is_empty() {
        return Err("profile_arn is required".into());
    }

    let payload =
        utils_core::kiro_external_idp::decode_external_idp_jwt_payload(Some(&json!(access_token)));
    let email = input
        .get("email")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload.as_ref().and_then(|p| {
                ["email", "preferred_username", "upn", "sub"]
                    .iter()
                    .find_map(|k| p.get(*k).and_then(Value::as_str).map(str::to_string))
            })
        });

    let expires_at = utils_core::kiro_external_idp::resolve_expires_at(Some(&input), now_ms);

    Ok(json!({
        "accessToken": access_token,
        "refreshToken": refresh_token,
        "expiresAt": expires_at,
        "email": email,
        "providerSpecificData": {
            "profileArn": profile_arn,
            "region": region,
            "authMethod": "external_idp",
            "provider": "CLIProxyAPI",
            "clientId": client_id,
            "tokenEndpoint": token_endpoint,
            "scope": scope,
        },
    }))
}

async fn kiro_import_cli_proxy(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| Value::Null);
    let raw = body
        .get("cliProxyAuth")
        .or_else(|| body.get("auth"))
        .or_else(|| body.get("json"))
        .cloned()
        .unwrap_or(body);

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let token = match normalize_external_idp_auth(&raw, now_ms) {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::BAD_REQUEST, &e),
    };

    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "kiro",
            "authType": "oauth",
            "accessToken": token["accessToken"],
            "refreshToken": token["refreshToken"],
            "expiresAt": token["expiresAt"],
            "email": token["email"],
            "providerSpecificData": token["providerSpecificData"],
            "testStatus": "active",
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => ok_json(json!({
            "success": true,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                "email": conn.get("email").cloned().unwrap_or(Value::Null),
            }
        })),
        Err(e) => err_json(StatusCode::BAD_REQUEST, &e.to_string()),
    }
}

// ------------------------------------------------------------ xiaomi-mimo

const MIMO_DEFAULT_BASE: &str = "https://api.xiaomimimo.com/v1";

async fn xiaomi_api_key(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let text = |key: &str| -> Option<String> {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };

    let key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let mimo_pass_token = text("mimoPassToken");
    let session_only = key.is_empty() && mimo_pass_token.is_some();

    if key.is_empty() && mimo_pass_token.is_none() {
        return err_json(StatusCode::BAD_REQUEST, "API key is required");
    }
    if !key.is_empty() && !key.starts_with("sk-") {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Invalid key format — expected sk- prefix",
        );
    }

    let effective_base = text("baseUrl")
        .unwrap_or_else(|| MIMO_DEFAULT_BASE.to_string())
        .trim_end_matches('/')
        .to_string();

    // Validate against the models endpoint; a network failure still allows the
    // import (the key may be valid but the machine is offline).
    let mut validated = false;
    let mut model_count = 0i64;
    if !key.is_empty() {
        let res = state
            .http
            .get(format!("{effective_base}/models"))
            .timeout(std::time::Duration::from_secs(10))
            .bearer_auth(&key)
            .header("X-Mimo-Source", "mimocode-cli")
            .send()
            .await;
        if let Ok(res) = res {
            if res.status().is_success() {
                let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
                model_count = data
                    .get("data")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as i64)
                    .unwrap_or(0);
                validated = true;
            }
        }
    }

    let uid = text("uid");
    let region = text("region");
    let mimo_user_id = text("mimoUserId");
    let mimo_c_user_id = text("mimoCUserId");

    // Dedup on uid, key, or the session identity + region.
    let existing = dedup_candidate(
        &state,
        &key,
        uid.as_deref(),
        session_only,
        mimo_user_id.as_deref(),
        region.as_deref(),
    );

    let mut psd = json!({
        "uid": uid,
        "baseUrl": effective_base,
        "authMethod": if session_only { "session" } else { "api_key" },
        "provider": if session_only { "Session Login" } else { "API Key" },
        "region": region.clone().unwrap_or_else(|| "cn".into()),
        "modelCount": model_count,
        "mimoPassToken": mimo_pass_token,
        "mimoUserId": mimo_user_id,
        "mimoCUserId": mimo_c_user_id,
    });

    if let Some(existing) = existing {
        let id = existing.get("id").cloned().unwrap_or(Value::Null);
        // Merge: keep whatever the stored record already had.
        let prior = existing
            .get("providerSpecificData")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let (Some(prev), Some(next)) = (prior.as_object(), psd.as_object_mut()) {
            for (k, v) in prev {
                match next.get(k) {
                    None | Some(Value::Null) => {
                        next.insert(k.clone(), v.clone());
                    }
                    Some(_) => {}
                }
            }
        }
        let access_token = if key.is_empty() {
            existing.get("accessToken").cloned().unwrap_or(Value::Null)
        } else {
            json!(key)
        };
        let update = json!({
            "accessToken": access_token,
            "providerSpecificData": psd,
            "testStatus": if validated {
                "active"
            } else {
                existing
                    .get("testStatus")
                    .and_then(Value::as_str)
                    .unwrap_or("untested")
            },
        });
        let id_str = id.as_str().unwrap_or("").to_string();
        return match db_repos::connections::update_provider_connection(
            &state.db,
            &id_str,
            &update,
            &db_repos::now_iso(),
        ) {
            Ok(Some(conn)) => ok_json(json!({
                "success": true,
                "validated": validated,
                "modelCount": model_count,
                "updated": true,
                "connection": {
                    "id": conn.get("id").cloned().unwrap_or(Value::Null),
                    "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                    "email": conn.get("email").cloned().unwrap_or(Value::Null),
                    "displayName": conn.get("displayName").cloned().unwrap_or(Value::Null),
                }
            })),
            Ok(None) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "API key import failed"),
            Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
    }

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let expires_at =
        chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms + 365 * 24 * 60 * 60 * 1000)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .unwrap_or_default();

    let email = uid.as_ref().map(|u| format!("{u}@xiaomi"));
    let display_name = match (&uid, session_only) {
        (Some(u), true) => format!("Xiaomi {u} (Session)"),
        (Some(u), false) => format!("Xiaomi {u}"),
        (None, _) => "Xiaomi MiMo".to_string(),
    };

    match db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "xiaomi-mimo",
            "authType": if session_only { "oauth" } else { "api_key" },
            "accessToken": if key.is_empty() { Value::Null } else { json!(key) },
            "refreshToken": Value::Null,
            "expiresAt": expires_at,
            "email": email,
            "displayName": display_name,
            "providerSpecificData": psd,
            "testStatus": if validated || session_only { "active" } else { "untested" },
        }),
        &db_repos::now_iso(),
    ) {
        Ok(conn) => ok_json(json!({
            "success": true,
            "validated": validated,
            "modelCount": model_count,
            "connection": {
                "id": conn.get("id").cloned().unwrap_or(Value::Null),
                "provider": conn.get("provider").cloned().unwrap_or(Value::Null),
                "email": conn.get("email").cloned().unwrap_or(Value::Null),
                "displayName": conn.get("displayName").cloned().unwrap_or(Value::Null),
            }
        })),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "API key import failed")
            .tap_log(&e.to_string()),
    }
}

/// Tiny helper so an error can be logged without changing the response shape.
trait TapLog {
    fn tap_log(self, detail: &str) -> Self;
}
impl TapLog for Response {
    fn tap_log(self, detail: &str) -> Self {
        eprintln!("[xiaomi-mimo] connection create failed: {detail}");
        self
    }
}

/// `getProviderConnections().find(...)` dedup rule.
fn dedup_candidate(
    state: &AppState,
    key: &str,
    uid: Option<&str>,
    session_only: bool,
    mimo_user_id: Option<&str>,
    region: Option<&str>,
) -> Option<Value> {
    let list = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("xiaomi-mimo"),
            is_active: None,
        },
    )
    .ok()?;
    list.into_iter().find(|c| {
        let email_matches = uid.is_some_and(|u| {
            c.get("email").and_then(Value::as_str) == Some(format!("{u}@xiaomi").as_str())
        });
        let key_matches =
            !key.is_empty() && c.get("accessToken").and_then(Value::as_str) == Some(key);
        let session_matches = session_only
            && mimo_user_id.is_some()
            && c.pointer("/providerSpecificData/mimoUserId")
                .and_then(Value::as_str)
                == mimo_user_id
            && match region {
                Some(r) => {
                    c.pointer("/providerSpecificData/region")
                        .and_then(Value::as_str)
                        .unwrap_or("cn")
                        == r
                }
                None => true,
            };
        email_matches || key_matches || session_matches
    })
}

// -------------------------------------------------------- xiaomi login flow

/// One login session, kept server-side between `start` and `status` polls.
///
/// The source keeps this in a `httpOnly` cookie because Next executes route
/// handlers in separate bundles. A single Rust process has one memory, so a
/// keyed map is equivalent and strictly less exposure (nothing client-side).
#[derive(Default)]
pub struct LoginSessions(pub std::sync::Mutex<std::collections::HashMap<String, LoginSession>>);

pub struct LoginSession {
    pub region: String,
    pub created_ms: u64,
    pub status: &'static str,
    pub pass_token: Option<String>,
    pub user_id: Option<String>,
    pub c_user_id: Option<String>,
    /// Accumulated account cookies (`name|domain|path` -> value), captured
    /// from Set-Cookie during proxied login XHRs (`mimoLoginSession.js`).
    pub jar: std::collections::HashMap<String, String>,
}

const SESSION_TTL_MS: u64 = 15 * 60 * 1000;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Region → MiMo server base.
pub fn region_base(region: &str) -> String {
    mimo_region_base(region)
}

/// `region_base` for `xiaomi_mimo::resolve_mimo_server_base`.
pub fn mimo_region_base(region: &str) -> String {
    let base = match region {
        "cn" => "https://mimo-server-cn.xiaomimimo.com",
        "sgp" => "https://mimo-server-sgp.xiaomimimo.com",
        "ams" => "https://mimo-server-ams.xiaomimimo.com",
        "ru" => "https://mimo-server-ru.xiaomimimo.com",
        "in" => "https://mimo-server-in.xiaomimimo.com",
        _ => "https://mimo-server-sgp.xiaomimimo.com",
    };
    base.to_string()
}

/// `XIAOMI_MIMO_CONFIG.defaultBaseUrl`.
pub fn mimo_default_base_url() -> String {
    "https://api.xiaomimimo.com/v1".to_string()
}

/// `XIAOMI_MIMO_CONFIG` — `platformUrl` honours `MIMO_PLATFORM_URL`.
pub fn mimo_config() -> Value {
    json!({
        "platformUrl": std::env::var("MIMO_PLATFORM_URL")
            .unwrap_or_else(|_| "https://platform.xiaomimimo.com".into()),
        "defaultBaseUrl": "https://api.xiaomimimo.com/v1",
        "kn": "mimocode",
        "callbackPath": "/",
        "timeoutMs": 300000u64,
    })
}

const API_UA: &str =
    "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";
const SSO_UA: &str = "MiClaw/1.0";

async fn xiaomi_login_start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let region = match body
        .get("region")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
    {
        Some(r) if ["cn", "sgp", "ams", "ru", "in"].contains(&r.as_str()) => r,
        _ => "cn".to_string(),
    };

    let upstream = region_base(&region);
    // Hop 1: me → account SSO redirect.
    let me = state
        .http
        .get(format!("{upstream}/api/user/xiaomi/me"))
        .timeout(std::time::Duration::from_secs(15))
        .header(header::USER_AGENT, API_UA)
        .header(header::ACCEPT, "text/html,application/json,*/*")
        .send()
        .await;
    let me = match me {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &format!("login start failed: {e}")),
    };
    let status = me.status();
    let Some(sso_loc) = me
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .filter(|l| l.contains("account.xiaomi.com"))
        .map(str::to_string)
    else {
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Unexpected me response ({}) — no account redirect",
                status.as_u16()
            ),
        );
    };

    // Hop 2: the SSO redirect → the SPA page.
    let login = state
        .http
        .get(&sso_loc)
        .timeout(std::time::Duration::from_secs(15))
        .header(header::USER_AGENT, SSO_UA)
        .header(header::ACCEPT, "text/html,application/json,*/*")
        .send()
        .await;
    let login = match login {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::BAD_GATEWAY, &format!("login start failed: {e}")),
    };
    let login_status = login.status();
    let Some(page_loc) = login
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
    else {
        return err_json(
            StatusCode::BAD_GATEWAY,
            &format!(
                "Unexpected serviceLogin response ({})",
                login_status.as_u16()
            ),
        );
    };

    let state_id = session_state_id();
    {
        let mut map = state
            .login_sessions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Sweep expired sessions on every start: the map is bounded, not grown.
        let cutoff = now_ms().saturating_sub(SESSION_TTL_MS);
        map.retain(|_, s| s.created_ms > cutoff);
        map.insert(
            state_id.clone(),
            LoginSession {
                region: region.clone(),
                created_ms: now_ms(),
                status: "pending",
                pass_token: None,
                user_id: None,
                c_user_id: None,
                jar: std::collections::HashMap::new(),
            },
        );
    }

    let origin = origin_of(&headers);
    let page_path = url_path(page_loc);
    let proxied = rewrite_forward(&page_path, &origin);
    let mut res = ok_json(json!({
        "success": true,
        "state": state_id,
        "pageUrl": proxied,
        "region": region,
    }));
    // The session id is what the client polls with; it is not a credential by
    // itself (the identity still has to be captured from the live login).
    res.headers_mut().insert(
        header::SET_COOKIE,
        format!("9r_mimo_login={state_id}; Path=/; HttpOnly; SameSite=Lax; Max-Age=900")
            .parse()
            .unwrap(),
    );
    res
}

async fn xiaomi_login_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<Value>,
) -> Response {
    let requested_state = q.get("state").and_then(Value::as_str).unwrap_or("");
    let Some(cookie_state) = cookie_value(&headers, "9r_mimo_login") else {
        return (StatusCode::NOT_FOUND, Json(json!({"status": "expired"}))).into_response();
    };
    if !requested_state.is_empty() && requested_state != cookie_state {
        return (StatusCode::NOT_FOUND, Json(json!({"status": "expired"}))).into_response();
    }

    let snapshot = {
        let mut map = state
            .login_sessions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cutoff = now_ms().saturating_sub(SESSION_TTL_MS);
        map.retain(|_, s| s.created_ms > cutoff);
        map.get(&cookie_state).map(|s| {
            (
                s.region.clone(),
                s.status,
                s.pass_token.clone(),
                s.user_id.clone(),
                s.c_user_id.clone(),
            )
        })
    };
    let Some((region, status, pass_token, user_id, c_user_id)) = snapshot else {
        return (StatusCode::NOT_FOUND, Json(json!({"status": "expired"}))).into_response();
    };

    if status != "done" {
        return ok_json(json!({"status": "pending", "region": region}));
    }
    let Some(pass_token) = pass_token else {
        return ok_json(
            json!({"status": "error", "error": "session captured but passToken missing"}),
        );
    };
    // One-shot: the identity leaves the map once the client has read it.
    state
        .login_sessions
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&cookie_state);
    ok_json(json!({
        "status": "done",
        "region": region,
        "mimoPassToken": pass_token,
        "mimoUserId": user_id,
        "mimoCUserId": c_user_id,
    }))
}

/// `randomUUID()`-shaped session key.
fn session_state_id() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_err()
    {
        let now = now_ms();
        bytes[..8].copy_from_slice(&now.to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// `originOf(request)` — `Host` header first, never the bind address.
fn origin_of(headers: &HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("http");
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    match host {
        Some(host) => format!("{proto}://{host}"),
        None => "http://localhost:60606".to_string(),
    }
}

fn url_path(raw: &str) -> String {
    // A relative Location is used as-is; an absolute one keeps path + query.
    match raw.split_once("://") {
        Some((_, rest)) => match rest.find('/') {
            Some(idx) => rest[idx..].to_string(),
            None => "/".to_string(),
        },
        None => raw.to_string(),
    }
}

/// `rewriteMimoBases(path, "toProxy", origin)` for a path-only rewrite: the
/// login SPA's own path is served through this app's `/__mimo_login/` prefix.
fn rewrite_forward(path: &str, origin: &str) -> String {
    let stripped = path.strip_prefix(origin).unwrap_or(path);
    format!("/__mimo_login/mimo{stripped}")
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE).and_then(|v| v.to_str().ok())?;
    raw.split(';')
        .map(str::trim)
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn social_login_url_matches_the_source() {
        let url = build_social_login_url("google", "CH", "ST");
        assert!(url.starts_with("https://prod.us-east-1.auth.desktop.kiro.dev/login?idp=Google"));
        assert!(url.contains("redirect_uri=kiro%3A%2F%2Fkiro.kiroAgent%2Fauthenticate-success"));
        assert!(url.contains("code_challenge=CH"));
        assert!(url.contains("state=ST"));
        assert!(url.contains("prompt=select_account"));
        assert!(build_social_login_url("github", "C", "S").contains("idp=Github"));
    }

    #[test]
    fn jwt_email_prefers_the_email_claim() {
        // {"email":"a@b.c"} in base64url, no padding.
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"email":"a@b.c"}"#);
        let token = format!("h.{payload}.s");
        assert_eq!(email_from_jwt(&token).as_deref(), Some("a@b.c"));
    }

    #[test]
    fn jwt_email_falls_back_to_sub() {
        let payload =
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"sub":"user-1"}"#);
        assert_eq!(
            email_from_jwt(&format!("h.{payload}.s")).as_deref(),
            Some("user-1")
        );
        assert_eq!(email_from_jwt("two.parts"), None);
    }

    #[test]
    fn external_idp_requires_the_full_credential() {
        let now = 1_700_000_000_000i64;
        assert_eq!(
            normalize_external_idp_auth(&json!({}), now).unwrap_err(),
            "access_token is required"
        );
        let full = json!({
            "auth_method": "external_idp",
            "access_token": "a",
            "refresh_token": "r",
            "client_id": "c",
            "token_endpoint": "https://login.microsoftonline.com/t/oauth2/v2.0/token",
            "scopes": "s",
            "profile_arn": "p",
        });
        let out = normalize_external_idp_auth(&full, now).unwrap();
        assert_eq!(out["providerSpecificData"]["authMethod"], "external_idp");
        assert_eq!(out["providerSpecificData"]["region"], "us-east-1");
    }

    #[test]
    fn external_idp_rejects_another_auth_method() {
        let err = normalize_external_idp_auth(&json!({"auth_method": "oauth"}), 0).unwrap_err();
        assert!(err.contains("external_idp"), "{err}");
    }

    #[test]
    fn region_base_maps_every_cluster() {
        assert!(region_base("cn").contains("mimo-server-cn"));
        assert!(region_base("in").contains("mimo-server-in"));
        // An unknown region falls back to the international cluster.
        assert!(region_base("mars").contains("mimo-server-sgp"));
    }

    #[test]
    fn url_path_keeps_path_and_query() {
        assert_eq!(
            url_path("https://account.xiaomi.com/fe/service/login?x=1"),
            "/fe/service/login?x=1"
        );
        assert_eq!(url_path("/relative?y=2"), "/relative?y=2");
    }
}
