//! `src/sse/services/antigravityQuota.js` — the live quota cache, the strike
//! breaker, and the auth pre-filter that skips an exhausted `connection|model`.
//!
//! | JS | Rust |
//! |---|---|
//! | `quotaCache` / `lastRefreshAt` / `inflightRefresh` | `QuotaCache`'s `Inner` + per-connection gate |
//! | `getAntigravityModelQuota` | already in `usage_report_core` |
//! | `applyActiveStrikeBlocks` | `QuotaCache::apply_active_strike_blocks` |
//! | `refreshAntigravityQuota` | `QuotaCache::refresh_with` |
//! | `handleAntigravityQuotaError` | `QuotaCache::handle_error` |
//! | `clearAntigravityStrikes` | `QuotaCache::clear_strikes` |
//! | auth.js pre-filter | `QuotaCache::cached_quota` via `chat::accounts` |
//!
//! # Semantics kept from the source
//!
//! * **30 s throttle per connection**, armed *before* the upstream call, so
//!   failures throttle too — a 429 burst cannot amplify into a quota-API burst.
//! * **Coalescing**: concurrent refreshes for one connection are serialized by a
//!   per-connection gate, and every waiter after the first observes the same
//!   cache state (the source shares one in-flight promise). At most one upstream
//!   call per connection per window.
//! * **Strike breaker**: a 429/409 whose quota reading is optimistic (`> 0 %`)
//!   *or* unavailable counts as a strike; 3 strikes anchored at the first one
//!   inside 60 s block the pair for 15 min by synthesizing a 0 % cache entry so
//!   the auth pre-filter keeps skipping it.
//! * **Fail-open**: a quota endpoint error (`message`) never replaces a known
//!   cache; a strike block is re-asserted after every successful refresh so an
//!   optimistic upstream reading cannot resurrect a circuit-broken pair.
//! * **No false blocks**: the pre-filter only skips when a cached bucket is at
//!   `<= 0 %` *and* its `resetAt` parses to a time still in the future.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{json, Map, Value};

use crate::state::AppState;

/// `MIN_REFRESH_INTERVAL_MS` — one quota request per account per 30 s.
pub const MIN_REFRESH_INTERVAL_MS: i64 = 30_000;
/// `STRIKE_WINDOW_MS` — strikes older than this (from the first one) restart.
pub const STRIKE_WINDOW_MS: i64 = 60_000;
/// `STRIKE_THRESHOLD` — strikes needed inside the window.
pub const STRIKE_THRESHOLD: u32 = 3;
/// `STRIKE_BLOCK_MS` — how long a tripped pair is cache-blocked.
pub const STRIKE_BLOCK_MS: i64 = 15 * 60_000;

/// `{ count, windowStart }`, anchored at the first qualifying strike.
#[derive(Debug, Clone, Copy)]
struct Strike {
    count: u32,
    window_start: i64,
}

#[derive(Default)]
struct Inner {
    /// `connectionId` → `{ [modelId]: { remainingPercentage, resetAt } }`.
    quotas: HashMap<String, Map<String, Value>>,
    /// `lastRefreshAt` — the gate, armed before the call.
    last_refresh: HashMap<String, i64>,
    /// `strikeCounts` keyed by `connectionId|model`.
    strikes: HashMap<String, Strike>,
    /// `strikeBlocks` keyed by `connectionId|model` → blocked-until millis.
    blocks: HashMap<String, i64>,
}

/// The source's module globals, owned by [`AppState`].
#[derive(Default)]
pub struct QuotaCache {
    inner: Mutex<Inner>,
    /// One async gate per connection: the Rust stand-in for `inflightRefresh`
    /// sharing a single promise between concurrent callers.
    gates: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

fn pair_key(connection_id: &str, model: &str) -> String {
    format!("{connection_id}|{model}")
}

impl QuotaCache {
    /// `Date.now()`.
    fn now_ms() -> i64 {
        now_ms()
    }

    /// The gate for one connection, created on demand.
    fn gate(&self, connection_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        gates.entry(connection_id.to_string()).or_default().clone()
    }

    /// `getAntigravityQuotaCache().get(id)` followed by the source's
    /// `getAntigravityModelQuota(connQuotas, model) || connQuotas?.[model]`.
    ///
    /// `None` means "no opinion" — the account stays selectable.
    pub fn cached_quota(&self, connection_id: &str, model: &str) -> Option<Value> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::resolve(&inner, connection_id, model)
    }

    fn resolve(inner: &Inner, connection_id: &str, model: &str) -> Option<Value> {
        let conn = inner.quotas.get(connection_id)?;
        let snapshot = Value::Object(conn.clone());
        usage_report_core::get_antigravity_model_quota(Some(&snapshot), Some(model))
            .or_else(|| conn.get(model).cloned())
    }

    /// `clearAntigravityStrikes(connectionId, model)` — a successful request
    /// clears the counter and only the *synthesized* block it produced; a real
    /// upstream 0 % reading stays in the cache.
    pub fn clear_strikes(&self, connection_id: &str, model: &str) {
        let key = pair_key(connection_id, model);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.strikes.remove(&key);
        let Some(until) = inner.blocks.remove(&key) else {
            return;
        };
        let iso = combo_core::account::iso_from_ms(until);
        let Some(quotas) = inner.quotas.get_mut(connection_id) else {
            return;
        };
        let matches_block = |entry: Option<&Value>| {
            entry.and_then(|v| v.get("resetAt")).and_then(Value::as_str) == Some(iso.as_str())
        };
        if matches_block(quotas.get(model)) {
            quotas.remove(model);
        }
        let family_key = match usage_report_core::antigravity_model_family(model) {
            Some("claude_gpt") => Some("claude_gpt_session"),
            Some("gemini_argon") => Some("gemini_argon_session"),
            Some("gemini") => Some("gemini_session"),
            _ => None,
        };
        if let Some(family_key) = family_key {
            if matches_block(quotas.get(family_key)) {
                quotas.remove(family_key);
            }
        }
    }

    /// `applyActiveStrikeBlocks(connectionId, quotas)` — re-assert every live
    /// block as a 0 % entry, and drop the expired ones on the way through.
    fn apply_active_strike_blocks(
        &self,
        connection_id: &str,
        quotas: &mut Map<String, Value>,
        now: i64,
    ) {
        let prefix = format!("{connection_id}|");
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.blocks.retain(|key, until| {
            let Some(model) = key.strip_prefix(&prefix) else {
                return true;
            };
            if *until <= now {
                return false;
            }
            quotas.insert(
                model.to_string(),
                json!({
                    "remainingPercentage": 0,
                    "resetAt": combo_core::account::iso_from_ms(*until),
                }),
            );
            true
        });
    }

    /// `refreshAntigravityQuota` with the upstream call injected, so tests can
    /// count calls without a network seam.
    ///
    /// `fetch` resolves to the `getAntigravityUsage` envelope (or `None` when
    /// the transport threw). Reaching it at most once per 30 s per connection is
    /// the whole contract; `now` is the caller's `Date.now()`.
    pub async fn refresh_with<F, Fut>(
        &self,
        connection_id: &str,
        now: i64,
        fetch: F,
    ) -> Option<Map<String, Value>>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Option<Value>>,
    {
        // Coalesce: everyone after the first waits on this connection's gate and
        // then reads the cache the first caller wrote.
        let gate = self.gate(connection_id);
        let _held = gate.lock().await;

        {
            let inline_last = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.last_refresh.get(connection_id).copied()
            };
            if now - inline_last.unwrap_or(0) < MIN_REFRESH_INTERVAL_MS {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                return inner.quotas.get(connection_id).cloned();
            }
        }

        // Recorded before the attempt: failed calls throttle too.
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.last_refresh.insert(connection_id.to_string(), now);
        }

        let usage = fetch().await;
        let usage = usage?;
        // A 401/403 usage reply carries `{ message, quotas: {} }`; preserve the
        // known cache instead of replacing it with an error payload.
        if usage.get("message").is_some_and(crate::usage::js_truthy) {
            return None;
        }
        let mut quotas = usage.get("quotas")?.as_object()?.clone();
        self.apply_active_strike_blocks(connection_id, &mut quotas, now);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .quotas
            .insert(connection_id.to_string(), quotas.clone());
        // The source returns the *raw* snapshot, not the cache entry.
        Some(usage.get("quotas")?.as_object()?.clone())
    }

    /// The strike/exhausted state machine, separated from the transport so it
    /// can be pinned against `tests/unit/antigravity-quota-routing.test.js`.
    ///
    /// Returns the block deadline (`resetsAtMs` in the source) or `None` when
    /// the pair is not blocked. A cache entry is written on both branches —
    /// synthesized 15 min block, or the upstream bucket's own `resetAt`.
    pub fn record_error(
        &self,
        connection_id: &str,
        status: u16,
        model: &str,
        quota: Option<&Value>,
        now: i64,
    ) -> Option<i64> {
        // `!quota || quota.remainingPercentage > 0` — a JS relational compare,
        // so a numeric string coerces (`"90" > 0`) while a non-numeric one is
        // `NaN` and therefore **not** optimistic.
        let optimistic = match quota.and_then(|q| q.get("remainingPercentage")) {
            None => true,
            Some(pct) => {
                let pct = js_number_core::js_to_number(pct);
                pct.is_nan() || pct > 0.0
            }
        };

        if optimistic {
            let key = pair_key(connection_id, model);
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let prior = inner.strikes.get(&key).copied();
            let (window_start, count) = match prior {
                Some(strike) if now - strike.window_start <= STRIKE_WINDOW_MS => {
                    (strike.window_start, strike.count + 1)
                }
                _ => (now, 1),
            };
            inner.strikes.insert(
                key.clone(),
                Strike {
                    count,
                    window_start,
                },
            );
            if count < STRIKE_THRESHOLD {
                return None;
            }
            inner.strikes.remove(&key);
            let blocked_until = now + STRIKE_BLOCK_MS;
            let reading = quota
                .and_then(|q| q.get("remainingPercentage"))
                .map(js_number_core::js_to_number)
                .filter(|pct| !pct.is_nan())
                .map(|pct| format!("{}%", pct.round()))
                .unwrap_or_else(|| "unknown".into());
            crate::services::console_logs::record(
                "warn",
                &format!(
                    "AG_QUOTA {} | STRIKE_{} {} — {}x (quota {}); CACHE_BLOCK 15m",
                    short_id(connection_id),
                    status,
                    model,
                    count,
                    reading
                ),
            );
            let iso = combo_core::account::iso_from_ms(blocked_until);
            inner
                .quotas
                .entry(connection_id.to_string())
                .or_default()
                .insert(
                    model.to_string(),
                    json!({ "remainingPercentage": 0, "resetAt": iso }),
                );
            inner.blocks.insert(key, blocked_until);
            return Some(blocked_until);
        }

        // Healthy-but-exhausted reading: clear strikes and use the exact resetAt.
        let quota = quota.expect("checked above");
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.strikes.remove(&pair_key(connection_id, model));
        }
        let reset_at = quota
            .get("resetAt")
            .filter(|v| crate::usage::js_truthy(v))?;
        // `new Date(resetAt).getTime()` — an unparseable value is `NaN`, which in
        // the source still writes the cache entry but returns a falsy
        // `resetsAtMs`, so the caller keeps its generic backoff.
        let reset_ms = date_value_to_millis(reset_at);
        if reset_ms.is_some_and(|ms| ms <= now) {
            return None;
        }
        let iso = match reset_at {
            Value::String(text) => text.clone(),
            other => js_number_core::js_string(other),
        };
        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .quotas
                .entry(connection_id.to_string())
                .or_default()
                .insert(
                    model.to_string(),
                    json!({ "remainingPercentage": 0, "resetAt": iso }),
                );
        }
        crate::services::console_logs::record(
            "warn",
            &format!(
                "AG_QUOTA {} | UPSTREAM_{} {} — quota exhausted; CACHE_BLOCK until {}",
                short_id(connection_id),
                status,
                model,
                iso
            ),
        );
        reset_ms
    }

    /// `handleAntigravityQuotaError` — refresh, then run the state machine.
    pub async fn handle_error(
        &self,
        state: &Arc<AppState>,
        connection_id: &str,
        status: u16,
        model: &str,
        access_token: &str,
        provider_specific_data: &Value,
    ) -> Option<i64> {
        crate::services::console_logs::record(
            "info",
            &format!(
                "AG_QUOTA {} | {} on {} — refreshing quota",
                short_id(connection_id),
                status,
                model
            ),
        );
        let now = Self::now_ms();
        let connection = json!({
            "accessToken": access_token,
            "providerSpecificData": provider_specific_data,
        });
        // Same proxy options the route builds: the connection's own, with
        // `strictProxy` forced off (quota refresh falls back to direct).
        let proxy =
            crate::usage::proxy::ProxyOptions::for_usage_route(state, Some(provider_specific_data));
        let state_for_fetch = state.clone();
        let quotas = self
            .refresh_with(connection_id, now, move || async move {
                Some(
                    crate::usage::antigravity::get_antigravity_usage(
                        &state_for_fetch,
                        &proxy,
                        &connection,
                    )
                    .await,
                )
            })
            .await;
        let snapshot = quotas.map(Value::Object);
        let quota = usage_report_core::get_antigravity_model_quota(snapshot.as_ref(), Some(model));
        self.record_error(connection_id, status, model, quota.as_ref(), now)
    }
}

fn short_id(connection_id: &str) -> String {
    connection_id.chars().take(8).collect()
}

/// `new Date(value).getTime()` for the shapes the cache holds: an ISO string or
/// a millisecond number. Anything else is `NaN` in the source, mapped to `None`.
pub fn date_value_to_millis(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).map(|v| v as i64),
        Value::String(text) => error_core::parse_iso8601_ms(text),
        _ => None,
    }
}

/// The source's `quota.remainingPercentage <= 0` check on a cached entry, plus
/// the future-`resetAt` requirement of the auth pre-filter.
pub fn blocks_now(quota: &Value, now: i64) -> bool {
    // `quota.remainingPercentage <= 0` is a JS relational compare: `"0" <= 0`
    // is true, `"abc" <= 0` is false (NaN). Coercing here keeps the Rust
    // pre-filter from treating a numeric string as a healthy reading.
    let Some(pct) = quota.get("remainingPercentage") else {
        return false;
    };
    let pct = js_number_core::js_to_number(pct);
    if pct.is_nan() || pct > 0.0 {
        return false;
    }
    quota
        .get("resetAt")
        .and_then(date_value_to_millis)
        .is_some_and(|ms| ms > now)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const MODEL: &str = "claude-opus-4-6-thinking";
    const FUTURE: &str = "2026-09-01T00:00:00.000Z";
    /// `Date.parse("2026-09-01T00:00:00.000Z")`.
    const FUTURE_MS: i64 = 1_788_220_800_000;
    /// `Date.parse("2026-08-26T00:00:00.000Z")` — the vitest `setSystemTime`.
    const T0: i64 = 1_787_702_400_000;

    fn quotas(value: Value) -> Option<Value> {
        Some(json!({ "quotas": value }))
    }

    /// `handleAntigravityQuotaError` without the transport: refresh via a fixed
    /// envelope, then `record_error`.
    async fn handle(
        cache: &QuotaCache,
        fetch_value: Option<Value>,
        connection_id: &str,
        status: u16,
        model: &str,
        now: i64,
    ) -> Option<i64> {
        let snapshot = cache
            .refresh_with(connection_id, now, || async move { fetch_value })
            .await
            .map(Value::Object);
        let quota = usage_report_core::get_antigravity_model_quota(snapshot.as_ref(), Some(model));
        cache.record_error(connection_id, status, model, quota.as_ref(), now)
    }

    #[tokio::test]
    async fn records_exhausted_upstream_quota_after_429() {
        let cache = QuotaCache::default();
        let reset = handle(
            &cache,
            quotas(json!({ MODEL: { "remainingPercentage": 0, "resetAt": FUTURE } })),
            "ag-a",
            429,
            MODEL,
            T0,
        )
        .await;
        assert_eq!(reset, Some(FUTURE_MS));
        assert_eq!(
            cache.cached_quota("ag-a", MODEL).unwrap(),
            json!({ "remainingPercentage": 0, "resetAt": FUTURE })
        );
        assert!(blocks_now(&cache.cached_quota("ag-a", MODEL).unwrap(), T0));
    }

    #[tokio::test]
    async fn lets_account_back_in_once_reset_has_passed() {
        let cache = QuotaCache::default();
        handle(
            &cache,
            quotas(json!({ MODEL: { "remainingPercentage": 0, "resetAt": FUTURE } })),
            "ag-a",
            429,
            MODEL,
            T0,
        )
        .await;
        // One second past the reset the pre-filter must not skip.
        assert!(!blocks_now(
            &cache.cached_quota("ag-a", MODEL).unwrap(),
            FUTURE_MS + 1000
        ));
    }

    #[tokio::test]
    async fn coalesces_concurrent_refreshes_for_one_account() {
        let cache = Arc::new(QuotaCache::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..3 {
            let cache = cache.clone();
            let calls = calls.clone();
            handles.push(tokio::spawn(async move {
                cache
                    .refresh_with("ag-concurrent", T0, move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        quotas(json!({ MODEL: { "remainingPercentage": 0, "resetAt": FUTURE } }))
                    })
                    .await
            }));
        }
        for handle in handles {
            let out = handle.await.unwrap().unwrap();
            assert_eq!(out.get(MODEL).unwrap()["resetAt"], json!(FUTURE));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn keeps_known_cache_when_the_quota_endpoint_errors() {
        let cache = QuotaCache::default();
        let cached = Map::from_iter([(
            MODEL.to_string(),
            json!({ "remainingPercentage": 0, "resetAt": FUTURE }),
        )]);
        {
            let mut inner = cache.inner.lock().unwrap();
            inner
                .quotas
                .insert("ag-error-response".into(), cached.clone());
        }
        let out = cache
            .refresh_with("ag-error-response", T0, || async {
                quotas(json!({})).map(|mut v| {
                    v["message"] = json!("Unauthorized");
                    v
                })
            })
            .await;
        assert!(out.is_none());
        let inner = cache.inner.lock().unwrap();
        assert_eq!(inner.quotas.get("ag-error-response"), Some(&cached));
    }

    #[tokio::test]
    async fn throttles_failed_refresh_attempts_for_thirty_seconds() {
        let cache = QuotaCache::default();
        let calls = Arc::new(AtomicUsize::new(0));
        for now in [T0, T0 + 29_999, T0 + 30_000] {
            let calls = calls.clone();
            let _ = cache
                .refresh_with("ag-failed-refresh", now, move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    None
                })
                .await;
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn strike_breaks_after_three_optimistic_429s_and_blocks_fifteen_minutes() {
        let cache = QuotaCache::default();
        let optimistic =
            || quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } }));
        // Each call is beyond the 30 s throttle so a refresh really happens.
        let first = handle(&cache, optimistic(), "ag-strike", 429, MODEL, T0).await;
        let second = handle(&cache, optimistic(), "ag-strike", 429, MODEL, T0 + 30_000).await;
        let third = handle(&cache, optimistic(), "ag-strike", 429, MODEL, T0 + 60_000).await;
        assert_eq!(first, None);
        assert_eq!(second, None);
        assert_eq!(third, Some(T0 + 60_000 + STRIKE_BLOCK_MS));
        let cached = cache.cached_quota("ag-strike", MODEL).unwrap();
        assert_eq!(cached["remainingPercentage"], json!(0));
        assert!(blocks_now(&cached, T0 + 60_000 + 1));
    }

    #[tokio::test]
    async fn resets_the_strike_counter_outside_the_sixty_second_window() {
        let cache = QuotaCache::default();
        let optimistic =
            || quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } }));
        handle(&cache, optimistic(), "ag-window", 429, MODEL, T0).await;
        // 61 s later: the window lapsed, so this restarts the count at 1.
        let out = handle(&cache, optimistic(), "ag-window", 429, MODEL, T0 + 61_000).await;
        assert_eq!(out, None);
    }

    #[tokio::test]
    async fn anchors_the_window_at_the_first_strike() {
        let cache = QuotaCache::default();
        let optimistic =
            || quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } }));
        handle(&cache, optimistic(), "ag-anchor", 429, MODEL, T0).await;
        handle(&cache, optimistic(), "ag-anchor", 429, MODEL, T0 + 45_000).await;
        // t=90 s: inside 60 s of strike #2 but 90 s from strike #1 → new window.
        let out = handle(&cache, optimistic(), "ag-anchor", 429, MODEL, T0 + 90_000).await;
        assert_eq!(out, None);
    }

    #[tokio::test]
    async fn strikes_when_the_quota_api_is_unavailable() {
        let cache = QuotaCache::default();
        let forbidden = || {
            quotas(json!({})).map(|mut v| {
                v["message"] = json!("forbidden");
                v
            })
        };
        handle(&cache, forbidden(), "ag-null", 429, MODEL, T0).await;
        handle(&cache, forbidden(), "ag-null", 429, MODEL, T0 + 30_000).await;
        let third = handle(&cache, forbidden(), "ag-null", 429, MODEL, T0 + 60_000).await;
        assert_eq!(third, Some(T0 + 60_000 + STRIKE_BLOCK_MS));
    }

    #[tokio::test]
    async fn persists_the_block_through_an_optimistic_refresh() {
        let cache = QuotaCache::default();
        let optimistic =
            || quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } }));
        for step in 0..3 {
            handle(
                &cache,
                optimistic(),
                "ag-persist",
                429,
                MODEL,
                T0 + step * 30_000,
            )
            .await;
        }
        let blocked_until = T0 + 60_000 + STRIKE_BLOCK_MS;
        // A fresh optimistic reading must not resurrect the pair.
        let refreshed = cache
            .refresh_with("ag-persist", blocked_until - 1, || async { optimistic() })
            .await
            .unwrap();
        assert_eq!(refreshed[MODEL]["remainingPercentage"], json!(90));
        assert_eq!(
            cache.cached_quota("ag-persist", MODEL).unwrap()["remainingPercentage"],
            json!(0)
        );
    }

    #[tokio::test]
    async fn a_success_clears_the_strike_and_the_synthesized_block() {
        let cache = QuotaCache::default();
        let optimistic =
            || quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } }));
        for step in 0..3 {
            handle(
                &cache,
                optimistic(),
                "ag-clear",
                429,
                MODEL,
                T0 + step * 30_000,
            )
            .await;
        }
        assert!(blocks_now(
            &cache.cached_quota("ag-clear", MODEL).unwrap(),
            T0 + 60_001
        ));
        cache.clear_strikes("ag-clear", MODEL);
        let entry = cache.cached_quota("ag-clear", MODEL).unwrap_or(Value::Null);
        // The synthesized entry is gone; only the honest 90 % reading remains.
        assert!(entry == Value::Null || entry["remainingPercentage"] == json!(90));
        // Two more 429s do not inherit the earlier strikes.
        let a = handle(&cache, optimistic(), "ag-clear", 429, MODEL, T0 + 90_001).await;
        let b = handle(&cache, optimistic(), "ag-clear", 429, MODEL, T0 + 120_002).await;
        assert_eq!(a, None);
        assert_eq!(b, None);
    }

    #[tokio::test]
    async fn the_optimistic_path_does_not_poison_the_cache() {
        let cache = QuotaCache::default();
        let out = handle(
            &cache,
            quotas(json!({ MODEL: { "remainingPercentage": 90, "resetAt": FUTURE } })),
            "ag-optimistic",
            429,
            MODEL,
            T0,
        )
        .await;
        assert_eq!(out, None);
        assert_eq!(
            cache.cached_quota("ag-optimistic", MODEL).unwrap()["remainingPercentage"],
            json!(90)
        );
    }

    #[tokio::test]
    async fn family_session_buckets_block_the_model() {
        let cache = QuotaCache::default();
        let reset = handle(
            &cache,
            quotas(json!({
                "claude_gpt_session": { "remainingPercentage": 0, "resetAt": FUTURE },
                "claude_gpt_weekly": { "remainingPercentage": 50, "resetAt": "2026-09-02T00:00:00.000Z" },
            })),
            "ag-family",
            429,
            "claude-sonnet-5-5",
            T0,
        )
        .await;
        assert_eq!(reset, Some(FUTURE_MS));
        assert_eq!(
            cache
                .cached_quota("ag-family", "claude-sonnet-5-5")
                .unwrap(),
            json!({ "remainingPercentage": 0, "resetAt": FUTURE })
        );
    }

    #[tokio::test]
    async fn argon_buckets_do_not_block_plain_gemini_models() {
        let cache = QuotaCache::default();
        handle(
            &cache,
            quotas(json!({
                "gemini_argon_weekly": { "remainingPercentage": 0, "resetAt": FUTURE },
                "gemini_weekly": { "remainingPercentage": 100, "resetAt": "2026-09-02T00:00:00.000Z" },
                "gemini_session": { "remainingPercentage": 100, "resetAt": "2026-08-26T05:00:00.000Z" },
            })),
            "ag-argon",
            429,
            "gemini-4-argon-low",
            T0,
        )
        .await;
        assert!(blocks_now(
            &cache
                .cached_quota("ag-argon", "gemini-4-argon-low")
                .unwrap(),
            T0
        ));
        // Regular Gemini 3.8 Flash is still healthy on this account.
        let flash = cache
            .cached_quota("ag-argon", "gemini-3.8-flash-high")
            .unwrap();
        assert!(!blocks_now(&flash, T0));
        assert_eq!(flash["remainingPercentage"], json!(100));
    }

    #[tokio::test]
    async fn an_unparseable_reset_at_caches_but_returns_no_deadline() {
        // `new Date("not a date").getTime()` is NaN: the entry is written, the
        // falsy return leaves the caller on the generic backoff.
        let cache = QuotaCache::default();
        let out = handle(
            &cache,
            quotas(json!({ MODEL: { "remainingPercentage": 0, "resetAt": "not a date" } })),
            "ag-bad-date",
            429,
            MODEL,
            T0,
        )
        .await;
        assert_eq!(out, None);
        assert!(!blocks_now(
            &cache.cached_quota("ag-bad-date", MODEL).unwrap(),
            T0
        ));
    }

    #[tokio::test]
    async fn a_zero_percent_bucket_without_reset_at_never_unblocks() {
        let cache = QuotaCache::default();
        let out = handle(
            &cache,
            quotas(json!({ MODEL: { "remainingPercentage": 0 } })),
            "ag-no-reset",
            429,
            MODEL,
            T0,
        )
        .await;
        assert_eq!(out, None);
        // The raw reading is cached, but with no `resetAt` the pre-filter has
        // nothing to unblock against — `auth.js` requires a `resetAt` too.
        let cached = cache.cached_quota("ag-no-reset", MODEL).unwrap();
        assert_eq!(cached["remainingPercentage"], json!(0));
        assert!(!blocks_now(&cached, T0));
    }
}
