//! `/api/auth/oidc/*` — the OIDC login flow and its configuration probe
//! (ADR-133), ported from `src/lib/auth/oidc.js` + `src/app/api/auth/oidc/**`.
//!
//! # Security notes
//!
//! * The ID token is verified against the provider's JWKS with the issuer and
//!   audience pinned, and the **nonce** compared to the cookie set at
//!   `/start` — that is what makes a token obtained elsewhere unusable here.
//! * `state` is random per attempt and compared in constant time to the cookie,
//!   so a cross-site callback cannot bind the browser to an attacker's session.
//! * The three flow cookies are `HttpOnly`, `SameSite=Lax`, `Path=/`, 10-minute
//!   TTL, and are deleted on every terminal path.
//! * The ID token's signature is checked with the key the JWKS publishes **for
//!   the token's `kid`**; an unknown `kid` is a failure, not a fallback.

use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{json, Map, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/oidc/start", get(start))
        .route("/api/auth/oidc/callback", get(callback))
        .route("/api/auth/oidc/test", post(test))
}

const OIDC_STATE_COOKIE: &str = "oidc_state";
const OIDC_NONCE_COOKIE: &str = "oidc_nonce";
const OIDC_VERIFIER_COOKIE: &str = "oidc_code_verifier";
const DEFAULT_SCOPES: &str = "openid profile email";
const DEFAULT_LOGIN_LABEL: &str = "Sign in with OIDC";

fn trim_slashes(value: &str) -> String {
    value.trim().trim_end_matches('/').to_string()
}

fn normalize_scopes(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        DEFAULT_SCOPES.to_string()
    } else {
        trimmed.to_string()
    }
}

/// `getPublicOrigin(request)` — `BASE_URL`, else the forwarded/`Host` pair, else
/// this request's own origin.
///
/// The forwarded headers are only reachable here because the guard already
/// stripped any client-supplied copy; `x-5r-real-ip` proves the peer.
pub fn public_origin(headers: &HeaderMap, fallback: &str) -> String {
    for key in ["BASE_URL", "NEXT_PUBLIC_BASE_URL"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return trim_slashes(&v);
            }
        }
    }
    let forwarded_host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = if !forwarded_host.is_empty() {
        forwarded_host
    } else {
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    if !host.is_empty() {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("http")
            .trim_end_matches(':');
        return format!("{proto}://{host}")
            .trim_end_matches('/')
            .to_string();
    }
    trim_slashes(fallback)
}

/// `isOidcConfigured(settings)`.
pub fn is_configured(settings: &Value) -> bool {
    let s = |k: &str| {
        settings
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    !trim_slashes(&s("oidcIssuerUrl")).is_empty()
        && !s("oidcClientId").is_empty()
        && !s("oidcClientSecret").is_empty()
}

/// `getOidcRuntimeConfig()` — `None` unless the auth mode allows OIDC and all
/// three fields are set.
pub fn runtime_config(settings: &Value) -> Option<Value> {
    let auth_mode = settings
        .get("authMode")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !matches!(auth_mode, "oidc" | "both") || !is_configured(settings) {
        return None;
    }
    let label = settings
        .get("oidcLoginLabel")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(json!({
        "issuerUrl": trim_slashes(settings.get("oidcIssuerUrl").and_then(Value::as_str).unwrap_or("")),
        "clientId": settings.get("oidcClientId").and_then(Value::as_str).unwrap_or("").trim(),
        "clientSecret": settings.get("oidcClientSecret").and_then(Value::as_str).unwrap_or("").trim(),
        "scopes": normalize_scopes(settings.get("oidcScopes").and_then(Value::as_str).unwrap_or("")),
        "loginLabel": if label.is_empty() { DEFAULT_LOGIN_LABEL.to_string() } else { label },
    }))
}

/// `fetchOidcDiscovery(issuerUrl)`.
pub async fn fetch_discovery(client: &reqwest::Client, issuer: &str) -> Result<Value, String> {
    let url = format!("{}/.well-known/openid-configuration", trim_slashes(issuer));
    let res = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| format!("Failed to load OIDC discovery document from {url}: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Failed to load OIDC discovery document from {url}"));
    }
    res.json().await.map_err(|e| e.to_string())
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_token(bytes: usize) -> String {
    use rand::RngCore;
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    b64url(&buf)
}

/// `createPkcePair()` — a 32-byte verifier and its S256 challenge.
pub fn pkce_pair() -> (String, String) {
    let verifier = random_token(32);
    let digest = ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes());
    (verifier, b64url(digest.as_ref()))
}

/// `buildOidcAuthorizationUrl(...)`.
pub fn build_authorization_url(
    endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    scopes: &str,
    state: &str,
    nonce: &str,
    challenge: &str,
) -> Result<String, String> {
    let mut url = reqwest::Url::parse(endpoint).map_err(|e| e.to_string())?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", client_id);
        q.append_pair("redirect_uri", redirect_uri);
        q.append_pair("scope", &normalize_scopes(scopes));
        q.append_pair("state", state);
        q.append_pair("nonce", nonce);
        q.append_pair("code_challenge", challenge);
        q.append_pair("code_challenge_method", "S256");
    }
    Ok(url.to_string())
}

/// `exchangeOidcCode(...)`.
pub async fn exchange_code(
    client: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<Value, String> {
    let mut body = vec![
        ("grant_type".to_string(), "authorization_code".to_string()),
        ("client_id".to_string(), client_id.to_string()),
        ("code".to_string(), code.to_string()),
        ("redirect_uri".to_string(), redirect_uri.to_string()),
        ("code_verifier".to_string(), verifier.to_string()),
    ];
    if !client_secret.is_empty() {
        body.push(("client_secret".to_string(), client_secret.to_string()));
    }
    let res = client
        .post(token_endpoint)
        .timeout(std::time::Duration::from_secs(20))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .form(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let data: Value = res.json().await.unwrap_or_else(|_| json!({}));
    if !ok {
        let message = data
            .get("error_description")
            .or_else(|| data.get("error"))
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("OIDC token exchange failed ({status})"));
        return Err(message);
    }
    Ok(data)
}

/// `verifyOidcIdToken(...)` — issuer/audience/nonce pinned, signature checked
/// with the JWKS key named by the token's `kid`.
pub async fn verify_id_token(
    client: &reqwest::Client,
    id_token: &str,
    issuer: &str,
    audience: &str,
    jwks_uri: &str,
    nonce: &str,
) -> Result<Value, String> {
    let header_json = decode_jwt_part(id_token, 0)?;
    let kid = header_json.get("kid").and_then(Value::as_str).unwrap_or("");
    let jwks: Value = client
        .get(jwks_uri)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    let keys = jwks
        .get("keys")
        .and_then(Value::as_array)
        .ok_or("JWKS has no keys")?;
    // A token without a `kid` may only match a JWKS that has exactly one key.
    let chosen = if kid.is_empty() {
        if keys.len() == 1 {
            keys[0].clone()
        } else {
            return Err("ID token has no key id and the JWKS has several keys".into());
        }
    } else {
        keys.iter()
            .find(|k| k.get("kid").and_then(Value::as_str) == Some(kid))
            .cloned()
            .ok_or_else(|| format!("No JWKS key matches kid {kid}"))?
    };

    let jwk: jsonwebtoken::jwk::Jwk =
        serde_json::from_value(chosen).map_err(|e| format!("unsupported JWKS key: {e}"))?;
    let key = jsonwebtoken::DecodingKey::from_jwk(&jwk)
        .map_err(|e| format!("unsupported JWKS key: {e}"))?;
    let alg = match jwk.common.key_algorithm {
        Some(jsonwebtoken::jwk::KeyAlgorithm::RS256) => jsonwebtoken::Algorithm::RS256,
        Some(jsonwebtoken::jwk::KeyAlgorithm::RS384) => jsonwebtoken::Algorithm::RS384,
        Some(jsonwebtoken::jwk::KeyAlgorithm::RS512) => jsonwebtoken::Algorithm::RS512,
        Some(jsonwebtoken::jwk::KeyAlgorithm::ES256) => jsonwebtoken::Algorithm::ES256,
        Some(jsonwebtoken::jwk::KeyAlgorithm::ES384) => jsonwebtoken::Algorithm::ES384,
        Some(jsonwebtoken::jwk::KeyAlgorithm::PS256) => jsonwebtoken::Algorithm::PS256,
        _ => return Err("unsupported JWKS algorithm".into()),
    };
    let mut validation = jsonwebtoken::Validation::new(alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[audience]);
    validation.validate_exp = true;
    let data = jsonwebtoken::decode::<Value>(id_token, &key, &validation)
        .map_err(|e| format!("ID token verification failed: {e}"))?;
    let payload = data.claims;
    if payload.get("nonce").and_then(Value::as_str) != Some(nonce) {
        return Err("ID token nonce mismatch".into());
    }
    Ok(payload)
}

fn decode_jwt_part(token: &str, index: usize) -> Result<Value, String> {
    let part = token.split('.').nth(index).ok_or("malformed ID token")?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(part))
        .map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// `pickOidcDisplayName(payload)`.
pub fn display_name(payload: &Value) -> String {
    for key in ["preferred_username", "email", "name", "given_name", "sub"] {
        if let Some(v) = payload.get(key).and_then(Value::as_str) {
            if !v.is_empty() {
                return v.to_string();
            }
        }
    }
    "OIDC user".into()
}

/// `pickOidcEmail(payload)`.
pub fn email(payload: &Value) -> String {
    payload
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

async fn settings_of(state: &AppState) -> Value {
    db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}))
}

fn clear_oidc_cookies(mut res: Response) -> Response {
    for name in [OIDC_STATE_COOKIE, OIDC_NONCE_COOKIE, OIDC_VERIFIER_COOKIE] {
        if let Ok(value) = HeaderValue::from_str(&format!(
            "{name}=; Path=/; HttpOnly; SameSite=lax; Max-Age=0"
        )) {
            res.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    res
}

fn redirect(location: &str) -> Response {
    let mut res = StatusCode::FOUND.into_response();
    match HeaderValue::from_str(location) {
        Ok(v) => {
            res.headers_mut().insert(header::LOCATION, v);
            res
        }
        Err(_) => (StatusCode::BAD_REQUEST, "invalid redirect").into_response(),
    }
}

fn login_error(origin: &str, code: &str) -> Response {
    let encoded: String = code
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.~".contains(c) {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32 & 0xff)
            }
        })
        .collect();
    redirect(&format!("{origin}/login?error={encoded}"))
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let (k, v) = pair.split_once('=')?;
        if k.trim() == name {
            return Some(v.trim().to_string());
        }
    }
    None
}

fn cookie(name: &str, value: &str, secure: bool) -> HeaderValue {
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=lax; Max-Age=600{}",
        if secure { "; Secure" } else { "" }
    ))
    .expect("cookie is ASCII")
}

async fn start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::extract::RawQuery(_q): axum::extract::RawQuery,
) -> Response {
    let settings = settings_of(&state).await;
    let origin = public_origin(&headers, "http://localhost:60606");
    let Some(config) = runtime_config(&settings) else {
        return redirect(&format!("{origin}/login?error=oidc_not_configured"));
    };
    let issuer = config["issuerUrl"].as_str().unwrap_or("");
    let discovery = match fetch_discovery(&state.http, issuer).await {
        Ok(d) => d,
        Err(e) => return login_error(&origin, &e),
    };
    let endpoint = discovery
        .get("authorization_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    if endpoint.is_empty() {
        return login_error(&origin, "oidc discovery has no authorization_endpoint");
    }
    let state_token = random_token(16);
    let nonce = random_token(16);
    let (verifier, challenge) = pkce_pair();
    let redirect_uri = format!("{origin}/api/auth/oidc/callback");
    let auth_url = match build_authorization_url(
        endpoint,
        config["clientId"].as_str().unwrap_or(""),
        &redirect_uri,
        config["scopes"].as_str().unwrap_or(DEFAULT_SCOPES),
        &state_token,
        &nonce,
        &challenge,
    ) {
        Ok(u) => u,
        Err(e) => return login_error(&origin, &e),
    };

    let secure = auth_core::should_use_secure_cookie(
        state.config.force_secure_cookie,
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
    );
    let mut res = redirect(&auth_url);
    res.headers_mut().append(
        header::SET_COOKIE,
        cookie(OIDC_STATE_COOKIE, &state_token, secure),
    );
    res.headers_mut().append(
        header::SET_COOKIE,
        cookie(OIDC_NONCE_COOKIE, &nonce, secure),
    );
    res.headers_mut().append(
        header::SET_COOKIE,
        cookie(OIDC_VERIFIER_COOKIE, &verifier, secure),
    );
    res
}

#[derive(serde::Deserialize, Default)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

async fn callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let origin = public_origin(&headers, "http://localhost:60606");
    if let Some(error) = q.error.as_deref().filter(|e| !e.is_empty()) {
        return clear_oidc_cookies(login_error(&origin, error));
    }
    let Some(code) = q.code.clone().filter(|c| !c.is_empty()) else {
        return clear_oidc_cookies(redirect(&format!("{origin}/login?error=oidc_missing_code")));
    };
    let Some(got_state) = q.state.clone().filter(|s| !s.is_empty()) else {
        return clear_oidc_cookies(redirect(&format!("{origin}/login?error=oidc_missing_code")));
    };
    let stored_state = cookie_value(&headers, OIDC_STATE_COOKIE);
    let stored_nonce = cookie_value(&headers, OIDC_NONCE_COOKIE);
    let verifier = cookie_value(&headers, OIDC_VERIFIER_COOKIE);
    let (Some(stored_state), Some(stored_nonce), Some(verifier)) =
        (stored_state, stored_nonce, verifier)
    else {
        return clear_oidc_cookies(redirect(&format!(
            "{origin}/login?error=oidc_invalid_state"
        )));
    };
    if !oauth_core::state_eq(&stored_state, &got_state) {
        return clear_oidc_cookies(redirect(&format!(
            "{origin}/login?error=oidc_invalid_state"
        )));
    }

    let settings = settings_of(&state).await;
    let Some(config) = runtime_config(&settings) else {
        return clear_oidc_cookies(redirect(&format!(
            "{origin}/login?error=oidc_not_configured"
        )));
    };
    let issuer = config["issuerUrl"].as_str().unwrap_or("");
    let result = async {
        let discovery = fetch_discovery(&state.http, issuer).await?;
        let discovered_issuer = discovery
            .get("issuer")
            .and_then(Value::as_str)
            .unwrap_or(issuer);
        let token_endpoint = discovery
            .get("token_endpoint")
            .and_then(Value::as_str)
            .ok_or("OIDC discovery has no token_endpoint")?;
        let jwks_uri = discovery
            .get("jwks_uri")
            .and_then(Value::as_str)
            .ok_or("OIDC discovery has no jwks_uri")?;
        let redirect_uri = format!("{origin}/api/auth/oidc/callback");
        let token = exchange_code(
            &state.http,
            token_endpoint,
            config["clientId"].as_str().unwrap_or(""),
            config["clientSecret"].as_str().unwrap_or(""),
            &code,
            &redirect_uri,
            &verifier,
        )
        .await?;
        let id_token = token
            .get("id_token")
            .and_then(Value::as_str)
            .ok_or("OIDC provider did not return an id_token")?;
        verify_id_token(
            &state.http,
            id_token,
            discovered_issuer,
            config["clientId"].as_str().unwrap_or(""),
            jwks_uri,
            &stored_nonce,
        )
        .await
    }
    .await;

    let payload = match result {
        Ok(p) => p,
        Err(e) => return clear_oidc_cookies(login_error(&origin, &e)),
    };

    let mut claims = Map::new();
    claims.insert("oidc".into(), json!(true));
    claims.insert(
        "oidcSub".into(),
        payload.get("sub").cloned().unwrap_or(Value::Null),
    );
    let mail = email(&payload);
    claims.insert(
        "oidcEmail".into(),
        if mail.is_empty() {
            Value::Null
        } else {
            Value::String(mail)
        },
    );
    claims.insert("oidcName".into(), json!(display_name(&payload)));

    let token = auth_core::create_dashboard_auth_token(claims, &state.jwt_key, now_secs());
    let secure = auth_core::should_use_secure_cookie(
        state.config.force_secure_cookie,
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
    );
    let mut res = redirect(&format!("{origin}/dashboard"));
    res.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_str(&format!(
            "auth_token={token}; Path=/; HttpOnly; SameSite=lax; Max-Age={}{}",
            auth_core::SESSION_MAX_AGE_SEC,
            if secure { "; Secure" } else { "" }
        ))
        .expect("cookie is ASCII"),
    );
    clear_oidc_cookies(res)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

async fn test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    if !can_access_test(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }
    let body = body.map(|b| b.0).unwrap_or(json!({}));
    let settings = settings_of(&state).await;
    let pick = |key: &str, fallback: &str| -> String {
        body.get(key)
            .and_then(Value::as_str)
            .map(String::from)
            .or_else(|| settings.get(key).and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| fallback.to_string())
            .trim()
            .to_string()
    };
    let issuer = pick("issuerUrl", "");
    let client_id = pick("clientId", "");
    let scopes = {
        let s = pick("scopes", DEFAULT_SCOPES);
        if s.is_empty() {
            DEFAULT_SCOPES.to_string()
        } else {
            s
        }
    };
    // An explicitly present (even empty) `clientSecret` wins over the stored one.
    let client_secret = if body.get("clientSecret").is_some() {
        body.get("clientSecret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        settings
            .get("oidcClientSecret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    if issuer.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Issuer URL is required" })),
        )
            .into_response();
    }
    if client_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Client ID is required" })),
        )
            .into_response();
    }

    let discovery = match fetch_discovery(&state.http, &issuer).await {
        Ok(d) => d,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e })),
            )
                .into_response()
        }
    };
    let redirect_uri = format!(
        "{}/api/auth/oidc/callback",
        public_origin(&headers, "http://localhost:60606")
    );
    let token_endpoint = discovery
        .get("token_endpoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    let probe = probe_client_secret(
        &state.http,
        token_endpoint,
        &client_id,
        &client_secret,
        &redirect_uri,
    )
    .await;
    let tested = probe
        .get("tested")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let valid = probe.get("valid").cloned().unwrap_or(Value::Null);

    if tested && valid == json!(false) {
        return Json(json!({
            "ok": false,
            "discoveryOk": true,
            "clientSecretTested": true,
            "clientSecretValid": false,
            "issuerUrl": issuer,
            "clientId": client_id,
            "scopes": scopes,
            "redirectUri": redirect_uri,
            "authorizationEndpoint": discovery.get("authorization_endpoint").cloned().unwrap_or(json!("")),
            "tokenEndpoint": discovery.get("token_endpoint").cloned().unwrap_or(json!("")),
            "jwksUri": discovery.get("jwks_uri").cloned().unwrap_or(json!("")),
            "error": format!(
                "Discovery loaded, but the client secret is not valid: {}",
                probe.get("message").and_then(Value::as_str).unwrap_or("")
            ),
        }))
        .into_response();
    }
    Json(json!({
        "ok": true,
        "discoveryOk": true,
        "clientSecretTested": tested,
        "clientSecretValid": valid,
        "issuerUrl": issuer,
        "clientId": client_id,
        "scopes": scopes,
        "redirectUri": redirect_uri,
        "authorizationEndpoint": discovery.get("authorization_endpoint").cloned().unwrap_or(json!("")),
        "tokenEndpoint": discovery.get("token_endpoint").cloned().unwrap_or(json!("")),
        "jwksUri": discovery.get("jwks_uri").cloned().unwrap_or(json!("")),
        "message": probe.get("message").cloned().unwrap_or(json!("")),
    }))
    .into_response()
}

/// `canAccessTestRoute()` — open when a password is not required, else a valid
/// dashboard session.
fn can_access_test(state: &AppState, headers: &HeaderMap) -> bool {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    if settings.get("requireLogin") == Some(&Value::Bool(false)) {
        return true;
    }
    cookie_value(headers, "auth_token")
        .and_then(|token| auth_core::get_dashboard_auth_session(&token, &state.jwt_key))
        .is_some()
}

/// `probeOidcClientSecret(...)` — a deliberately invalid code tells "secret
/// rejected" apart from "code rejected".
pub async fn probe_client_secret(
    client: &reqwest::Client,
    token_endpoint: &str,
    client_id: &str,
    client_secret: &str,
    redirect_uri: &str,
) -> Value {
    if client_secret.is_empty() {
        return json!({
            "tested": false,
            "valid": serde_json::Value::Null,
            "message": "No client secret was provided, so secret validation was skipped.",
        });
    }
    if token_endpoint.is_empty() {
        return json!({
            "tested": false,
            "valid": serde_json::Value::Null,
            "message": "The discovery document has no token endpoint.",
        });
    }
    let body = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", "__oidc_test_invalid_code__"),
        ("redirect_uri", redirect_uri),
        ("code_verifier", "__oidc_test_invalid_verifier__"),
    ];
    let res = client
        .post(token_endpoint)
        .timeout(std::time::Duration::from_secs(15))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .form(&body)
        .send()
        .await;
    let (ok, status, data) = match res {
        Ok(r) => {
            let status = r.status().as_u16();
            let ok = r.status().is_success();
            (
                ok,
                status,
                r.json::<Value>().await.unwrap_or_else(|_| json!({})),
            )
        }
        Err(e) => {
            return json!({
                "tested": true,
                "valid": serde_json::Value::Null,
                "message": e.to_string(),
            })
        }
    };
    let error = data
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let description = data
        .get("error_description")
        .or_else(|| data.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if ok {
        return json!({
            "tested": true,
            "valid": true,
            "message": "Client secret was accepted by the token endpoint.",
            "raw": data,
        });
    }
    if matches!(error.as_str(), "invalid_client" | "unauthorized_client")
        || (description.to_lowercase().contains("client")
            && ["invalid", "failed", "mismatch"]
                .iter()
                .any(|w| description.to_lowercase().contains(w)))
    {
        let message = if description.is_empty() {
            "Client secret is not valid.".to_string()
        } else {
            description
        };
        return json!({ "tested": true, "valid": false, "message": message, "raw": data });
    }
    if matches!(error.as_str(), "invalid_grant" | "invalid_code")
        || ["grant", "code"]
            .iter()
            .any(|w| description.to_lowercase().contains(w))
    {
        return json!({
            "tested": true,
            "valid": true,
            "message": "Client secret was accepted; the token exchange failed only because the test authorization code is invalid.",
            "raw": data,
        });
    }
    let message = if description.is_empty() {
        format!("Token endpoint responded with {status}")
    } else {
        description
    };
    json!({ "tested": true, "valid": serde_json::Value::Null, "message": message, "raw": data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256_of_the_verifier() {
        let (verifier, challenge) = pkce_pair();
        let expected =
            b64url(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()).as_ref());
        assert_eq!(challenge, expected);
        assert!(!verifier.contains('='));
    }

    #[test]
    fn authorization_url_pins_pkce_and_state() {
        let url = build_authorization_url(
            "https://idp.example.com/auth",
            "cid",
            "https://app/cb",
            "",
            "st",
            "no",
            "ch",
        )
        .unwrap();
        assert!(url.contains("response_type=code"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(
            url.contains("scope=openid+profile+email")
                || url.contains("scope=openid%20profile%20email")
        );
        assert!(url.contains("state=st"));
        assert!(url.contains("nonce=no"));
    }

    #[test]
    fn configuration_requires_all_three_fields() {
        let full = json!({
            "authMode": "both", "oidcIssuerUrl": "https://i/", "oidcClientId": "c",
            "oidcClientSecret": "s",
        });
        assert!(is_configured(&full));
        assert!(runtime_config(&full).is_some());
        let no_secret = json!({
            "authMode": "both", "oidcIssuerUrl": "https://i", "oidcClientId": "c",
            "oidcClientSecret": "",
        });
        assert!(!is_configured(&no_secret));
        let wrong_mode = json!({
            "authMode": "password", "oidcIssuerUrl": "https://i", "oidcClientId": "c",
            "oidcClientSecret": "s",
        });
        assert!(runtime_config(&wrong_mode).is_none());
    }

    #[test]
    fn public_origin_prefers_base_url_then_forwarded_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:20128"));
        assert_eq!(
            public_origin(&headers, "http://x"),
            "http://127.0.0.1:20128"
        );
        headers.insert(
            "x-forwarded-host",
            HeaderValue::from_static("app.example.com"),
        );
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(
            public_origin(&headers, "http://x"),
            "https://app.example.com"
        );
    }

    #[test]
    fn display_name_and_email_follow_the_source_order() {
        assert_eq!(
            display_name(&json!({ "preferred_username": "pu", "email": "e" })),
            "pu"
        );
        assert_eq!(display_name(&json!({ "email": "e" })), "e");
        assert_eq!(display_name(&json!({})), "OIDC user");
        assert_eq!(email(&json!({ "email": "e@x" })), "e@x");
        assert_eq!(email(&json!({})), "");
    }
}
