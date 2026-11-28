//! `src/app/api/auth/{login,logout,status}/route.js` (ADR-116).
//!
//! # The security-critical route
//!
//! `POST /api/auth/login` is where the lockout, the tunnel gate and the
//! default-password guard live. Both protections are preserved literally:
//!
//! * **Default password from a remote client gets no session token.** A fresh
//!   install's default is public (`123456`); issuing a JWT would let any remote
//!   caller authenticate and then `PATCH /api/settings` to disable auth
//!   (CVE-2026-56679 class). The route returns 403 `mustChangePassword` and sets
//!   no cookie. This is deliberate, and there is intentionally no remote
//!   self-service fix — the password must be changed locally or `INITIAL_PASSWORD`
//!   set before first launch.
//! * **Progressive lockout** keyed on the client IP from the peer token / socket,
//!   never from a client-rotatable header.

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Json;
use serde_json::{json, Map, Value};
use std::sync::Arc;

use auth_core::{
    client_ip, create_dashboard_auth_token, get_dashboard_auth_session, should_use_secure_cookie,
    SESSION_MAX_AGE_SEC,
};
use db_repos::settings::get_settings;

use crate::state::AppState;

/// `RESET_HINT`.
const RESET_HINT: &str =
    "Forgot password? Reset to default via 5Router CLI → Settings → Reset Password to Default.";

fn no_store(res: Response) -> Response {
    let mut res = res;
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// `isOidcConfigured`.
pub fn is_oidc_configured(settings: &Value) -> bool {
    let issuer = settings
        .get("oidcIssuerUrl")
        .and_then(Value::as_str)
        .map(|s| s.trim_end_matches('/'))
        .unwrap_or("");
    let id = settings
        .get("oidcClientId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let secret = settings
        .get("oidcClientSecret")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    !issuer.is_empty() && !id.is_empty() && !secret.is_empty()
}

/// `isSamlConfigured`.
pub fn is_saml_configured(settings: &Value) -> bool {
    let entry = settings
        .get("samlEntryPoint")
        .and_then(Value::as_str)
        .unwrap_or("");
    let cert = settings
        .get("samlCert")
        .and_then(Value::as_str)
        .unwrap_or("");
    !entry.is_empty() && !cert.is_empty()
}

fn str_field(settings: &Value, key: &str) -> String {
    settings
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `host` header host part, lowercased — `.split(":")[0]`.
fn host_part(headers: &http::HeaderMap) -> String {
    headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn url_hostname(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// `isTunnelRequest`.
fn is_tunnel_request(headers: &http::HeaderMap, settings: &Value) -> bool {
    let host = host_part(headers);
    let tunnel = str_field(settings, "tunnelUrl");
    let tailscale = str_field(settings, "tailscaleUrl");
    let tunnel_host = if tunnel.is_empty() {
        String::new()
    } else {
        url_hostname(&tunnel)
    };
    let tailscale_host = if tailscale.is_empty() {
        String::new()
    } else {
        url_hostname(&tailscale)
    };
    (!tunnel_host.is_empty() && host == tunnel_host)
        || (!tailscale_host.is_empty() && host == tailscale_host)
}

/// The login body: either `{password}` or an explicit "unparsable" marker.
async fn post_login(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let header_map = AppState::headers_of(&headers);
    let ip = client_ip(
        &header_map,
        "",
        Some(state.peer_token.as_str()),
        state.config.trust_proxy,
    );

    let lock = state
        .limiter
        .lock()
        .map(|mut l| l.check_lock(&ip, std::time::Instant::now()))
        .unwrap_or(auth_core::LockState {
            locked: false,
            retry_after: None,
        });
    if lock.locked {
        let retry = lock.retry_after.unwrap_or(0);
        return rate_limited(retry);
    }

    let parsed = body.map(|Json(v)| v);
    let password = parsed
        .as_ref()
        .and_then(|v| v.get("password"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let settings = match get_settings(&state.db, None) {
        Ok(s) => s,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response()
        }
    };

    // Tunnel/tailscale gate.
    if is_tunnel_request(&headers, &settings)
        && settings.get("tunnelDashboardAccess") != Some(&Value::Bool(true))
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Dashboard access via tunnel is disabled" })),
        )
            .into_response();
    }

    let stored_hash = settings
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // SSO-only mode blocks password login when the matching IdP is configured.
    let auth_mode = str_field(&settings, "authMode");
    if matches!(auth_mode.as_str(), "sso" | "saml" | "oidc") {
        let sso_type = {
            let s = str_field(&settings, "ssoType");
            if s.is_empty() {
                if auth_mode == "saml" {
                    "saml".to_string()
                } else {
                    "oidc".to_string()
                }
            } else {
                s
            }
        };
        if sso_type == "saml" && is_saml_configured(&settings) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Password login is disabled. Use SAML SSO sign in." })),
            )
                .into_response();
        }
        if sso_type == "oidc" && is_oidc_configured(&settings) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "Password login is disabled. Use OIDC sign in." })),
            )
                .into_response();
        }
    }

    let is_valid = if !stored_hash.is_empty() {
        identity::verify_hash(&password, &stored_hash)
    } else {
        password == state.config.initial_password
    };

    if is_valid {
        if let Ok(mut l) = state.limiter.lock() {
            l.record_success(&ip);
        }

        // Local iff the request carries the trusted-peer proof and is loopback.
        let is_local = state.peer_token.as_str()
            == header_map
                .get("x-5r-peer-token")
                .map(String::as_str)
                .unwrap_or("")
            && !header_map.contains_key("x-5r-via-proxy")
            && auth_core::peer::is_loopback_hostname(
                header_map
                    .get("x-5r-real-ip")
                    .map(String::as_str)
                    .unwrap_or(""),
            );

        let must_change = stored_hash.is_empty()
            && std::env::var("INITIAL_PASSWORD")
                .map(|v| v.is_empty())
                .unwrap_or(true)
            && !is_local;
        if must_change {
            // No cookie on purpose — see the module doc.
            let res = (
                StatusCode::FORBIDDEN,
                Json(json!({
                    "success": false,
                    "error": "Default password must be changed before remote access. Change it from the local machine (or set INITIAL_PASSWORD).",
                    "mustChangePassword": true
                })),
            )
                .into_response();
            return no_store(res);
        }

        let token = create_dashboard_auth_token(Map::new(), &state.jwt_key, now_secs());
        let secure = should_use_secure_cookie(
            state.config.force_secure_cookie,
            header_map.get("x-forwarded-proto").map(String::as_str),
        );
        let cookie = format!(
            "auth_token={token}; Path=/; HttpOnly; SameSite=lax; Max-Age={SESSION_MAX_AGE_SEC}{}",
            if secure { "; Secure" } else { "" }
        );
        let mut res = Json(json!({ "success": true, "mustChangePassword": false })).into_response();
        res.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("cookie is ASCII"),
        );
        return no_store(res);
    }

    let remaining = state
        .limiter
        .lock()
        .map(|mut l| l.record_fail(&ip, std::time::Instant::now()))
        .unwrap_or(0);
    let post_lock = state
        .limiter
        .lock()
        .map(|mut l| l.check_lock(&ip, std::time::Instant::now()))
        .unwrap_or(auth_core::LockState {
            locked: false,
            retry_after: None,
        });
    if post_lock.locked {
        return rate_limited(post_lock.retry_after.unwrap_or(0));
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": format!("Invalid password. {remaining} attempt(s) left before lockout."),
            "remainingBeforeLock": remaining
        })),
    )
        .into_response()
}

fn rate_limited(retry: u64) -> Response {
    let mut res = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "error": format!("Too many failed attempts. Try again in {retry}s. {RESET_HINT}"),
            "retryAfter": retry,
            "resetHint": RESET_HINT
        })),
    )
        .into_response();
    if let Ok(v) = retry.to_string().parse() {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// `POST /api/auth/logout` — clears `auth_token` and the three OIDC cookies.
async fn post_logout() -> Response {
    let mut res = Json(json!({ "success": true })).into_response();
    let cookies = [
        "auth_token=; Path=/; HttpOnly; SameSite=lax; Max-Age=0",
        "oidc_state=; Path=/; Max-Age=0",
        "oidc_nonce=; Path=/; Max-Age=0",
        "oidc_code_verifier=; Path=/; Max-Age=0",
    ];
    for c in cookies {
        if let Ok(v) = HeaderValue::from_str(c) {
            res.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    no_store(res)
}

/// `GET /api/auth/status`.
async fn get_status(
    State(state): State<Arc<AppState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    let cookies = AppState::cookies_of(&headers);
    let session = cookies
        .get("auth_token")
        .and_then(|t| get_dashboard_auth_session(t, &state.jwt_key));

    let Ok(settings) = get_settings(&state.db, None) else {
        return Json(status_defaults()).into_response();
    };

    let require_login = settings.get("requireLogin") != Some(&Value::Bool(false));
    let auth_mode = {
        let s = str_field(&settings, "authMode");
        if s.is_empty() {
            "password".into()
        } else {
            s
        }
    };
    let sso_type = {
        let s = str_field(&settings, "ssoType");
        if s.is_empty() {
            "oidc".into()
        } else {
            s
        }
    };

    let claim_str = |k: &str| -> String {
        session
            .as_ref()
            .and_then(|s| s.extra.get(k))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let claim_bool = |k: &str| -> bool {
        session
            .as_ref()
            .and_then(|s| s.extra.get(k))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };

    let oidc_name = claim_str("oidcName");
    let oidc_email = claim_str("oidcEmail");
    let saml_name = claim_str("samlName");
    let saml_email = claim_str("samlEmail");
    let saml = claim_bool("saml");
    let oidc = claim_bool("oidc");

    let display_name = if !saml_name.is_empty() {
        saml_name.clone()
    } else if !saml_email.is_empty() {
        saml_email.clone()
    } else if !oidc_name.is_empty() {
        oidc_name.clone()
    } else if !oidc_email.is_empty() {
        oidc_email.clone()
    } else if saml {
        "SAML user".into()
    } else if oidc {
        "OIDC user".into()
    } else {
        "Password user".into()
    };
    let login_method = if saml {
        "SAML"
    } else if oidc {
        "OIDC"
    } else {
        "Password"
    };

    let oidc_label = {
        let l = str_field(&settings, "oidcLoginLabel");
        let t = l.trim();
        if t.is_empty() {
            "Sign in with OIDC".to_string()
        } else {
            t.to_string()
        }
    };
    let saml_label = {
        let l = str_field(&settings, "samlLoginLabel");
        let t = l.trim();
        if t.is_empty() {
            "Sign in with SAML SSO".to_string()
        } else {
            t.to_string()
        }
    };

    Json(json!({
        "requireLogin": require_login,
        "authMode": auth_mode,
        "ssoType": sso_type,
        "oidcConfigured": is_oidc_configured(&settings),
        "oidcLoginLabel": oidc_label,
        "samlConfigured": is_saml_configured(&settings),
        "samlLoginLabel": saml_label,
        "hasPassword": !str_field(&settings, "password").is_empty(),
        "displayName": display_name,
        "loginMethod": login_method,
        "authenticated": session.is_some(),
        "oidcName": if oidc_name.is_empty() { Value::Null } else { json!(oidc_name) },
        "oidcEmail": if oidc_email.is_empty() { Value::Null } else { json!(oidc_email) },
        "oidcLogin": oidc,
        "samlName": if saml_name.is_empty() { Value::Null } else { json!(saml_name) },
        "samlEmail": if saml_email.is_empty() { Value::Null } else { json!(saml_email) },
        "samlLogin": saml,
    }))
    .into_response()
}

fn status_defaults() -> Value {
    json!({
        "requireLogin": true,
        "authMode": "password",
        "ssoType": "oidc",
        "oidcConfigured": false,
        "oidcLoginLabel": "Sign in with OIDC",
        "samlConfigured": false,
        "samlLoginLabel": "Sign in with SAML SSO",
        "hasPassword": false,
        "displayName": "Password user",
        "loginMethod": "Password",
        "authenticated": false,
        "oidcName": null,
        "oidcEmail": null,
        "oidcLogin": false,
        "samlName": null,
        "samlEmail": null,
        "samlLogin": false,
    })
}

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route("/api/auth/login", post(post_login))
        .route("/api/auth/logout", post(post_logout))
        .route("/api/auth/status", get(get_status))
        .route("/api/auth/reset-password", post(post_reset_password))
}

/// `POST /api/auth/reset-password` — clear the stored hash so the default applies.
///
/// The guard puts this path on `LOCAL_ONLY_PATHS`, so it is unreachable from the
/// LAN even when `requireLogin` is off. The default literal is never returned.
async fn post_reset_password(State(state): State<Arc<AppState>>) -> Response {
    match db_repos::settings::update_settings(&state.db, &json!({ "password": Value::Null }), None)
    {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_configured_requires_all_three() {
        assert!(is_oidc_configured(&json!({
            "oidcIssuerUrl": "https://idp.example.com/",
            "oidcClientId": "abc",
            "oidcClientSecret": "shh"
        })));
        assert!(!is_oidc_configured(&json!({
            "oidcIssuerUrl": "https://idp.example.com",
            "oidcClientId": "abc",
            "oidcClientSecret": "   "
        })));
        // Trailing slashes are trimmed before the emptiness check.
        assert!(!is_oidc_configured(&json!({"oidcIssuerUrl": "///"})));
    }

    #[test]
    fn saml_configured_needs_entry_and_cert() {
        assert!(is_saml_configured(
            &json!({"samlEntryPoint": "https://idp", "samlCert": "MIIC"})
        ));
        assert!(!is_saml_configured(
            &json!({"samlEntryPoint": "https://idp"})
        ));
    }

    #[test]
    fn tunnel_host_matching() {
        let mut h = http::HeaderMap::new();
        h.insert(header::HOST, "tunnel.example.com:443".parse().unwrap());
        let settings = json!({"tunnelUrl": "https://tunnel.example.com", "tailscaleUrl": ""});
        assert!(is_tunnel_request(&h, &settings));
        h.insert(header::HOST, "localhost:20128".parse().unwrap());
        assert!(!is_tunnel_request(&h, &settings));
    }

    #[test]
    fn url_hostname_strips_scheme_and_port() {
        assert_eq!(
            url_hostname("https://a.example.com:8443/x"),
            "a.example.com"
        );
        assert_eq!(url_hostname("a.example.com"), "a.example.com");
    }
}
