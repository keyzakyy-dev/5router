//! Run with `cargo test -p server --features test-hooks`.
#![cfg(feature = "test-hooks")]

//! Per-connection refresh serialization (ADR-146).
//!
//! The contract under test is the one the source's `withCredentialRefreshLock`
//! enforces: a connection whose provider **rotates the refresh token on every
//! refresh** (OpenAI, xAI) must not see two refreshes race. The loser of the
//! race reuses a token the winner already consumed, and the provider answers
//! `invalid_grant`, which logs the account out.
//!
//! The provider is `codex` — an OAuth provider the registry declares, so the
//! decision path is the real one — with only its token URL redirected to a
//! local mock by the `test-hooks` seam. Everything upstream of the POST (lock,
//! re-read under the lock, rotation adoption, write-back) is production code.
//!
//! These tests install one process-wide token-URL override, so they run one at
//! a time against a shared mutex.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;

/// Serializes the tests that install the process-wide token-URL override.
///
/// A tokio mutex: the guard is held across `await`s, so a `std` one would be a
/// thread-blocking hazard (and clippy's `await_holding_lock`).
async fn env_guard() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// What the mock token endpoint saw, in order, plus the live refresh token.
#[derive(Clone, Default)]
struct TokenLog {
    presented: Arc<Mutex<Vec<String>>>,
    current: Arc<Mutex<String>>,
    hits: Arc<Mutex<usize>>,
}

impl TokenLog {
    fn presented(&self) -> Vec<String> {
        self.presented.lock().unwrap().clone()
    }
    fn hits(&self) -> usize {
        *self.hits.lock().unwrap()
    }
    fn current(&self) -> String {
        self.current.lock().unwrap().clone()
    }
}

/// A token endpoint that honours rotation: the presented token must equal the
/// current one, otherwise the answer is `invalid_grant` — the failure mode that
/// revokes a session on the real providers.
async fn token_endpoint(State(log): State<TokenLog>, body: axum::body::Bytes) -> Response {
    *log.hits.lock().unwrap() += 1;
    let text = String::from_utf8_lossy(&body);
    let presented = text
        .split('&')
        .find_map(|pair| pair.strip_prefix("refresh_token="))
        .unwrap_or("")
        .to_string();
    log.presented.lock().unwrap().push(presented.clone());

    // Overlap the callers: without the lock they would all read `current`
    // before any of them rotated it.
    tokio::time::sleep(Duration::from_millis(40)).await;

    let mut current = log.current.lock().unwrap();
    if presented != *current {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "invalid_grant"})),
        )
            .into_response();
    }
    let hit = *log.hits.lock().unwrap();
    let next = format!("rt-{hit}");
    *current = next.clone();
    Json(json!({
        "access_token": format!("at-{hit}"),
        "refresh_token": next,
        "expires_in": 3600,
    }))
    .into_response()
}

async fn token_mock(initial: &str) -> (String, TokenLog) {
    let log = TokenLog {
        current: Arc::new(Mutex::new(initial.to_string())),
        ..Default::default()
    };
    let app = Router::new()
        .route("/token", post(token_endpoint))
        .with_state(log.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/token"), log)
}

fn add_connection_for(
    state: &server::state::AppState,
    provider: &str,
    name: &str,
    token: &str,
) -> String {
    let conn = json!({
        "provider": provider,
        "name": name,
        "isActive": true,
        "authType": "oauth",
        "accessToken": "at-stale",
        "refreshToken": token,
        "expiresAt": "2020-01-01T00:00:00.000Z",
        "models": ["gpt-mock"],
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection")["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn add_connection(state: &server::state::AppState, name: &str, token: &str) -> String {
    add_connection_for(state, "codex", name, token)
}

// --------------------------------------------------------------- concurrency

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_refreshes_for_one_connection_rotate_once() {
    let _serial = env_guard().await;
    let (url, log) = token_mock("rt-initial").await;
    let _url_hook = server::test_hooks::token_url_override(&url);

    let state = server::test_support::state();
    let id = add_connection(&state, "rotator", "rt-initial");
    let conn = db_repos::connections::get_provider_connection_by_id(&state.db, &id)
        .unwrap()
        .unwrap();

    // Two proactive callers and one forced (401-retry) caller race.
    let first =
        server::services::token_refresh::ensure_fresh_credentials(&state, "codex", &conn, false);
    let second =
        server::services::token_refresh::ensure_fresh_credentials(&state, "codex", &conn, false);
    let third =
        server::services::token_refresh::ensure_fresh_credentials(&state, "codex", &conn, true);
    let (a, b, c) = tokio::join!(first, second, third);

    let presented = log.presented();
    assert_eq!(
        presented.iter().filter(|t| *t == "rt-initial").count(),
        1,
        "the original refresh token must be presented exactly once, saw {presented:?}"
    );
    assert!(
        presented
            .iter()
            .all(|t| t == "rt-initial" || t.starts_with("rt-")),
        "a caller re-sent a token the mock would have rejected: {presented:?}"
    );

    // Every caller ends with the same valid credential, and it is persisted.
    let final_token = log.current();
    for (i, (out, refreshed)) in [a, b, c].into_iter().enumerate() {
        assert!(refreshed, "caller {i} got no credentials back: {out}");
        assert_eq!(
            out["refreshToken"], final_token,
            "caller {i} kept a stale token"
        );
        assert!(
            out["accessToken"]
                .as_str()
                .is_some_and(|t| t.starts_with("at-")),
            "caller {i} kept the stale access token: {out}"
        );
    }
    let stored = db_repos::connections::get_provider_connection_by_id(&state.db, &id)
        .unwrap()
        .unwrap();
    assert_eq!(stored["refreshToken"], final_token, "not persisted");
}

/// Two connections holding the **same** refresh token (bulk import, or a
/// re-imported kiro token) must not both POST it. Their connection ids differ,
/// so the per-connection lock cannot serialize them; the token-keyed dedup is
/// what turns the second POST into a reuse (`dedupRefresh` in
/// `open-sse/services/tokenRefresh/dedup.js`). Without it the mock answers
/// `invalid_grant` and the session is revoked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_sharing_a_refresh_token_rotate_it_once() {
    let _serial = env_guard().await;
    let (url, log) = token_mock("rt-shared").await;
    let _url_hook = server::test_hooks::token_url_override(&url);

    let state = server::test_support::state();
    let a_id = add_connection(&state, "a", "rt-shared");
    let b_id = add_connection(&state, "b", "rt-shared");
    let a = db_repos::connections::get_provider_connection_by_id(&state.db, &a_id)
        .unwrap()
        .unwrap();
    let b = db_repos::connections::get_provider_connection_by_id(&state.db, &b_id)
        .unwrap()
        .unwrap();

    let (ra, rb) = tokio::join!(
        server::services::token_refresh::ensure_fresh_credentials(&state, "codex", &a, false),
        server::services::token_refresh::ensure_fresh_credentials(&state, "codex", &b, false),
    );

    assert!(ra.1, "connection a did not refresh: {}", ra.0);
    assert!(rb.1, "connection b did not refresh: {}", rb.0);
    assert_eq!(
        log.presented(),
        vec!["rt-shared".to_string()],
        "the shared refresh token was presented twice"
    );
    // Both callers end with the rotated credential the one POST returned.
    assert_eq!(ra.0["refreshToken"], log.current());
    assert_eq!(rb.0["refreshToken"], log.current());
}

// ---------------------------------------------------------------- freshness

#[tokio::test]
async fn a_fresh_token_is_not_refreshed() {
    let _serial = env_guard().await;
    let (url, log) = token_mock("rt-initial").await;
    let _url_hook = server::test_hooks::token_url_override(&url);

    let state = server::test_support::state();
    // `claude` has no `maxRefreshAgeMs`, so a future expiry really is fresh;
    // `codex` would still be due on age alone, which is its own contract.
    let id = add_connection_for(&state, "claude", "fresh", "rt-initial");
    db_repos::connections::update_provider_connection(
        &state.db,
        &id,
        &json!({"expiresAt": "2099-01-01T00:00:00.000Z"}),
        "2026-01-01T00:00:00.000Z",
    )
    .unwrap();
    let conn = db_repos::connections::get_provider_connection_by_id(&state.db, &id)
        .unwrap()
        .unwrap();

    let (out, refreshed) =
        server::services::token_refresh::ensure_fresh_credentials(&state, "claude", &conn, false)
            .await;
    assert!(!refreshed);
    assert_eq!(out["accessToken"], "at-stale");
    assert_eq!(
        log.hits(),
        0,
        "a fresh token must not hit the token endpoint"
    );
}

#[tokio::test]
async fn an_api_key_connection_is_never_refreshed() {
    let _serial = env_guard().await;
    let (url, log) = token_mock("rt-initial").await;
    let _url_hook = server::test_hooks::token_url_override(&url);

    let state = server::test_support::state();
    let (out, refreshed) = server::services::token_refresh::ensure_fresh_credentials(
        &state,
        "codex",
        &json!({"authType": "apikey", "apiKey": "sk-1"}),
        true,
    )
    .await;
    assert!(!refreshed);
    assert_eq!(out["apiKey"], "sk-1");
    assert_eq!(log.hits(), 0);
}
