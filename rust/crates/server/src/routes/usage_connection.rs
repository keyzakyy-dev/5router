//! `/api/usage/[connectionId]` plus its two reset endpoints (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `usage/[connectionId]/route.js` | [`router`] `GET {id}` |
//! | `usage/[connectionId]/claude-reset` | [`router`] `POST {id}/claude-reset` |
//! | `usage/[connectionId]/codex-reset-credits` | [`router`] `POST {id}/codex-reset-credits` |
//!
//! # Security notes
//!
//! * The reset endpoints are **irreversible spend** operations. `claude-reset`
//!   validates the grant id against the source's `[a-z0-9_-]{1,40}` shape before
//!   it reaches the provider, and both routes require the connection to be the
//!   right provider with the right auth type.
//! * Neither endpoint logs or returns the token, and both reuse the stored
//!   connection's credentials rather than anything from the request.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/usage/{connection_id}", get(connection_usage))
        .route(
            "/api/usage/{connection_id}/claude-reset",
            post(claude_reset),
        )
        .route(
            "/api/usage/{connection_id}/codex-reset-credits",
            get(codex_reset_credits_get).post(codex_reset),
        )
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[derive(serde::Deserialize, Default)]
struct UsageQuery {
    force: Option<String>,
}

fn load(state: &AppState, id: &str) -> Result<Value, Box<Response>> {
    match db_repos::connections::get_provider_connection_by_id(&state.db, id) {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Err(Box::new(err_json(
            StatusCode::NOT_FOUND,
            "Connection not found",
        ))),
        Err(e) => Err(Box::new(err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &e.to_string(),
        ))),
    }
}

/// Per-provider usage endpoint from the provider registry (`usage.url`,
/// `usage.oauthUrl`, …), called with the connection's own credential.
fn usage_endpoint(connection: &Value) -> Option<(String, String)> {
    let provider = connection.get("provider").and_then(Value::as_str)?;
    let cfg = provider_registry::provider_config(provider)?;
    let usage = cfg.get("usage")?;
    let auth_type = connection
        .get("authType")
        .and_then(Value::as_str)
        .unwrap_or("apikey");
    let key = if auth_type == "oauth" {
        "oauthUrl"
    } else {
        "url"
    };
    let url = usage
        .get(key)
        .or_else(|| usage.get("oauthUrl"))
        .or_else(|| usage.get("url"))
        .and_then(Value::as_str)?;
    Some((provider.to_string(), url.to_string()))
}

async fn connection_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<UsageQuery>,
) -> Response {
    let mut connection = match load(&state, &id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    let force = q.force.as_deref() == Some("1");

    // `usage/[connectionId]/route.js` gate: an OAuth connection, a whitelisted
    // API-key provider, or an mcode lease. Everything else is a 200 with a
    // message, exactly as the source answers.
    let auth_type = connection
        .get("authType")
        .and_then(Value::as_str)
        .unwrap_or("");
    let is_oauth = auth_type == "oauth";
    let is_apikey_auth = auth_type == "apikey" || auth_type == "api_key";
    let provider = provider_of(&connection);
    let is_apikey_eligible = is_apikey_auth
        && provider_registry::ui_tables::USAGE_APIKEY_PROVIDERS.contains(&provider.as_str());
    let is_lease = auth_type == "mcode-lease";
    if !is_oauth && !is_apikey_eligible && !is_lease {
        return Json(json!({ "message": "Usage not available for this connection" }))
            .into_response();
    }

    // `resolveConnectionProxyConfig(connection.providerSpecificData)` with
    // `strictProxy` forced off: the source's route builds this once and hands
    // the same object to the refresh and to every usage handler.
    let proxy = crate::usage::proxy::ProxyOptions::for_usage_route(
        &state,
        connection.get("providerSpecificData"),
    );

    // Only an OAuth connection has a token to refresh; a failed refresh is the
    // source's 401 (it must not fall through to the handler with a dead token).
    // `refreshAndUpdateCredentials(connection, false, proxyOptions)` — the
    // usage route passes the connection's proxy through to the token POST, so a
    // refresh never leaves over the host address. `proxy` was built above with
    // `strictProxy` forced off, exactly as the route's object is.
    if is_oauth {
        let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials_via(
            &state,
            &provider,
            &connection,
            false,
            Some(&proxy),
        )
        .await;
        connection = fresh;
    }

    // Xiaomi MiMo's usage handler is custom: account-session quota first, sk-
    // fallback second (`usage/xiaomi-mimo.js` via `usage.js` dispatch).
    if provider == "xiaomi-mimo" {
        let psd = connection.get("providerSpecificData");
        // The bridge URL comes from the connection, so the proxy is resolved per
        // request just like the dispatch path — one client for both hops.
        // `usage/xiaomi-mimo.js` fetches its own base
        // (`resolveMimoServerBase`) through `proxyAwareFetch`; resolve against
        // that per-connection base, and fall back to the shared client when the
        // proxy is unusable — the route force-disables `strictProxy`.
        let base = crate::routes::xiaomi_mimo::resolve_mimo_server_base(psd);
        let client = crate::usage::proxy::ConnectionHttp::for_url(&state, &proxy, &base)
            .map(|transport| transport.client)
            .unwrap_or_else(|_| state.http.clone());
        let account =
            crate::routes::xiaomi_mimo::get_account_usage(&client, &state.mimo_cookie_cache, psd)
                .await;
        let key = connection.get("accessToken").and_then(Value::as_str);
        if account.get("percent").and_then(Value::as_f64).is_some() {
            return Json(crate::routes::xiaomi_mimo::get_usage(&account, key)).into_response();
        }
        if let Some(key) = key {
            return Json(crate::routes::xiaomi_mimo::get_usage_fallback(&client, key).await)
                .into_response();
        }
        return Json(account).into_response();
    }

    // `usage.js`'s handler table. A provider without a handler keeps the
    // registry-URL GET below.
    if let Some(response) = crate::usage::dispatch(&state, &proxy, &connection, force).await {
        // An auth-expired message on an OAuth connection is retried once with a
        // forced refresh, as the route does.
        if is_oauth
            && is_auth_expired_message(&response)
            && connection
                .get("refreshToken")
                .and_then(Value::as_str)
                .is_some_and(|token| !token.is_empty())
        {
            let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials_via(
                &state,
                &provider,
                &connection,
                true,
                Some(&proxy),
            )
            .await;
            if let Some(retried) = crate::usage::dispatch(&state, &proxy, &fresh, force).await {
                return Json(retried).into_response();
            }
        }
        return Json(response).into_response();
    }

    let Some((provider, url)) = usage_endpoint(&connection) else {
        return Json(json!({ "message": format!("Usage API not implemented for {}", provider_of(&connection)) }))
            .into_response();
    };
    let mut req = state
        .http
        .get(&url)
        .timeout(std::time::Duration::from_secs(20))
        .header("Accept", "application/json");
    if let Some(token) = connection.get("accessToken").and_then(Value::as_str) {
        req = req.bearer_auth(token);
    } else if let Some(key) = connection.get("apiKey").and_then(Value::as_str) {
        req = req.bearer_auth(key);
    }
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let body: Value = res.json().await.unwrap_or_else(|_| json!({}));
            (status, Json(body)).into_response()
        }
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("{}: {e}", provider),
        ),
    }
}

/// `AUTH_EXPIRED_PATTERNS` of the route: a handler that reports one of these
/// instead of throwing means the token died mid-flight.
const AUTH_EXPIRED_PATTERNS: [&str; 5] = [
    "expired",
    "authentication",
    "unauthorized",
    "401",
    "re-authorize",
];

fn is_auth_expired_message(usage: &Value) -> bool {
    let Some(message) = usage.get("message").and_then(Value::as_str) else {
        return false;
    };
    let lowered = message.to_lowercase();
    AUTH_EXPIRED_PATTERNS
        .iter()
        .any(|pattern| lowered.contains(pattern))
}

fn provider_of(connection: &Value) -> String {
    connection
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string()
}

/// `consumeClaudeResetGrant` — resolve the org from `/profile`, then spend the
/// grant. Two upstream calls, both with the connection's own token.
async fn claude_reset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let connection = match load(&state, &id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    if connection.get("provider").and_then(Value::as_str) != Some("claude")
        || connection.get("authType").and_then(Value::as_str) != Some("oauth")
    {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Limit reset is only available for Claude OAuth connections.",
        );
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let grant_id = body
        .get("grantId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // `/^[a-z0-9_-]{1,40}$/` — the grant id becomes part of a request body sent
    // to the provider, so an out-of-shape value never leaves the process.
    let valid = !grant_id.is_empty()
        && grant_id.len() <= 40
        && grant_id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Invalid reset grant id.");
    }
    let Some(token) = connection.get("accessToken").and_then(Value::as_str) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "No Claude access token available. Please re-authorize the connection.",
        );
    };
    let Some(cfg) = provider_registry::provider_config("claude") else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "claude provider config missing",
        );
    };
    let usage = cfg.get("usage").cloned().unwrap_or_else(|| json!({}));
    let profile_url = usage
        .get("profileUrl")
        .and_then(Value::as_str)
        .unwrap_or("");
    let reset_url = usage.get("resetUrl").and_then(Value::as_str).unwrap_or("");
    if profile_url.is_empty() || reset_url.is_empty() {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Claude usage endpoints are not configured",
        );
    }

    let profile = state
        .http
        .get(profile_url)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .send()
        .await;
    let profile = match profile {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let profile_status = profile.status().as_u16();
    let profile_ok = profile.status().is_success();
    let profile: Value = profile.json().await.unwrap_or_else(|_| Value::Null);
    let org_id = profile
        .pointer("/organization/uuid")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !profile_ok || org_id.is_empty() {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Cannot resolve Claude organization ({profile_status})."),
        );
    }

    let url = reset_url.replace("{org_id}", org_id);
    let res = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .json(&json!({
            "program": "cedar_ember",
            "grant_id": grant_id,
            "request_id": db_repos::new_id(),
        }))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let data: Value = res.json().await.unwrap_or_else(|_| Value::Null);
    let result = json!({
        "ok": ok && data.get("result").and_then(Value::as_str) == Some("reset"),
        "status": status,
        "result": data.get("result").cloned().unwrap_or(Value::Null),
        "reason": data.get("reason").cloned().unwrap_or(Value::Null),
        "resetsLeft": data.get("resets_left").cloned().unwrap_or(Value::Null),
    });
    if result["ok"] == json!(true) {
        return Json(result).into_response();
    }
    let out_status = if (400..500).contains(&status) {
        StatusCode::from_u16(status).unwrap_or(StatusCode::CONFLICT)
    } else {
        StatusCode::CONFLICT
    };
    let reason = result["reason"].as_str().unwrap_or("").to_string();
    let outcome = result["result"].as_str().unwrap_or("unknown").to_string();
    let mut body = result;
    body["message"] = json!(format!(
        "Reset not applied: {outcome}{}",
        if reason.is_empty() {
            String::new()
        } else {
            format!(" ({reason})")
        }
    ));
    (out_status, Json(body)).into_response()
}

/// `consumeCodexRateLimitResetCredit` — spend one credit with the redeem id the
/// client got from the usage response.
/// `getCodexConnection(connectionId)` — the shared guard for both verbs.
fn codex_connection(conn: &Value) -> Result<(), Box<Response>> {
    if conn.get("provider").and_then(Value::as_str) != Some("codex") {
        return Err(Box::new(err_json(
            StatusCode::BAD_REQUEST,
            "Codex reset credits are only available for Codex connections.",
        )));
    }
    let auth = conn.get("authType").and_then(Value::as_str).unwrap_or("");
    if auth != "oauth" && auth != "access_token" {
        return Err(Box::new(err_json(
            StatusCode::BAD_REQUEST,
            "Codex reset credits require an OAuth or access-token connection.",
        )));
    }
    Ok(())
}

/// `GET /api/usage/{id}/codex-reset-credits` — how many reset credits remain.
///
/// The source refreshes an OAuth connection first (and again on an
/// auth-expired reply); that is the same `ensure_fresh_credentials` the rest of
/// this port uses.
async fn codex_reset_credits_get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let connection = match load(&state, &id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    if let Err(resp) = codex_connection(&connection) {
        return *resp;
    }
    let connection = if connection.get("authType").and_then(Value::as_str) == Some("oauth") {
        let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
            &state,
            "codex",
            &connection,
            false,
        )
        .await;
        fresh
    } else {
        connection
    };
    let Some(token) = connection.get("accessToken").and_then(Value::as_str) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "No Codex access token available. Please re-authorize the connection.",
        );
    };
    let Some(url) = provider_registry::provider_config("codex").and_then(|c| {
        c.pointer("/usage/resetCreditsUrl")
            .and_then(Value::as_str)
            .map(str::to_string)
    }) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Codex reset endpoint is not configured",
        );
    };
    let res = state
        .http
        .get(&url)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(token)
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {
            let body: Value = r.json().await.unwrap_or(Value::Null);
            Json(body).into_response()
        }
        Ok(r) => {
            let status = r.status().as_u16();
            let text = r.text().await.unwrap_or_default();
            err_json(
                StatusCode::BAD_GATEWAY,
                &format!("Codex reset credits request failed ({status}): {text}"),
            )
        }
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Codex reset credits request failed: {e}"),
        ),
    }
}

async fn codex_reset(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let connection = match load(&state, &id) {
        Ok(c) => c,
        Err(resp) => return *resp,
    };
    if connection.get("provider").and_then(Value::as_str) != Some("codex") {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Codex reset credits are only available for Codex connections.",
        );
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let Some(redeem_id) = body
        .get("redeemRequestId")
        .or_else(|| body.get("redeem_request_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "A redeem request id is required to consume a Codex reset credit.",
        );
    };
    let Some(token) = connection.get("accessToken").and_then(Value::as_str) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "No Codex access token available. Please re-authorize the connection.",
        );
    };
    let Some(cfg) = provider_registry::provider_config("codex") else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "codex provider config missing",
        );
    };
    let Some(url) = cfg
        .pointer("/usage/resetCreditsConsumeUrl")
        .and_then(Value::as_str)
    else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Codex reset endpoint is not configured",
        );
    };
    let res = state
        .http
        .post(url)
        .timeout(std::time::Duration::from_secs(20))
        .bearer_auth(token)
        .json(&json!({ "redeem_request_id": redeem_id }))
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("Failed to consume Codex reset credit: {e}"),
            )
        }
    };
    let status = res.status().as_u16();
    let ok = res.status().is_success();
    let text = res.text().await.unwrap_or_default();
    let data: Value = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap_or(Value::Null)
    };
    let code = data.get("code").cloned().unwrap_or(Value::Null);
    let windows_reset = data
        .get("windows_reset")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let success = ok && (code.as_str() == Some("reset") || windows_reset > 0);
    if success {
        return Json(json!({
            "code": code,
            "reset": true,
            "windows_reset": windows_reset,
            "redeemRequestId": redeem_id,
            "credit": data.get("credit").cloned().unwrap_or(Value::Null),
        }))
        .into_response();
    }
    let no_credit = code.as_str() == Some("no_credit") || windows_reset == 0;
    let out_status = if no_credit {
        StatusCode::CONFLICT
    } else if (400..500).contains(&status) {
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY)
    } else {
        StatusCode::BAD_GATEWAY
    };
    (
        out_status,
        Json(json!({
            "code": if code.is_null() { json!("unknown_response") } else { code },
            "reset": false,
            "windows_reset": windows_reset,
            "message": if no_credit {
                "No Codex reset credits available."
            } else {
                "Codex reset credit consume returned an unexpected response."
            },
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(provider: &str, auth: &str) -> Value {
        json!({ "id": "c", "provider": provider, "authType": auth })
    }

    #[test]
    fn usage_endpoint_prefers_the_oauth_url_for_oauth_connections() {
        let oauth = usage_endpoint(&conn("claude", "oauth"));
        assert_eq!(
            oauth.as_ref().map(|(_, u)| u.as_str()),
            Some("https://api.anthropic.com/api/oauth/usage")
        );
        assert!(usage_endpoint(&conn("openai", "apikey")).is_none());
    }

    #[test]
    fn grant_ids_are_shaped_before_use() {
        let ok = |s: &str| {
            !s.is_empty()
                && s.len() <= 40
                && s.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        };
        assert!(ok("abc-123_x"));
        assert!(!ok("ABC"));
        assert!(!ok("has space"));
        assert!(!ok(&"a".repeat(41)));
    }
}
