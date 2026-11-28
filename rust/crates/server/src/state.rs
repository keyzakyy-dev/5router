//! Process-wide state: the DB adapter, the peer token, the JWT key and the
//! machine-id store (ADR-115).
//!
//! The JS keeps these in module globals (`global._dbAdapter`, `PEER_TOKEN`
//! module const, `SECRET` from `loadJwtSecret`, `cachedCliToken`). Rust keeps one
//! `AppState`, built once in `main` and shared through `axum::extract::State`.
//!
//! # Why the machine store is behind a `Mutex`
//!
//! `getConsistentMachineId` writes `machine-id`/`machine-id-salt-*` under
//! `DATA_DIR` on first use. Two concurrent requests on a cold start must not race
//! into two different raw ids — that would invalidate keys minted a moment
//! earlier. Serializing the store is the Rust equivalent of the JS process being
//! single-threaded.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use auth_core::{LoginLimiter, PeerToken};
use db_sqlite::Database;
use identity::MachineIdStore;

/// `global.__npmVersionCache`.
#[derive(Debug, Default)]
pub struct VersionCache {
    pub value: Option<String>,
    pub fetched_at: Option<u128>,
}

/// Shared application state.
/// `cachedModels` + `cacheTimestamp` for `/api/providers/kilo/free-models`.
#[derive(Clone, Debug)]
pub struct KiloModelsCache {
    pub models: Vec<serde_json::Value>,
    pub fetched_at: u64,
}

pub struct AppState {
    pub db: Arc<Database>,
    pub peer_token: PeerToken,
    pub jwt_key: Vec<u8>,
    pub machine: Mutex<MachineIdStore>,
    pub limiter: Mutex<LoginLimiter>,
    pub config: crate::config::RuntimeConfig,
    /// Cached CLI token (`getCliToken`), computed lazily from the machine id.
    cli_token: Mutex<Option<String>>,
    /// Shared upstream HTTP client: keep-alive pooling matches the source's one
    /// undici dispatcher, and TLS roots come from the system store.
    pub http: reqwest::Client,
    /// `global.__npmVersionCache` — `/api/version`'s one-hour cache.
    pub version_cache: Mutex<VersionCache>,
    /// The source's module-level session stores (`sessionManager.js`): Codex and
    /// Kiro prompt-cache identity must be stable across turns of one process.
    pub session_store: Mutex<utils_core::session_manager::SessionStore>,
    /// `global._pendingRequests` + `_recentRing` + `_lastErrorProvider` — the
    /// live counters `/api/usage/stats` and `/api/usage/stream` read.
    pub usage: Arc<Mutex<usage_repo::UsageTracker>>,
    /// `statsEmitter` — fired on a usage write ("update") and on a pending
    /// request change ("pending"); `/api/usage/stream` subscribes to it.
    pub usage_tx: tokio::sync::broadcast::Sender<()>,
    /// `writeBuffer` + `cachedConfig` in `requestDetailsRepo.js` — the buffered
    /// request-detail writer the scheduler drains on its tick.
    pub details: Mutex<db_repos::request_details::RequestDetailsBuffer>,
    /// `svc` in `cloudflare/manager.js` + `tailscale/manager.js`.
    pub tunnel: crate::services::tunnel::TunnelService,
    /// `globalThis.__5routerMcpBridges`.
    pub mcp: Arc<crate::services::mcp::McpBridges>,
    /// `installInFlight`.
    pub pxpipe_installing: std::sync::atomic::AtomicBool,
    /// `cached.loadedAt` in `pxpipe/loader.js` — `None` means not loaded.
    pub pxpipe_loaded_at: Mutex<Option<i64>>,
    /// Xiaomi MiMo desktop-login sessions (`mimoLoginSession.js`), keyed by the
    /// random session id the client polls with.
    pub login_sessions: crate::routes::oauth_extra::LoginSessions,
    /// Xiaomi MiMo ECDH OAuth sessions + loopback callback listener
    /// (`utils/server.js`'s `xiaomiMimoSessions` + `startXiaomiMimoProxy`).
    pub mimo_sessions: Arc<crate::routes::xiaomi_mimo::MimoSessions>,
    /// `_cache`/`_inflight` of `mimoAccount.js` — the per-account service
    /// cookie cache behind the weekly quota and the account-route executor.
    pub mimo_cookie_cache: Arc<crate::routes::xiaomi_mimo::ServiceCookieCache>,
    /// `projectIdCache` in `projectId.js` — Cloud Code project IDs per connection.
    pub project_id_cache: Arc<crate::services::project_id::ProjectIdCache>,
    /// `cachedModels`/`cacheTimestamp` in `providers/kilo/free-models`.
    pub kilo_models_cache: Mutex<Option<KiloModelsCache>>,
    /// `usageCache` + `oauthCooldown` of `usage/claude.js` — per-token, so
    /// many dashboard tabs and the scheduler cannot trip Anthropic's 429.
    pub claude_usage_cache: crate::usage::claude::UsageCache,
    /// `weeklyCache` of `usage/antigravity-weekly.js`, keyed by token+project.
    pub antigravity_weekly_cache: crate::usage::antigravity::WeeklyCache,
    /// `quotaCache`/`lastRefreshAt`/`inflightRefresh`/`strikeCounts`/
    /// `strikeBlocks` of `sse/services/antigravityQuota.js` — the pre-filter
    /// the account selector reads and the 409/429 path writes.
    pub antigravity_quota: crate::chat::antigravity_quota::QuotaCache,
    /// `sessionCache` of `executors/perplexity-web.js` — follow-up requests reuse
    /// Perplexity's backend uuid so the model keeps its thread.
    pub perplexity_sessions: Mutex<perplexity_web_core::SessionCache>,
    /// `tokenCache` + `sessionCache` of `executors/deepseek-web.js`.
    pub deepseek_tokens: crate::routes::chat::deepseek_web::TokenCache,
    pub deepseek_sessions: crate::routes::chat::deepseek_web::SessionCache,
    /// `sessions` + `busyProfiles` of `webLogin.js` — the interactive browser
    /// login captures, keyed by provider.
    pub web_logins: Arc<crate::services::web_login::LoginManager>,
    /// The built SPA (`web/dist`), when this host has one. `None` keeps the API
    /// working on a checkout that never built the frontend; page requests then
    /// answer 404 (see [`crate::spa`]). `AppState::new` leaves it `None` so no
    /// constructor reads the environment (ADR-148); `main` sets it from
    /// `SPA_DIR`.
    pub spa: Option<crate::spa::Spa>,
}

impl AppState {
    pub fn new(
        db: Arc<Database>,
        peer_token: PeerToken,
        config: crate::config::RuntimeConfig,
        machine: MachineIdStore,
    ) -> Self {
        let jwt_key = config.jwt_secret.as_bytes().to_vec();
        AppState {
            db,
            peer_token,
            jwt_key,
            machine: Mutex::new(machine),
            limiter: Mutex::new(LoginLimiter::new()),
            config,
            cli_token: Mutex::new(None),
            version_cache: Mutex::new(VersionCache::default()),
            session_store: Mutex::new(utils_core::session_manager::SessionStore::new()),
            usage: Arc::new(Mutex::new(usage_repo::UsageTracker::new())),
            usage_tx: tokio::sync::broadcast::channel(64).0,
            details: Mutex::new(db_repos::request_details::RequestDetailsBuffer::new()),
            tunnel: crate::services::tunnel::TunnelService::new(),
            mcp: Arc::new(crate::services::mcp::McpBridges::new()),
            pxpipe_installing: std::sync::atomic::AtomicBool::new(false),
            pxpipe_loaded_at: Mutex::new(None),
            login_sessions: crate::routes::oauth_extra::LoginSessions::default(),
            mimo_sessions: Arc::new(crate::routes::xiaomi_mimo::MimoSessions::default()),
            mimo_cookie_cache: Arc::new(crate::routes::xiaomi_mimo::ServiceCookieCache::default()),
            project_id_cache: Arc::new(crate::services::project_id::ProjectIdCache::default()),
            kilo_models_cache: Mutex::new(None),
            claude_usage_cache: crate::usage::claude::UsageCache::default(),
            antigravity_weekly_cache: crate::usage::antigravity::WeeklyCache::default(),
            antigravity_quota: crate::chat::antigravity_quota::QuotaCache::default(),
            perplexity_sessions: Mutex::new(perplexity_web_core::SessionCache::default()),
            deepseek_tokens: crate::routes::chat::deepseek_web::TokenCache::default(),
            deepseek_sessions: crate::routes::chat::deepseek_web::SessionCache::default(),
            web_logins: Arc::new(crate::services::web_login::LoginManager::default()),
            spa: None,
            http: reqwest::Client::builder()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }

    /// `getCliToken()` — the machine id salted with `9r-cli-auth`, computed once.
    pub fn cli_token(&self) -> Option<String> {
        if let Ok(guard) = self.cli_token.lock() {
            if let Some(v) = guard.as_ref() {
                return Some(v.clone());
            }
        }
        let mut machine = self.machine.lock().ok()?;
        let token = machine.consistent_machine_id(Some(auth_core::CLI_TOKEN_SALT));
        if let Ok(mut guard) = self.cli_token.lock() {
            *guard = Some(token.clone());
        }
        Some(token)
    }

    /// `getConsistentMachineId()` — the unsalted machine id.
    pub fn machine_id(&self) -> Option<String> {
        let mut machine = self.machine.lock().ok()?;
        Some(machine.consistent_machine_id(None))
    }

    /// Header map from an axum request, keys lowercased — the shape the guard
    /// takes. Multi-valued headers collapse to the first value, as
    /// `Headers.get()` does.
    pub fn headers_of(headers: &http::HeaderMap) -> HashMap<String, String> {
        let mut out = HashMap::with_capacity(headers.len());
        for (name, value) in headers {
            let key = name.as_str().to_ascii_lowercase();
            let val = value.to_str().unwrap_or("").to_string();
            out.entry(key).or_insert(val);
        }
        out
    }

    /// Cookie map from a `Cookie` header (`name=value; name2=value2`).
    pub fn cookies_of(headers: &http::HeaderMap) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let Some(raw) = headers
            .get(http::header::COOKIE)
            .and_then(|v| v.to_str().ok())
        else {
            return out;
        };
        for pair in raw.split(';') {
            if let Some((k, v)) = pair.split_once('=') {
                out.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookies_parse() {
        let mut h = http::HeaderMap::new();
        h.insert(
            http::header::COOKIE,
            "auth_token=abc; 9r_mimo_login=xyz".parse().unwrap(),
        );
        let c = AppState::cookies_of(&h);
        assert_eq!(c.get("auth_token").map(String::as_str), Some("abc"));
        assert_eq!(c.get("9r_mimo_login").map(String::as_str), Some("xyz"));
    }

    #[test]
    fn no_cookie_header_is_empty() {
        assert!(AppState::cookies_of(&http::HeaderMap::new()).is_empty());
    }

    #[test]
    fn headers_lowercase_and_first_wins() {
        let mut h = http::HeaderMap::new();
        h.insert("X-Test", "one".parse().unwrap());
        h.append("x-test", "two".parse().unwrap());
        let m = AppState::headers_of(&h);
        assert_eq!(m.get("x-test").map(String::as_str), Some("one"));
    }
}
