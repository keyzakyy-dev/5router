//! The background schedulers the Node server starts once per process (ADR-144).
//!
//! | JS | Rust |
//! |---|---|
//! | `sse/services/backgroundTokenRefresh.js` | [`background_token_refresh`] |
//! | `initializeApp.js` watchdog | [`tunnel_watchdog`] |
//!
//! # Contract preserved from the source
//!
//! * **Fail-open**: a tick error and a per-connection failure are logged and
//!   swallowed; neither kills the interval.
//! * **Idempotent start**: calling `start` twice is a no-op.
//! * **Opt-out**: `DISABLE_BACKGROUND_TOKEN_REFRESH` (any of `1/true/yes/on`)
//!   stops the token refresh scheduler entirely.
//! * **Sequential, jittered**: due connections are refreshed one at a time with a
//!   delay between them, longer for Google-backed providers — bursting several
//!   accounts at `accounts.google.com` is what the source guards against.
//! * **Ticks unref**: a scheduler never keeps the process alive on its own.
//!
//! # Security notes
//!
//! * A refreshed credential is written back through `update_provider_connection`,
//!   which is the same writer the dashboard's import routes use.
//! * Nothing about a token reaches a log line: the raw refresh response is only
//!   inspected for an error key.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::state::AppState;

/// `DEFAULT_INTERVAL_MS` in `backgroundTokenRefresh.js`.
pub const DEFAULT_INTERVAL_MS: u64 = 5 * 60 * 1000;
/// `INITIAL_DELAY_MS` — the first pass runs soon after boot.
pub const INITIAL_DELAY_MS: u64 = 10 * 1000;
/// `SENSITIVE_PROVIDERS` — the Google-backed lanes get a longer gap.
const SENSITIVE_PROVIDERS: [&str; 2] = ["antigravity", "gemini-cli"];

/// `isTruthyEnv(DISABLE_BACKGROUND_TOKEN_REFRESH)`.
pub fn is_truthy_env(value: Option<&str>) -> bool {
    match value {
        None => false,
        Some(raw) => {
            let v = raw.trim().to_ascii_lowercase();
            !v.is_empty() && matches!(v.as_str(), "1" | "true" | "yes" | "on")
        }
    }
}

/// One scheduler tick: refresh every connection that is due.
///
/// Returns how many were refreshed, for tests. Errors are swallowed per
/// connection, exactly as `runBackgroundTokenRefreshTick` does.
pub async fn run_background_token_refresh_tick(state: &Arc<AppState>) -> usize {
    let connections = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: None,
            is_active: Some(true),
        },
    )
    .unwrap_or_default();

    let now_ms = now_ms_i64();
    let due = token_refresh_core::select_connections_needing_refresh(&connections, now_ms);
    if due.is_empty() {
        return 0;
    }

    let sensitive_delay = std::env::var("BG_REFRESH_GOOGLE_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(12_000);
    let normal_delay = std::env::var("BG_REFRESH_DELAY_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(1_500);

    let total = due.len();
    let mut refreshed = 0usize;
    for (index, conn) in due.iter().enumerate() {
        let provider = conn
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        // Fail-open per connection: a rejected refresh is logged, not fatal.
        if refresh_connection(state, conn).await.is_ok() {
            refreshed += 1;
        }

        if index + 1 < total {
            let sensitive = SENSITIVE_PROVIDERS.contains(&provider.as_str());
            let base = if sensitive {
                sensitive_delay
            } else {
                normal_delay
            };
            let jitter = if sensitive {
                // `Math.random() * 4000`
                (pseudo_random_u32() % 4000) as u64
            } else {
                200
            };
            tokio::time::sleep(Duration::from_millis(base + jitter)).await;
        }
    }
    refreshed
}

/// `refreshOne(connection)` — `checkAndRefreshToken(provider, conn, { force: true })`.
///
/// Goes through the same [`crate::services::token_refresh::ensure_fresh_credentials`]
/// the request paths use, so a scheduler tick and an in-flight request for one
/// connection serialize on the same lock and neither re-sends a token the other
/// already rotated.
async fn refresh_connection(state: &Arc<AppState>, conn: &Value) -> Result<(), String> {
    let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
    let (_, refreshed) =
        crate::services::token_refresh::ensure_fresh_credentials(state, provider, conn, true).await;
    if refreshed {
        Ok(())
    } else {
        Err("refresh did not produce new credentials".to_string())
    }
}

/// Start the token-refresh scheduler. `None` when disabled or already running.
pub fn background_token_refresh(
    state: std::sync::Weak<AppState>,
) -> Option<tokio::task::JoinHandle<()>> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if is_truthy_env(
        std::env::var("DISABLE_BACKGROUND_TOKEN_REFRESH")
            .ok()
            .as_deref(),
    ) {
        return None;
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    let interval = std::env::var("BG_REFRESH_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(DEFAULT_INTERVAL_MS);

    Some(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(INITIAL_DELAY_MS)).await;
        loop {
            let Some(state) = state.upgrade() else {
                STARTED.store(false, Ordering::SeqCst);
                return;
            };
            // A tick error never ends the loop.
            let _ = run_background_token_refresh_tick(&state).await;
            drop(state);
            tokio::time::sleep(Duration::from_millis(interval)).await;
        }
    }))
}

// ------------------------------------------------- request-details flush

/// `flushTimer` in `requestDetailsRepo.js` — the buffered request-detail writer
/// drains on this cadence. The batch-threshold flush happens inline in
/// [`crate::services::usage_log::record_detail`]; this catches the slow trickle
/// that never reaches the threshold.
///
/// `None` when disabled, matching the source's early return on
/// `isTruthyEnv(DISABLE_REQUEST_DETAILS_FLUSH)` (there is no such env in the
/// source; the knob is here so a test can turn the timer off).
pub fn request_details_flush(
    state: std::sync::Weak<AppState>,
) -> Option<tokio::task::JoinHandle<()>> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if is_truthy_env(
        std::env::var("DISABLE_REQUEST_DETAILS_FLUSH")
            .ok()
            .as_deref(),
    ) {
        return None;
    }
    if STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    // Each iteration reads the configured `observabilityFlushIntervalMs`, sleeps
    // that long, then flushes — the source's `setTimeout(flushIntervalMs)` with
    // the setting re-read per tick, so a change takes effect without a restart.
    Some(tokio::spawn(async move {
        loop {
            let Some(strong) = state.upgrade() else {
                STARTED.store(false, Ordering::SeqCst);
                return;
            };
            let settings =
                db_repos::settings::get_settings(&strong.db, None).unwrap_or(Value::Null);
            let interval = settings
                .get("observabilityFlushIntervalMs")
                .and_then(Value::as_i64)
                .filter(|v| *v > 0)
                .unwrap_or(db_repos::request_details::DEFAULT_FLUSH_INTERVAL_MS);
            drop(strong);
            tokio::time::sleep(Duration::from_millis(interval.max(100) as u64)).await;
            let Some(strong) = state.upgrade() else {
                STARTED.store(false, Ordering::SeqCst);
                return;
            };
            crate::services::usage_log::flush_details(&strong);
        }
    }))
}

// ------------------------------------------------------------------ watchdog

/// What the tunnel watchdog is allowed to restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchdogSettings {
    pub tunnel_enabled: bool,
    pub tailscale_enabled: bool,
}

impl WatchdogSettings {
    /// `configureTunnelMonitoring(settings)` — monitoring is on when either
    /// transport is enabled, which is exactly when a drop is worth recovering.
    pub fn from_settings(settings: &Value) -> Self {
        WatchdogSettings {
            tunnel_enabled: settings
                .get("tunnelEnabled")
                .map(db_repos::js_truthy)
                .unwrap_or(false),
            tailscale_enabled: settings
                .get("tailscaleEnabled")
                .map(db_repos::js_truthy)
                .unwrap_or(false),
        }
    }

    pub fn monitoring_enabled(&self) -> bool {
        self.tunnel_enabled || self.tailscale_enabled
    }
}

/// One watchdog tick — re-reads the settings so toggling a tunnel takes effect
/// without a restart, and recovers only what the user asked for.
pub async fn run_watchdog_tick(state: &Arc<AppState>) {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
    let enabled = WatchdogSettings::from_settings(&settings);
    if !enabled.monitoring_enabled() {
        return;
    }
    // Recovery is fail-open: an unreachable daemon is not a reason to stop.
    if enabled.tunnel_enabled {
        let url = crate::services::tunnel::tunnel_status(&state.config.data_dir, true);
        let running = url.get("running").map(db_repos::js_truthy).unwrap_or(false);
        if !running && !state.tunnel.manually_disabled() {
            let _ = crate::services::tunnel::enable_tunnel(
                &state.http,
                &state.tunnel,
                &state.config.data_dir,
                state.config.bind.port,
            )
            .await;
        }
    }
    if enabled.tailscale_enabled
        && !crate::services::tailscale::is_running(&state.config.data_dir).await
    {
        // The daemon has its own reconnect; only the funnel is re-established.
        let _ = crate::services::tailscale::start_funnel(
            &state.config.data_dir,
            state.config.bind.port,
        )
        .await;
    }
}

/// Start the 60s watchdog. `None` when already running.
pub fn tunnel_watchdog(state: std::sync::Weak<AppState>) -> Option<tokio::task::JoinHandle<()>> {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    let interval = std::env::var("WATCHDOG_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(60_000);
    Some(tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(interval)).await;
            let Some(state) = state.upgrade() else {
                STARTED.store(false, Ordering::SeqCst);
                return;
            };
            run_watchdog_tick(&state).await;
        }
    }))
}

fn now_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A cheap non-cryptographic value; only used to spread refreshes out in time.
fn pseudo_random_u32() -> u32 {
    static COUNTER: AtomicBool = AtomicBool::new(false);
    let _ = COUNTER.fetch_xor(true, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    nanos ^ 0x9E37_79B9
}

/// `backgroundTokenRefresh` also exposes the tick for a test; the same here.
pub fn select_due(connections: &[Value], now_ms: i64) -> Vec<Value> {
    token_refresh_core::select_connections_needing_refresh(connections, now_ms)
}

/// A convenience for the settings-driven tunnel monitoring decision.
pub fn monitoring_for(settings: &Value) -> bool {
    WatchdogSettings::from_settings(settings).monitoring_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_flag_accepts_the_source_spellings() {
        for yes in ["1", "true", "TRUE", "yes", " on "] {
            assert!(is_truthy_env(Some(yes)), "{yes}");
        }
        for no in ["", "0", "false", "no", "off"] {
            assert!(!is_truthy_env(Some(no)), "{no}");
        }
        assert!(!is_truthy_env(None));
    }

    #[test]
    fn monitoring_is_on_when_either_transport_is_enabled() {
        assert!(monitoring_for(&serde_json::json!({"tunnelEnabled": true})));
        assert!(monitoring_for(
            &serde_json::json!({"tailscaleEnabled": true})
        ));
        assert!(!monitoring_for(&serde_json::json!({})));
    }
}
