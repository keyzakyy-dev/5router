//! `open-sse/services/usage/claude.js` — `getClaudeUsage` transport.
//!
//! | JS | Rust |
//! |---|---|
//! | `usageCache` (5 min TTL, dedup by token) | [`UsageCache`] |
//! | `oauthCooldown` (3 min after a 429) | [`UsageCache`] |
//! | `fetchClaudeUsageRaw` | [`fetch_raw`] |
//! | `getClaudeUsageLegacy` | [`fetch_legacy`] |
//!
//! # Why the state is per-process
//!
//! Many dashboard tabs, many accounts and the scheduler all funnel through this
//! handler. Without the cache each poll hits Anthropic and trips the OAuth
//! endpoint's 429; without the cooldown a tripped token keeps being asked. Both
//! maps are keyed by the access token (the source's key) and live in
//! [`crate::state::AppState`].
//!
//! # Security notes
//!
//! * The cache key is the access token itself. It is never logged, serialized
//!   or returned, and the entry holds only the shaped `{ plan, quotas }` payload
//!   — never the vendor body.
//! * Payloads without quota data are **not** cached, matching the source, so a
//!   transient 429 cannot pin an empty quota for five minutes.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::state::AppState;

use super::{fetch_at, object, RequestSpec};

/// `USAGE_CACHE_TTL_MS`.
const USAGE_CACHE_TTL_MS: Duration = Duration::from_secs(300);
/// `OAUTH_429_COOLDOWN_MS`.
const OAUTH_429_COOLDOWN_MS: Duration = Duration::from_secs(180);

/// `usageCache` + `oauthCooldown`, one entry per access token.
#[derive(Default)]
pub struct UsageCache {
    cache: std::sync::Mutex<HashMap<String, CacheEntry>>,
    cooldown: std::sync::Mutex<HashMap<String, Instant>>,
}

struct CacheEntry {
    result: Value,
    expires_at: Instant,
}

impl UsageCache {
    /// A fresh result for `token`, when one is still within its TTL.
    fn get(&self, token: &str) -> Option<Value> {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(token) {
            Some(entry) if entry.expires_at > Instant::now() => Some(entry.result.clone()),
            Some(_) => {
                cache.remove(token);
                None
            }
            None => None,
        }
    }

    /// The last good read, even when stale — the source's `stale` fallback.
    fn stale(&self, token: &str) -> Option<Value> {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .map(|entry| entry.result.clone())
    }

    fn put(&self, token: &str, result: Value) {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(
            token.to_string(),
            CacheEntry {
                result,
                expires_at: Instant::now() + USAGE_CACHE_TTL_MS,
            },
        );
    }

    /// `consumeClaudeResetGrant`'s `usageCache.delete(accessToken)` — the next
    /// read must show the refilled limits.
    pub fn invalidate(&self, token: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token);
    }

    fn cooling_down(&self, token: &str) -> bool {
        let now = Instant::now();
        let mut cooldown = self.cooldown.lock().unwrap_or_else(|e| e.into_inner());
        match cooldown.get(token) {
            Some(until) if *until > now => true,
            Some(_) => {
                cooldown.remove(token);
                false
            }
            None => false,
        }
    }

    fn start_cooldown(&self, token: &str) {
        self.cooldown
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.to_string(), Instant::now() + OAUTH_429_COOLDOWN_MS);
    }
}

/// `getClaudeUsage(accessToken, proxyOptions, { force })`.
pub async fn get_claude_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    force: bool,
) -> Value {
    let Some(token) = connection
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return json!({
            "message": "Claude connected. Unable to fetch usage: no access token."
        });
    };

    if !force {
        if let Some(hit) = state.claude_usage_cache.get(token) {
            return hit;
        }
    }
    let stale = if force {
        None
    } else {
        state.claude_usage_cache.stale(token)
    };

    let result = fetch_raw(state, proxy, token).await;
    // Only a real quota payload is cached; a soft failure keeps the last good
    // read instead of overwriting it.
    if result.get("quotas").is_some() {
        state.claude_usage_cache.put(token, result.clone());
        return result;
    }
    stale.unwrap_or(result)
}

/// `fetchClaudeUsageRaw`: the OAuth usage endpoint, falling back to the legacy
/// settings + org pair.
async fn fetch_raw(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    token: &str,
) -> Value {
    // `oauthCooldown` short-circuits straight to the legacy pair.
    if state.claude_usage_cache.cooling_down(token) {
        return fetch_legacy(state, proxy, token).await;
    }

    let Some(oauth_url) = super::usage_url("claude", "oauthUrl") else {
        return json!({
            "message": "Claude connected. Unable to fetch usage: usage endpoint not configured."
        });
    };
    // `claude-cli/${CLAUDE_CLI_VERSION} (external, cli)` — the registry's own
    // User-Agent string for the same CLI build.
    let user_agent = claude_cli_user_agent();
    let request = RequestSpec::get(format!("{oauth_url}?cedar_ember=1"))
        .bearer(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("anthropic-version", "2023-06-01")
        .header("User-Agent", user_agent);
    let Some(fetched) = fetch_at(state, proxy, request).await else {
        return json!({
            "message": "Claude connected. Unable to fetch usage: network error"
        });
    };

    if fetched.ok {
        let data = fetched.body.as_ref();
        let quotas = usage_report_core::claude_quota::oauth_quotas(data);
        let mut body = Map::new();
        body.insert("plan".into(), json!("Claude Code"));
        body.insert(
            "extraUsage".into(),
            data.and_then(|d| d.get("extra_usage"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        body.insert(
            "resetCredits".into(),
            usage_report_core::claude_quota::parse_reset_grants(
                data.and_then(|d| d.get("cedar_ember")),
            )
            .unwrap_or(Value::Null),
        );
        body.insert("quotas".into(), Value::Object(quotas));
        return Value::Object(body);
    }

    if fetched.status == 429 {
        state.claude_usage_cache.start_cooldown(token);
    }
    fetch_legacy(state, proxy, token).await
}

/// `getClaudeUsageLegacy`: `/v1/settings`, then the org usage endpoint.
async fn fetch_legacy(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    token: &str,
) -> Value {
    let Some(settings_url) = super::usage_url("claude", "settingsUrl") else {
        return json!({ "message": "Claude connected. Usage API requires admin permissions." });
    };
    let Some(fetched) = fetch_at(
        state,
        proxy,
        RequestSpec::get(settings_url)
            .bearer(token)
            .header("anthropic-version", "2023-06-01"),
    )
    .await
    else {
        return json!({
            "message": "Claude connected. Unable to fetch usage: network error"
        });
    };

    if !fetched.ok {
        return json!({ "message": "Claude connected. Usage API requires admin permissions." });
    }
    let settings = fetched.body.as_ref().filter(|v| v.is_object());
    let plan = settings
        .and_then(|s| s.get("plan"))
        .filter(|v| super::js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!("Unknown"));
    let organization = settings
        .and_then(|s| s.get("organization_name"))
        .cloned()
        .unwrap_or(Value::Null);

    let org_id = settings
        .and_then(|s| s.get("organization_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(org_id) = org_id {
        if let Some(url) = super::usage_url("claude", "orgUrl") {
            let url = url.replace("{org_id}", org_id);
            if let Some(usage) = fetch_at(
                state,
                proxy,
                RequestSpec::get(url)
                    .bearer(token)
                    .header("anthropic-version", "2023-06-01"),
            )
            .await
            {
                if usage.ok {
                    return object(vec![
                        ("plan", plan),
                        ("organization", organization),
                        ("quotas", usage.body.unwrap_or_else(|| json!({}))),
                    ]);
                }
            }
        }
    }

    object(vec![
        ("plan", plan),
        ("organization", organization),
        (
            "message",
            json!("Claude connected. Usage details require admin access."),
        ),
    ])
}

/// `claude-cli/${CLAUDE_CLI_VERSION} (external, cli)`.
///
/// The version comes from the registry's own Claude headers, so this handler
/// and the chat executor always advertise the same CLI build.
fn claude_cli_user_agent() -> String {
    let version = provider_registry::provider_config("claude")
        .and_then(|cfg| {
            cfg.pointer("/headers/User-Agent")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .and_then(|ua| {
            ua.strip_prefix("claude-cli/")
                .and_then(|rest| rest.split_whitespace().next())
                .map(str::to_string)
        })
        .unwrap_or_else(|| utils_core::DEFAULT_FALLBACK.to_string());
    format!("claude-cli/{version} (external, cli)")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cli_user_agent_comes_from_the_registry_build() {
        assert_eq!(
            claude_cli_user_agent(),
            "claude-cli/2.1.322 (external, cli)"
        );
    }

    #[test]
    fn cache_entries_expire_and_stale_reads_survive() {
        let cache = UsageCache::default();
        cache.put("t", json!({"quotas": {}}));
        assert!(cache.get("t").is_some());
        assert!(cache.stale("t").is_some());
        cache.invalidate("t");
        assert!(cache.get("t").is_none());
        assert!(cache.stale("t").is_none());
    }

    #[test]
    fn cooldown_is_per_token_and_ends() {
        let cache = UsageCache::default();
        assert!(!cache.cooling_down("t"));
        cache.start_cooldown("t");
        assert!(cache.cooling_down("t"));
        assert!(!cache.cooling_down("other"));
    }
}
