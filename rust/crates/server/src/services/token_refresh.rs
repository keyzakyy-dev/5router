//! `refreshTokenByProvider` — the network half of credential refresh (ADR-144).
//!
//! The registry declares each provider's OAuth endpoint; this module builds the
//! refresh request from it and returns the raw token response. Merging and
//! persisting are the caller's job (`token-refresh-core` +
//! `update_provider_connection`), so the same function serves the scheduler and
//! any request path that needs a token mid-call.
//!
//! # What is deliberately not here
//!
//! Providers whose refresh is not a plain OAuth POST — Vertex's service-account
//! JWT minting, Copilot's token exchange, Kiro's `external_idp` — are answered
//! with a clear error rather than a half-implementation. Each needs its own
//! signing/exchange step and is tracked separately.
//!
//! # Security notes
//!
//! * A refresh request carries the client secret and the refresh token in the
//!   POST body; nothing is appended to a URL that could land in a log.
//! * An error response's body is bounded before it is returned, so a provider
//!   that reflects the request cannot leak a token through an error message.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::state::AppState;

/// Providers whose refresh URL comes from `OAUTH_ENDPOINTS`, not the registry —
/// the vertex SA lane mints its own JWT against the Google token endpoint.
const GOOGLE_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// `refreshTokenByProvider(provider, credentials)` — the raw token response.
///
/// An unrecoverable error comes back as `{"error": "..."}` so the caller's
/// merge step can recognise it; a transport failure is an `Err`.
pub async fn refresh_token_by_provider(
    state: &Arc<AppState>,
    provider: &str,
    credentials: &Value,
) -> Result<Value, String> {
    refresh_token_by_provider_via(state, provider, credentials, None).await
}

/// The proxied form: `executor.refreshCredentials(credentials, console, proxyOptions)`
/// in the usage route, which passes the connection's own proxy so a refresh
/// never leaves over the host address. The chat lane calls the plain form —
/// `checkAndRefreshToken(provider, credentials)` passes no proxy in the source.
pub async fn refresh_token_by_provider_via(
    state: &Arc<AppState>,
    provider: &str,
    credentials: &Value,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> Result<Value, String> {
    let resolved = crate::chat::accounts::resolve_provider_id(provider);
    match resolved.as_str() {
        // The three lanes the source routes to dedicated handlers
        // (`tokenRefresh.js` REFRESH_HANDLERS): github is the generic form
        // refresh without a required secret, kiro picks one of three branches
        // off `providerSpecificData.authMethod`, and vertex mints a JWT from
        // the service-account key.
        "kiro" => return refresh_kiro_token(state, credentials).await,
        "vertex" | "vertex-partner" => return refresh_vertex_token(state, credentials).await,
        _ => {}
    }

    let Some(endpoint) = oauth_core::token_endpoint_for(&resolved) else {
        return Err(format!("No token endpoint for provider: {resolved}"));
    };
    // Overridable only by tests (`test-hooks`), and only for a provider the
    // registry already declares — production always uses the registry URL.
    #[cfg(any(test, feature = "test-hooks"))]
    let endpoint = match crate::test_hooks::token_url() {
        Some(url) if !url.is_empty() => oauth_core::TokenEndpoint {
            token_url: url,
            ..endpoint
        },
        _ => endpoint,
    };
    dedup_by_refresh_token(&resolved, credentials, || {
        refresh_with_endpoint(state, &resolved, credentials, endpoint.clone(), proxy)
    })
    .await
}

/// TTL of a reused refresh result — `REFRESH_RESULT_TTL_MS` in
/// `open-sse/services/tokenRefresh/dedup.js`.
const REFRESH_DEDUP_TTL: Duration = Duration::from_secs(10);

/// `dedupRefresh(provider, oldToken, fn)` — reuse one refresh per token.
///
/// # Why the per-connection lock is not enough
///
/// `create_provider_connection` de-dupes OAuth rows on (email, account id), but
/// bulk import and re-import can still produce **two connections holding the
/// same refresh token** ("access_token: never dedup — the user manages
/// duplicates by hand", `db-repos/src/connections.rs`). Both rows then have
/// different connection ids, so [`lock_for`] hands them different locks and
/// both POST the same token. A provider that rotates on every refresh (OpenAI,
/// xAI) accepts the first and answers `invalid_grant` to the second, revoking
/// the session — the exact failure the source's token-keyed cache prevents.
///
/// # Contract (mirrors the source)
///
/// * a concurrent call for the same token waits, then reuses the result if it
///   is newer than 10 s — no second POST, no re-sent rotated token;
/// * only `Ok` results are cached; an `Err` (a transport failure, which the
///   source throws and does not cache) is left out, so the next caller retries.
static REFRESH_DEDUP: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (Value, std::time::Instant)>>,
> = std::sync::OnceLock::new();

fn refresh_dedup(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (Value, std::time::Instant)>> {
    REFRESH_DEDUP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

async fn dedup_by_refresh_token<F, Fut>(
    provider: &str,
    credentials: &Value,
    refresh: F,
) -> Result<Value, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let Some(token) = credentials
        .get("refreshToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return refresh().await;
    };
    // `tok:` keeps this out of the per-connection key space above.
    let key = format!("tok:{provider}:{token}");

    // One waiter at a time per token; a token with no credential is not cached.
    let lock = lock_for(&key);
    let guard = lock.lock().await;

    let cached = {
        let mut map = refresh_dedup().lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        map.retain(|_, (_, at)| now.duration_since(*at) < REFRESH_DEDUP_TTL);
        map.get(&key).map(|(v, _)| v.clone())
    };
    let result = match cached {
        Some(v) => Ok(v),
        None => {
            let fresh = refresh().await;
            if let Ok(v) = &fresh {
                refresh_dedup()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key.clone(), (v.clone(), std::time::Instant::now()));
            }
            fresh
        }
    };

    drop(guard);
    drop(lock);
    release_lock(&key);
    result
}

async fn refresh_with_endpoint(
    state: &Arc<AppState>,
    resolved: &str,
    credentials: &Value,
    endpoint: oauth_core::TokenEndpoint,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> Result<Value, String> {
    let Some(refresh_token) = credentials
        .get("refreshToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return Err(format!("No refresh token for provider: {resolved}"));
    };

    let grant = oauth_core::TokenGrant::RefreshToken { refresh_token };
    let (content_type, body_value) = oauth_core::token_request(&endpoint, &grant, &[]);
    // The body is a JSON value; `form`-encoded endpoints want `x-www-form-urlencoded`.
    let body = match body_value {
        Value::String(s) => s,
        other => serde_json::to_string(&other).unwrap_or_default(),
    };

    post_token_request_via(state, &endpoint.token_url, &content_type, &body, proxy).await
}

/// One upstream token POST + the shared response mapping.
///
/// A non-2xx comes back as `{"error": ...}` (not `Err`) so the caller's merge
/// step can classify it; a transport failure is an `Err`. The error body is
/// bounded before it is returned, so a provider that reflects the request
/// cannot leak a token through an error message.
async fn post_token_request(
    state: &Arc<AppState>,
    url: &str,
    content_type: &str,
    body: &str,
) -> Result<Value, String> {
    post_token_request_via(state, url, content_type, body, None).await
}

/// The proxied form. `proxyAwareFetch` also honours `vercelRelayUrl`, but a
/// token endpoint is never relayed by the source's usage route (it resolves the
/// proxy from the connection and posts directly), so only the proxy branch runs.
async fn post_token_request_via(
    state: &Arc<AppState>,
    url: &str,
    content_type: &str,
    body: &str,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> Result<Value, String> {
    let client = match proxy {
        Some(proxy) => proxy
            .client(url)
            .map_err(|e| format!("refresh transport refused: {e}"))?
            .unwrap_or_else(|| state.http.clone()),
        None => state.http.clone(),
    };
    let send = |client: reqwest::Client| {
        let body = body.to_owned();
        let content_type = content_type.to_string();
        let url = url.to_string();
        async move {
            client
                .post(&url)
                .timeout(Duration::from_secs(30))
                .header(axum::http::header::CONTENT_TYPE, content_type)
                .header(axum::http::header::ACCEPT, "application/json")
                .body(body)
                .send()
                .await
        }
    };
    let res = match send(client.clone()).await {
        Ok(res) => res,
        // `proxyFetch.js` catches a proxy failure and replays the request
        // direct unless `strictProxy` is set. The usage route forces that flag
        // off, so a dead pool must not cost the refresh.
        Err(proxy_error) => {
            let strict = proxy.is_some_and(|p| p.strict);
            if proxy.is_none() || strict {
                return Err(proxy_error.to_string());
            }
            send(state.http.clone()).await.map_err(|e| e.to_string())?
        }
    };

    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        // Bounded: a provider sometimes echoes the request back.
        let bounded: String = text.chars().take(500).collect();
        return Ok(json!({
            "error": format!("refresh failed ({})", status.as_u16()),
            "errorDescription": bounded,
            "status": status.as_u16(),
        }));
    }
    let raw: Value = serde_json::from_str(&text)
        .map_err(|_| format!("refresh returned non-JSON ({})", status.as_u16()))?;
    Ok(token_response_to_credentials(&raw))
}

/// The OAuth wire shape (`access_token`, `expires_in`, ...) → the app's
/// credential fields (`accessToken`, `expiresIn`, ...).
///
/// The source's per-provider refresh handlers already return the camelCase
/// form, and `mergeRefreshedCredentials` reads only that; handing it the raw
/// body would silently drop every refreshed token.
fn token_response_to_credentials(raw: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for (from, to) in [
        ("access_token", "accessToken"),
        ("refresh_token", "refreshToken"),
        ("id_token", "idToken"),
        ("expires_in", "expiresIn"),
    ] {
        if let Some(v) = raw.get(from).filter(|v| !v.is_null()) {
            out.insert(to.into(), v.clone());
        }
    }
    // Anything provider-specific the response carried (project ids, scopes)
    // passes through under its own name.
    if let Some(map) = raw.as_object() {
        for (k, v) in map {
            if !matches!(
                k.as_str(),
                "access_token" | "refresh_token" | "id_token" | "expires_in" | "token_type"
            ) {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(out)
}

/// Per-connection refresh locks — the Rust port of `refreshLocks` in
/// `open-sse/services/oauthCredentialManager.js`.
///
/// # Why a lock at all
///
/// OpenAI and xAI **rotate the refresh token on every refresh** (`tokenRefresh.js`
/// on OpenAI, `chatCore.js:453` on xAI/grok-cli). Two refreshes racing with the
/// same refresh token make the second one reuse a token the first already
/// consumed, and the provider answers `invalid_grant` — which revokes the whole
/// session and logs the account out. The scheduler and the request path can both
/// reach a connection at the same moment, so they must serialize per connection.
///
/// # Lifecycle
///
/// The map holds one `Arc<tokio::sync::Mutex<()>>` per `provider:connectionId`.
/// An entry is removed only when `Arc::strong_count == 1`, i.e. while the map is
/// the only holder — checked under the same map mutex that `lock_for` uses to
/// clone, so a thread that has already cloned the `Arc` (and will therefore
/// count as a waiter) can never lose its lock to a concurrent cleanup. Two
/// different mutexes for one key are consequently impossible while a waiter
/// exists, and the map cannot grow past the number of live connections.
static REFRESH_LOCKS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
> = std::sync::OnceLock::new();

fn refresh_locks(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    REFRESH_LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// `getRefreshLockKey(provider, credentials)` — `provider:connectionId`.
///
/// The stable id is `connectionId || id || email || name || <refresh-token tail>`,
/// in the source's order. The token tail is the last resort: two connections
/// that share one refresh token *are* the same session, so serializing them is
/// what protects the rotation.
fn refresh_lock_key(provider: &str, credentials: &Value) -> String {
    let id = credentials
        .get("connectionId")
        .or_else(|| credentials.get("id"))
        .or_else(|| credentials.get("email"))
        .or_else(|| credentials.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            credentials
                .get("refreshToken")
                .and_then(Value::as_str)
                .map(|t| {
                    t.chars()
                        .rev()
                        .take(16)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect()
                })
        })
        .unwrap_or_else(|| "default".to_string());
    format!("{provider}:{id}")
}

/// The lock for one key, creating it on first use.
fn lock_for(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut map = refresh_locks().lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Drop the entry if nobody else holds or waits on it.
fn release_lock(key: &str) {
    let mut map = refresh_locks().lock().unwrap_or_else(|e| e.into_inner());
    if map
        .get(key)
        .map(|arc| Arc::strong_count(arc) == 1)
        .unwrap_or(false)
    {
        map.remove(key);
    }
}

/// `checkAndRefreshToken(provider, credentials)` — the shared pre-request step.
///
/// Returns credentials that are fresh enough for the upstream call:
///
/// * nothing to do (no expiry, an API key, or still outside the refresh lead) →
///   the input is returned unchanged and `refreshed` is `false`;
/// * a refresh succeeds → the merged record, which is **also written back** to
///   the connection row so the next request and the dashboard see the rotated
///   token, and `refreshed` is `true`;
/// * a refresh fails or is unsupported → the input, unchanged. Fail-open is the
///   source's rule: a refresh error must not turn a call that might still work
///   into a hard failure.
///
/// `force` mirrors `checkAndRefreshToken(..., { force: true })`: it refreshes
/// even when the stored expiry looks right, which is what a 401/403 retry needs.
///
/// # Serialization
///
/// Everything from the decision to the write-back happens under the connection's
/// refresh lock, and the credentials are **re-read from the database after the
/// lock is acquired** — never from the caller's snapshot taken before waiting.
/// That is what stops a waiter from re-sending a refresh token a prior holder
/// already rotated away.
pub async fn ensure_fresh_credentials(
    state: &Arc<AppState>,
    provider: &str,
    credentials: &Value,
    force: bool,
) -> (Value, bool) {
    run_locked(state, provider, credentials, force, None).await
}

/// The proxied form, for the usage route
/// (`refreshAndUpdateCredentials(connection, force, proxyOptions)`). Chat keeps
/// the plain form, matching `checkAndRefreshToken(provider, credentials)`.
pub async fn ensure_fresh_credentials_via(
    state: &Arc<AppState>,
    provider: &str,
    credentials: &Value,
    force: bool,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> (Value, bool) {
    run_locked(state, provider, credentials, force, proxy).await
}

/// Take the connection's lock, re-read its row, run the decision + refresh + the
/// write-back, and release the lock on every path — success, error, a dropped
/// future (a waiting `lock().await` or the body cancelled by `select!`) and
/// panic (the guard drops during unwind).
async fn run_locked(
    state: &Arc<AppState>,
    provider: &str,
    credentials: &Value,
    force: bool,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> (Value, bool) {
    let key = refresh_lock_key(provider, credentials);
    let lock = lock_for(&key);
    let guard = lock.lock().await;

    let result = refresh_locked(state, provider, credentials, force, proxy).await;

    drop(guard);
    drop(lock);
    release_lock(&key);
    result
}

/// The body of [`ensure_fresh_credentials`], run while holding the lock.
async fn refresh_locked(
    state: &Arc<AppState>,
    provider: &str,
    passed_in: &Value,
    force: bool,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> (Value, bool) {
    let (next, changed) = refresh_locked_oauth(state, provider, passed_in, force, proxy).await;
    if crate::chat::accounts::resolve_provider_id(provider) != "github" {
        return (next, changed);
    }
    // §2 of `checkAndRefreshToken` runs for every github call, after §1 and
    // whether or not §1 refreshed anything: a Copilot connection has no
    // refreshToken, so its OAuth lane is a no-op and only this mint can keep
    // `api.githubcopilot.com` authenticated.
    match refresh_copilot_token_locked(state, &next, proxy).await {
        Some((with_copilot, copilot_changed)) => (with_copilot, changed || copilot_changed),
        None => (next, changed),
    }
}

/// §1 of `checkAndRefreshToken` — the OAuth access-token lane.
async fn refresh_locked_oauth(
    state: &Arc<AppState>,
    provider: &str,
    passed_in: &Value,
    force: bool,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> (Value, bool) {
    // Re-read under the lock: a waiter must see whatever a prior holder wrote,
    // not the snapshot it took before blocking.
    let latest = reload_connection(state, passed_in).unwrap_or_else(|| passed_in.clone());
    let now = now_ms_i64();

    // Someone else refreshed while we waited: their result is newer than ours,
    // so use it instead of rotating the token a second time.
    if let Some(fresh) = if_rotated_by_peer(passed_in, &latest) {
        return (fresh, true);
    }

    // A forced waiter whose snapshot predates a peer's refresh must not re-issue
    // the old refresh token: adopt the row the peer wrote and stop. The peer's
    // access token is exactly what the 401/403 retry needs.
    if refreshed_after(passed_in, &latest) {
        return (latest, true);
    }
    if !force && !token_refresh_core::should_refresh_credentials(provider, &latest, now) {
        return (latest, false);
    }
    // A connection can refresh if it holds a refresh token, or — for Vertex —
    // a service-account JSON whose mint is a refresh (`vertexRefreshHandler`
    // returns null for every other shape, ADC included).
    let has_refresh = latest
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty())
        || (matches!(
            crate::chat::accounts::resolve_provider_id(provider).as_str(),
            "vertex" | "vertex-partner"
        ) && vertex_executor_core::parse_service_account(
            latest.get("apiKey").and_then(Value::as_str),
        )
        .is_some());
    // An API-key connection has nothing to refresh; a forced call there is a
    // no-op rather than a pointless upstream round trip.
    if !has_refresh {
        return (latest, false);
    }

    match refresh_token_by_provider_via(state, provider, &latest, proxy).await {
        Ok(refreshed) => {
            let Some(merged) = token_refresh_core::merge_refreshed_credentials(
                provider,
                Some(&latest),
                &refreshed,
                now,
            ) else {
                return (latest, false);
            };
            if oauth_core::is_unrecoverable_refresh_error(&merged) {
                return (latest, false);
            }
            if let Some(id) = connection_id(&latest) {
                let _ = db_repos::connections::update_provider_connection(
                    &state.db,
                    id,
                    &merged,
                    &db_repos::now_iso(),
                );
            }
            let mut next = latest;
            if let (Some(target), Some(src)) = (merged.as_object(), next.as_object_mut()) {
                for (k, v) in target {
                    src.insert(k.clone(), v.clone());
                }
            }
            (next, true)
        }
        Err(_) => (latest, false),
    }
}

/// `TOKEN_EXPIRY_BUFFER_MS` — a Copilot token this close to expiry is re-minted.
const COPILOT_EXPIRY_BUFFER_MS: i64 = 5 * 60 * 1000;

/// §2 of `checkAndRefreshToken`: mint a Copilot token when the connection has
/// none, or one inside its refresh lead. Persists into
/// `providerSpecificData.copilotToken` / `.copilotTokenExpiresAt`.
///
/// `None` means "nothing changed" — no Copilot token to mint, a mint that did
/// not answer, or a connection the DB cannot re-read.
async fn refresh_copilot_token_locked(
    state: &Arc<AppState>,
    creds: &Value,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> Option<(Value, bool)> {
    let psd = creds
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let current = psd
        .get("copilotToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());
    // `copilotTokenExpiresAt` is epoch **seconds** in every shape the source
    // writes; a millisecond value is tolerated the way `needsRefresh` does.
    let expires_at_ms = match psd.get("copilotTokenExpiresAt") {
        Some(Value::Number(n)) => n.as_f64().map(|n| {
            if n < 1e12 {
                (n * 1000.0) as i64
            } else {
                n as i64
            }
        }),
        Some(Value::String(s)) => chrono::DateTime::parse_from_rfc3339(s)
            .ok()
            .map(|d| d.timestamp_millis()),
        _ => None,
    };
    let now = now_ms_i64();
    let stale =
        current.is_none() || expires_at_ms.is_none_or(|at| at - now < COPILOT_EXPIRY_BUFFER_MS);
    if !stale {
        return None;
    }
    let access_token = creds
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())?;
    let minted = refresh_copilot_token(state, access_token, proxy).await?;

    let mut updated = psd.as_object().cloned().unwrap_or_default();
    updated.insert("copilotToken".into(), minted["copilotToken"].clone());
    updated.insert(
        "copilotTokenExpiresAt".into(),
        minted["copilotTokenExpiresAt"].clone(),
    );
    let provider_specific_data = Value::Object(updated);
    // A psd-only patch: no `testStatus`, so `reset_health_state_on_activation`
    // leaves the row alone, and the full merged psd keeps `js_spread` from
    // dropping the connection's other provider-specific fields.
    if let Some(id) = connection_id(creds) {
        let _ = db_repos::connections::update_provider_connection(
            &state.db,
            id,
            &json!({ "providerSpecificData": provider_specific_data }),
            &db_repos::now_iso(),
        );
    }
    let mut next = creds.clone();
    if let Some(obj) = next.as_object_mut() {
        obj.insert("copilotToken".into(), minted["copilotToken"].clone());
        obj.insert(
            "providerSpecificData".into(),
            provider_specific_data.clone(),
        );
    }
    Some((next, true))
}

/// `refreshCopilotToken(githubAccessToken)` — `GET copilot_internal/v2/token`
/// trades the long-lived GitHub OAuth token for the short-lived Copilot one
/// that `api.githubcopilot.com` accepts.
///
/// The source returns `null` on every failure (it only logs), so a failed mint
/// never fails the caller's request; the connection keeps whatever token it
/// had and the upstream decides.
async fn refresh_copilot_token(
    state: &Arc<AppState>,
    github_access_token: &str,
    proxy: Option<&crate::usage::proxy::ProxyOptions>,
) -> Option<Value> {
    let oauth = provider_registry::oauth_config("github")?;
    let configured = oauth
        .get("copilotTokenUrl")
        .and_then(Value::as_str)?
        .to_string();
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::copilot_url().unwrap_or(configured);
    #[cfg(not(any(test, feature = "test-hooks")))]
    let url = configured;

    // The identity headers come from `PROVIDERS.github.copilot`, the same table
    // the embedding adapter reads, so the two hops never drift apart.
    let copilot = provider_registry::provider_config("github")
        .and_then(|c| c.get("copilot").cloned())
        .unwrap_or(Value::Null);
    let field = |k: &str, d: &str| {
        copilot
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or(d)
            .to_string()
    };

    let client = match proxy {
        Some(proxy) => proxy
            .client(&url)
            .ok()?
            .unwrap_or_else(|| state.http.clone()),
        None => state.http.clone(),
    };
    let res = client
        .get(&url)
        .timeout(Duration::from_secs(30))
        .header("Authorization", format!("token {github_access_token}"))
        .header("User-Agent", field("userAgent", "GitHubCopilotChat/0.38.0"))
        .header(
            "Editor-Version",
            format!("vscode/{}", field("vscodeVersion", "1.110.0")),
        )
        .header(
            "Editor-Plugin-Version",
            format!("copilot-chat/{}", field("chatVersion", "0.38.0")),
        )
        .header("Accept", "application/json")
        .header("x-github-api-version", field("apiVersion", "2025-04-01"))
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let data: Value = res.json().await.ok()?;
    let token = data.get("token").and_then(Value::as_str)?;
    if token.is_empty() {
        return None;
    }
    // `expires_at` is epoch seconds; a missing one leaves the stamp absent, so
    // the next call re-mints rather than trusting an unknown lifetime.
    let expires_at = data.get("expires_at").cloned().unwrap_or(Value::Null);
    Some(json!({
        "copilotToken": token,
        "copilotTokenExpiresAt": expires_at,
    }))
}

fn connection_id(credentials: &Value) -> Option<&str> {
    credentials
        .get("connectionId")
        .or_else(|| credentials.get("id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

/// The stored row for this connection, when one is identified.
fn reload_connection(state: &Arc<AppState>, credentials: &Value) -> Option<Value> {
    let id = connection_id(credentials)?;
    let mut row = db_repos::connections::get_provider_connection_by_id(&state.db, id)
        .ok()
        .flatten()?;
    // The source's `checkAndRefreshToken` returns the credential object it was
    // handed, which keys the id as `connectionId`; the stored row keys it `id`.
    // Every caller downstream marks/clears account errors by `connectionId`.
    if let Some(obj) = row.as_object_mut() {
        obj.insert("connectionId".into(), Value::String(id.to_string()));
    }
    Some(row)
}

/// Whether the stored row was refreshed *after* the caller's snapshot.
///
/// `lastRefreshAt` is the only stamp both the scheduler and the request path
/// write, so a forced waiter can tell "a peer already did my refresh" from "the
/// row is still the one I queued behind". A row that carries no stamp (never
/// refreshed) is never considered newer, and neither is one stamped in the same
/// millisecond as the caller's — sub-millisecond ordering is not knowable.
fn refreshed_after(passed_in: &Value, latest: &Value) -> bool {
    fn stamp(v: &Value) -> Option<i64> {
        v.get("lastRefreshAt")
            .and_then(Value::as_str)
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
    }
    matches!((stamp(passed_in), stamp(latest)), (Some(a), Some(b)) if b > a)
}

/// `Some(latest)` when the stored row carries a different refresh token than the
/// caller's snapshot — i.e. a peer refreshed and rotated it while we waited.
fn if_rotated_by_peer(passed_in: &Value, latest: &Value) -> Option<Value> {
    let mine = passed_in.get("refreshToken").and_then(Value::as_str);
    let theirs = latest.get("refreshToken").and_then(Value::as_str);
    match (mine, theirs) {
        (Some(a), Some(b)) if !a.is_empty() && a != b => {
            let mut out = passed_in.clone();
            if let (Some(target), Some(src)) = (latest.as_object(), out.as_object_mut()) {
                for (k, v) in target {
                    // Keep the caller's runtime-only fields (transport, provider
                    // tag) but adopt every stored credential field.
                    if k != "provider" && k != "runtimeTransport" {
                        src.insert(k.clone(), v.clone());
                    }
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn now_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// github — `refreshGitHubToken` → `refreshAccessToken("github", …)`.
//
// The source's generic lane: form body, `client_secret` only when the provider
// config carries one (the profile's `includeClientSecret` is a function that
// tests `!!cfg?.clientSecret`). `oauth-core::token_request` already encodes
// exactly that rule — a secret is written only when the endpoint holds one —
// so the github lane is the same `refresh_with_endpoint` every other OAuth
// provider takes. It needs no dedicated handler at all.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// kiro — `refreshKiroToken`'s three branches.
// ---------------------------------------------------------------------------

/// `refreshKiroToken(refreshToken, providerSpecificData, log)`.
///
/// Three branches off `providerSpecificData.authMethod`:
///
/// 1. `external_idp` — a Microsoft endpoint; the form body is built by
///    `utils_core::kiro_external_idp` (the same helper the importer uses).
/// 2. `idc` (or any credentials carrying clientId+clientSecret) — a JSON POST
///    to the AWS SSO-OIDC `token` endpoint with camelCase fields.
/// 3. social (builder-id) — a JSON POST to the registry's `socialRefreshUrl`
///    with the Kiro identity headers, then `resolveKiroProfileArnPatch`.
async fn refresh_kiro_token(state: &Arc<AppState>, credentials: &Value) -> Result<Value, String> {
    let Some(refresh_token) = credentials
        .get("refreshToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return Err("No refresh token for provider: kiro".to_string());
    };
    let psd = credentials
        .get("providerSpecificData")
        .cloned()
        .unwrap_or(Value::Null);
    let auth_method = psd.get("authMethod").and_then(Value::as_str);
    let client_id = psd.get("clientId").and_then(Value::as_str);
    let client_secret = psd.get("clientSecret").and_then(Value::as_str);

    if auth_method == Some("external_idp") {
        let params = utils_core::kiro_external_idp::build_external_idp_refresh_params(
            psd.get("refreshToken"),
            Some(&psd),
        )
        .map_err(|e| format!("Invalid Kiro external_idp refresh config: {e}"))?;
        return post_token_request(
            state,
            &params.token_endpoint,
            "application/x-www-form-urlencoded",
            &params.body,
        )
        .await;
    }

    if let (Some(client_id), Some(client_secret)) = (client_id, client_secret) {
        // `isIDC && region ? oidc.<region>… : oidc.us-east-1…` — a non-idc
        // pair with both secrets still lands on the default endpoint, exactly
        // like the source's ternary.
        let endpoint = if auth_method == Some("idc") {
            psd.get("region")
                .and_then(Value::as_str)
                .filter(|r| !r.is_empty())
                .map(|r| format!("https://oidc.{r}.amazonaws.com/token"))
        } else {
            None
        }
        .unwrap_or_else(|| "https://oidc.us-east-1.amazonaws.com/token".to_string());
        let body = json!({
            "clientId": client_id,
            "clientSecret": client_secret,
            "refreshToken": refresh_token,
            "grantType": "refresh_token",
        });
        let mut refreshed = post_token_request(
            state,
            &endpoint,
            "application/json",
            &serde_json::to_string(&body).unwrap_or_default(),
        )
        .await?;
        apply_kiro_profile_arn_patch(state, &psd, &mut refreshed).await;
        return Ok(refreshed);
    }

    // Social lane: the registry's `socialRefreshUrl`, with the same identity
    // headers every Kiro call carries (`buildKiroIdentityHeaders({ refreshToken })`,
    // runtime client).
    let social_url = provider_registry::oauth_config("kiro")
        .and_then(|cfg| {
            cfg.get("socialRefreshUrl")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken".to_string());
    let body = json!({ "refreshToken": refresh_token });
    let identity = kiro_identity_headers_for_refresh(refresh_token, &psd);
    let mut refreshed = post_kiro_json(state, &social_url, &body, identity).await?;
    apply_kiro_profile_arn_patch(state, &psd, &mut refreshed).await;
    Ok(refreshed)
}

/// The `buildKiroIdentityHeaders` pair for the refresh call: the seed chain is
/// `clientId || refreshToken || profileArn || apiKey || accessToken`; a refresh
/// request carries only the refresh token and the stored psd, so the chain
/// resolves there. The source's default argument is the **runtime** client —
/// the executor's `build_headers` pins the streaming one, so this re-derives
/// the pair from `config_core::kiro_client` with the runtime `api/metrics`.
fn kiro_identity_headers_for_refresh(
    refresh_token: &str,
    psd: &Value,
) -> Vec<(&'static str, String)> {
    use config_core::kiro_client::{
        KIRO_AGENT_OS, KIRO_AGENT_OS_VERSION, KIRO_IDE_VERSION, KIRO_NODE_VERSION,
        KIRO_SDK_RUNTIME, KIRO_SDK_VERSION,
    };
    use sha2::{Digest, Sha256};
    let pick = |key: &str| {
        psd.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let seed = pick("clientId")
        .filter(|_| !refresh_token.is_empty())
        .or(Some(refresh_token).filter(|s| !s.is_empty()))
        .or(pick("profileArn"))
        .unwrap_or("kiro-anonymous");
    let machine_id = hex::encode(Sha256::digest(seed.as_bytes()));
    let identity = format!("KiroIDE-{KIRO_IDE_VERSION}-{machine_id}");
    let user_agent = format!(
        "aws-sdk-js/{KIRO_SDK_VERSION} ua/2.1 os/{KIRO_AGENT_OS}#{KIRO_AGENT_OS_VERSION} \
         lang/js md/nodejs#{KIRO_NODE_VERSION} api/{api}#{sdk} m/{metrics} {identity}",
        api = KIRO_SDK_RUNTIME.api,
        sdk = KIRO_SDK_VERSION,
        metrics = KIRO_SDK_RUNTIME.metrics,
    );
    vec![
        ("User-Agent", user_agent),
        (
            "x-amz-user-agent",
            format!("aws-sdk-js/{KIRO_SDK_VERSION} {identity}"),
        ),
    ]
}

/// Kiro's JSON POST carries the identity headers and nothing else.
async fn post_kiro_json(
    state: &Arc<AppState>,
    url: &str,
    body: &Value,
    identity: Vec<(&'static str, String)>,
) -> Result<Value, String> {
    let mut req = state
        .http
        .post(url)
        .timeout(Duration::from_secs(30))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(axum::http::header::ACCEPT, "application/json");
    for (name, value) in &identity {
        req = req.header(*name, value);
    }
    let res = req
        .body(serde_json::to_string(body).unwrap_or_default())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = res.status();
    let text = res.text().await.unwrap_or_default();
    if !status.is_success() {
        let bounded: String = text.chars().take(500).collect();
        return Ok(json!({
            "error": format!("refresh failed ({})", status.as_u16()),
            "errorDescription": bounded,
            "status": status.as_u16(),
        }));
    }
    let raw: Value = serde_json::from_str(&text)
        .map_err(|_| format!("refresh returned non-JSON ({})", status.as_u16()))?;
    Ok(token_response_to_credentials(&raw))
}

/// `resolveKiroProfileArnPatch` — keep the stored arn, adopt the refreshed one,
/// or fetch it from `ListAvailableProfiles` with the fresh access token. The
/// patch lands as `providerSpecificData: { profileArn }`, which
/// `merge_refreshed_credentials` merges into the stored psd.
async fn apply_kiro_profile_arn_patch(state: &Arc<AppState>, psd: &Value, refreshed: &mut Value) {
    if psd.get("profileArn").and_then(Value::as_str).is_some() {
        return;
    }
    let refreshed_arn = refreshed
        .get("profileArn")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let access_token = refreshed
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let arn = match refreshed_arn {
        Some(arn) => Some(arn),
        None => fetch_kiro_profile_arn(state, &access_token).await,
    };
    if let Some(arn) = arn {
        if let Some(obj) = refreshed.as_object_mut() {
            obj.insert("providerSpecificData".into(), json!({ "profileArn": arn }));
        }
    }
}

/// `fetchKiroProfileArn(accessToken)` — POST `ListAvailableProfiles` and take
/// the first profile with a non-empty arn. Any failure answers `None` (the
/// source swallows the error the same way).
async fn fetch_kiro_profile_arn(state: &Arc<AppState>, access_token: &str) -> Option<String> {
    if access_token.is_empty() {
        return None;
    }
    let url = "https://codewhisperer.us-east-1.amazonaws.com/ListAvailableProfiles";
    let identity = kiro_identity_headers_for_refresh(access_token, &json!({}));
    let mut req = state
        .http
        .post(url)
        .timeout(Duration::from_secs(30))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .header(axum::http::header::ACCEPT, "application/json")
        .header(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {access_token}"),
        );
    for (name, value) in &identity {
        req = req.header(*name, value);
    }
    let res = req.body(r#"{"maxResults":10}"#).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let data: Value = res.json().await.ok()?;
    data.get("profiles")?.as_array()?.iter().find_map(|p| {
        p.get("arn")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

// ---------------------------------------------------------------------------
// vertex — `refreshVertexToken(saJson, log)`: mint a RS256 JWT from the
// service-account key, exchange it at the Google token endpoint, cache the
// result per service-account email for its lifetime minus 5 minutes.
// ---------------------------------------------------------------------------

/// The `vertexTokenCache` entry: `{ token, expiresAt }`.
#[derive(Clone)]
struct VertexCachedToken {
    token: String,
    expires_at: i64,
}

static VERTEX_TOKEN_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, VertexCachedToken>>,
> = std::sync::OnceLock::new();

fn vertex_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, VertexCachedToken>>
{
    VERTEX_TOKEN_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// `parseVertexSaJson(apiKey)` — a service-account JSON with all four fields.
fn parse_vertex_sa_json(api_key: Option<&str>) -> Option<Value> {
    let raw = api_key?;
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let obj = parsed.as_object()?;
    let has = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    (obj.get("type").and_then(Value::as_str) == Some("service_account")
        && has("client_email")
        && has("private_key")
        && has("project_id"))
    .then_some(parsed)
}

/// `refreshVertexToken` + `vertexRefreshHandler`.
///
/// The JWT claim set and header are the source's: `RS256`, `scope` claim,
/// issuer `client_email`, audience the Google token URL, one-hour life. The
/// cached token is reused while more than five minutes of life remain — the
/// same `cached.expiresAt - Date.now() > 5*60*1000` gate.
async fn refresh_vertex_token(state: &Arc<AppState>, credentials: &Value) -> Result<Value, String> {
    if let Some(adc) =
        vertex_executor_core::parse_adc(credentials.get("apiKey").and_then(Value::as_str))
    {
        return refresh_google_adc_token(state, &adc).await;
    }
    let Some(sa) = parse_vertex_sa_json(credentials.get("apiKey").and_then(Value::as_str)) else {
        return Err("vertex refresh needs a service-account JSON key in apiKey".to_string());
    };
    let client_email = sa
        .get("client_email")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let now = now_ms_i64();
    if let Some(cached) = vertex_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&client_email)
    {
        if cached.expires_at - now > 5 * 60 * 1000 {
            return Ok(json!({
                "accessToken": cached.token,
                "expiresAt": cached.expires_at,
            }));
        }
    }

    let jwt = mint_vertex_jwt(&sa, now)?;
    let body = format!(
        "grant_type={}&assertion={}",
        form_encode_str("urn:ietf:params:oauth:grant-type:jwt-bearer"),
        form_encode_str(&jwt),
    );
    // Overridable only by tests (`test-hooks`); production always uses Google.
    #[cfg(any(test, feature = "test-hooks"))]
    let token_url = crate::test_hooks::token_url().unwrap_or_else(|| GOOGLE_TOKEN_URL.to_string());
    #[cfg(not(any(test, feature = "test-hooks")))]
    let token_url = GOOGLE_TOKEN_URL.to_string();
    let refreshed = post_token_request(
        state,
        &token_url,
        "application/x-www-form-urlencoded",
        &body,
    )
    .await?;
    if refreshed.get("error").is_some() {
        return Ok(refreshed);
    }
    let Some(access_token) = refreshed.get("accessToken").and_then(Value::as_str) else {
        return Ok(refreshed);
    };
    // `expiresAt = Date.now() + (expires_in ?? 3600) * 1000` — the mapped
    // credentials carry `expiresIn` as a number when the response had one.
    let expires_in = refreshed
        .get("expiresIn")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let expires_at = now + expires_in * 1000;
    vertex_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            client_email,
            VertexCachedToken {
                token: access_token.to_string(),
                expires_at,
            },
        );
    Ok(json!({
        "accessToken": access_token,
        "expiresAt": expires_at,
    }))
}

/// `refreshGoogleToken(refreshToken, clientId, clientSecret, log)` — the ADC
/// (`authorized_user`) lane.
///
/// The source calls it from `VertexExecutor.execute()` on every request, so
/// there is no cache here either: the ADC JSON itself carries the refresh token
/// and Google answers the exchange with a fresh access token.
///
/// Fails like the source: a non-2xx is an `{"error"}` object (the caller's merge
/// keeps the old credentials and reports "failed to refresh"), a transport
/// failure is an `Err`.
async fn refresh_google_adc_token(state: &Arc<AppState>, adc: &Value) -> Result<Value, String> {
    let field = |k: &str| adc.get(k).and_then(Value::as_str).unwrap_or_default();
    let (refresh_token, client_id, client_secret) = (
        field("refresh_token"),
        field("client_id"),
        field("client_secret"),
    );
    if refresh_token.is_empty() {
        return Err("vertex ADC refresh needs a refresh_token".to_string());
    }
    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}&client_secret={}",
        form_encode_str(refresh_token),
        form_encode_str(client_id),
        form_encode_str(client_secret),
    );
    // Overridable only by tests (`test-hooks`); production always uses Google.
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::token_url().unwrap_or_else(|| GOOGLE_TOKEN_URL.to_string());
    #[cfg(not(any(test, feature = "test-hooks")))]
    let url = GOOGLE_TOKEN_URL.to_string();
    post_token_request(state, &url, "application/x-www-form-urlencoded", &body).await
}

/// The RS256 assertion for the `jwt-bearer` grant: the source's header and
/// claim set, signed with the service account's PKCS#8 key.
fn mint_vertex_jwt(sa: &Value, now_ms: i64) -> Result<String, String> {
    let private_key = sa
        .get("private_key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .replace("\\n", "\n");
    let encoding_key = jsonwebtoken::EncodingKey::from_rsa_pem(private_key.as_bytes())
        .map_err(|e| format!("vertex service-account key is not a valid PKCS#8 RSA key: {e}"))?;
    let issued_at = (now_ms / 1000) as u64;
    let claims = json!({
        "scope": "https://www.googleapis.com/auth/cloud-platform",
        "iss": sa.get("client_email").and_then(Value::as_str).unwrap_or_default(),
        "aud": GOOGLE_TOKEN_URL,
        "iat": issued_at,
        "exp": issued_at + 3600,
    });
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &claims,
        &encoding_key,
    )
    .map_err(|e| format!("vertex JWT mint failed: {e}"))
}

/// `encodeURIComponent` for the two fields the vertex body writes by hand.
fn form_encode_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// Test-only seams for `tests/refresh_handlers.rs` — compiled under the
// never-default `test-hooks` feature, like `crate::test_hooks`. Re-exported
// flat so the tests read `token_refresh::test_*`.
#[cfg(any(test, feature = "test-hooks"))]
mod test_seams {
    use super::*;

    pub fn test_identity_headers_for(
        refresh_token: &str,
        psd: &Value,
    ) -> Vec<(&'static str, String)> {
        kiro_identity_headers_for_refresh(refresh_token, psd)
    }

    pub async fn test_post_kiro_json(
        state: &Arc<AppState>,
        url: &str,
        body: &Value,
        identity: Vec<(&'static str, String)>,
    ) -> Result<Value, String> {
        post_kiro_json(state, url, body, identity).await
    }

    pub fn test_parse_vertex_sa_json(api_key: Option<&str>) -> Option<Value> {
        parse_vertex_sa_json(api_key)
    }

    pub fn test_mint_vertex_jwt(sa: &Value, now_ms: i64) -> Result<String, String> {
        mint_vertex_jwt(sa, now_ms)
    }

    pub fn test_decode_jwt_parts(header_b64: &str, claims_b64: &str) -> (Value, Value) {
        use base64::Engine;
        let decode = |s: &str| {
            let padded = match s.len() % 4 {
                2 => format!("{s}=="),
                3 => format!("{s}="),
                _ => s.to_string(),
            };
            serde_json::from_slice::<Value>(
                &base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .decode(padded.trim_end_matches('='))
                    .unwrap_or_default(),
            )
            .unwrap_or(Value::Null)
        };
        (decode(header_b64), decode(claims_b64))
    }

    pub fn test_now_ms() -> i64 {
        now_ms_i64()
    }

    pub fn test_vertex_cache_insert(key: &str, token: &str, expires_at: i64) {
        vertex_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key.to_string(),
                VertexCachedToken {
                    token: token.to_string(),
                    expires_at,
                },
            );
    }

    pub fn test_vertex_cache_lookup(key: &str, now_ms: i64) -> Option<Value> {
        let cached = vertex_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()?;
        (cached.expires_at - now_ms > 5 * 60 * 1000)
            .then(|| json!({"accessToken": cached.token, "expiresAt": cached.expires_at}))
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub use test_seams::{
    test_decode_jwt_parts, test_identity_headers_for, test_mint_vertex_jwt, test_now_ms,
    test_parse_vertex_sa_json, test_post_kiro_json, test_vertex_cache_insert,
    test_vertex_cache_lookup,
};
