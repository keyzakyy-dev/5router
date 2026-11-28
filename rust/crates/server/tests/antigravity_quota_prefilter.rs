#![cfg(feature = "test-hooks")]

//! The Antigravity quota pre-filter, end to end through the real DB path.
//!
//! `tests/unit/antigravity-quota-routing.test.js` is the oracle: these tests
//! restate its selection cases against `get_provider_credentials` (real
//! connection rows, real `providerStrategies` settings) and pin the
//! fail-open rule that a healthy account is never skipped by a stale, invalid
//! or absent cache entry.
//!
//! The fight against `~/.9router` never happens here: every state is built by
//! `test_support` from an in-memory DB and a throwaway `DATA_DIR`.

use serde_json::{json, Value};

use server::chat::accounts::{get_provider_credentials, Selection};
use server::chat::antigravity_quota::QuotaCache;
use server::test_support::state;

const MODEL: &str = "claude-opus-4-6-thinking";
const FUTURE: &str = "2999-01-01T00:00:00.000Z";
const FUTURE_MS: i64 = 32_472_144_000_000;
/// `Date.parse("2026-08-26T00:00:00.000Z")` — the vitest `setSystemTime`.
const NOW: i64 = 1_787_702_400_000;

/// Insert a connection the way the dashboard does and return its real id —
/// `create_provider_connection` mints one, exactly like the source's add flow.
fn add_connection(state: &server::state::AppState, email: &str) -> String {
    let conn = json!({
        "provider": "antigravity",
        "authType": "oauth",
        "name": email,
        "email": email,
        "accessToken": "token",
        "isActive": true,
        "providerSpecificData": {},
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection row")
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .expect("created id")
}

fn pick(state: &server::state::AppState, model: &str) -> Option<Selection> {
    get_provider_credentials(state, "antigravity", &[], Some(model), Some(model)).expect("select")
}

fn connection_id(selection: Option<Selection>) -> Option<String> {
    match selection {
        Some(Selection::Credentials(v)) => v
            .get("connectionId")
            .and_then(Value::as_str)
            .map(str::to_string),
        _ => None,
    }
}

/// Cache a synthesized 0 % reading the way the strike breaker writes it.
async fn block_pair(
    state: &server::state::AppState,
    connection_id: &str,
    model: &str,
    until: i64,
    now: i64,
) {
    // A realistic first-attempt clock: at `0` the source's own gate
    // (`now - (last || 0) < 30s`) would skip the write.
    let mut quotas = serde_json::Map::new();
    quotas.insert(
        model.to_string(),
        json!({
            "remainingPercentage": 0,
            "resetAt": combo_core::account::iso_from_ms(until),
        }),
    );
    let body = json!({ "quotas": Value::Object(quotas) });
    state
        .antigravity_quota
        .refresh_with(connection_id, now, || async { Some(body) })
        .await;
}

#[tokio::test]
async fn an_exhausted_pair_is_skipped_and_the_next_account_is_chosen() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    let b = add_connection(&state, "b@example.com");
    block_pair(&state, &a, MODEL, FUTURE_MS, NOW).await;

    assert_eq!(connection_id(pick(&state, MODEL)), Some(b));
}

#[tokio::test]
async fn a_healthy_account_is_never_blocked_by_a_stale_reading() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    // 0 % but the reset already passed: the source requires a *future* resetAt.
    block_pair(&state, &a, MODEL, 1_000, NOW).await;

    assert_eq!(connection_id(pick(&state, MODEL)), Some(a));
}

#[tokio::test]
async fn an_optimistic_reading_does_not_block() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    let body = json!({ "quotas": { MODEL: { "remainingPercentage": 42, "resetAt": FUTURE } } });
    state
        .antigravity_quota
        .refresh_with(&a, NOW, || async { Some(body) })
        .await;

    assert_eq!(connection_id(pick(&state, MODEL)), Some(a));
}

#[tokio::test]
async fn an_invalid_reset_at_does_not_block() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    let body = json!({ "quotas": { MODEL: { "remainingPercentage": 0, "resetAt": "nope" } } });
    state
        .antigravity_quota
        .refresh_with(&a, NOW, || async { Some(body) })
        .await;

    assert_eq!(connection_id(pick(&state, MODEL)), Some(a));
}

#[tokio::test]
async fn a_failed_quota_lookup_leaves_the_healthy_account_selectable() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    // Usage endpoint error/forbidden: `{ message, quotas: {} }` preserves the
    // (empty) cache; no opinion means no skip.
    state
        .antigravity_quota
        .refresh_with(&a, NOW, || async {
            Some(json!({ "message": "forbidden", "quotas": {} }))
        })
        .await;

    assert_eq!(connection_id(pick(&state, MODEL)), Some(a));
}

#[tokio::test]
async fn every_account_blocked_reports_the_reset_time() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    block_pair(&state, &a, MODEL, FUTURE_MS, NOW).await;

    match pick(&state, MODEL) {
        Some(Selection::AllRateLimited(info)) => {
            assert_eq!(info.retry_after, FUTURE);
        }
        other => panic!("expected AllRateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn a_different_provider_never_reads_the_antigravity_cache() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    block_pair(&state, &a, MODEL, FUTURE_MS, NOW).await;
    // No model passed: the source skips the pre-filter entirely.
    let selection =
        get_provider_credentials(&state, "antigravity", &[], None, None).expect("select");
    assert_eq!(connection_id(selection), Some(a));
}

#[tokio::test]
async fn a_success_clears_only_the_synthesized_block() {
    let state = state();
    let a = add_connection(&state, "a@example.com");
    // SEEDED BY THE STRIKE PATH: only that path records a block for
    // `clearAntigravityStrikes` to remove — a plain exhausted refresh stays.
    // The pre-filter compares against the wall clock, so the strike episode
    // must also be dated ahead of it (FUTURE_MS, not the vitest fake clock).
    let optimistic = json!({ "remainingPercentage": 90, "resetAt": FUTURE });
    for step in 0..3 {
        state.antigravity_quota.record_error(
            &a,
            429,
            MODEL,
            Some(&optimistic),
            FUTURE_MS + step * 25_000,
        );
    }
    assert_eq!(connection_id(pick(&state, MODEL)), None);

    state.antigravity_quota.clear_strikes(&a, MODEL);
    assert_eq!(connection_id(pick(&state, MODEL)), Some(a.clone()));

    // A real upstream 0 % reading is not touched by a success.
    block_pair(&state, &a, MODEL, FUTURE_MS, 200_000).await;
    assert_eq!(connection_id(pick(&state, MODEL)), None);
    state.antigravity_quota.clear_strikes(&a, MODEL);
    assert_eq!(connection_id(pick(&state, MODEL)), None);
}

#[tokio::test]
async fn a_fresh_quota_cache_starts_empty() {
    // `getAntigravityQuotaCache().clear()` in the vitest `beforeEach` has the
    // same meaning: one process, one cache, no cross-request leakage.
    let cache = QuotaCache::default();
    assert!(cache.cached_quota("ag-a", MODEL).is_none());
}
