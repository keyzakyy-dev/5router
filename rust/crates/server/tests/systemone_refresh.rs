//! Run with `cargo test -p server --features test-hooks`.
#![cfg(feature = "test-hooks")]

//! `/v1/systemone` refreshes before the upstream call (ADR-146).
//!
//! The source runs `checkAndRefreshToken` in `systemone.js:133` and
//! `systemoneRouter.js:65`, before the decision payload is forwarded. A route
//! that skipped it would send the token the provider already considers stale.
//!
//! The refresh itself is `codex`'s registry endpoint, redirected to a local mock
//! by the `test-hooks` seam; the systemone target is the connection's own
//! `providerSpecificData.baseUrl` override, which is how the route reaches a mock
//! for a provider with no `systemoneConfig`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

/// The `Authorization` headers the systemone target received.
#[derive(Clone, Default)]
struct SeenAuth(Arc<Mutex<Vec<String>>>);

async fn record_auth(State(seen): State<SeenAuth>, headers: axum::http::HeaderMap) -> Response {
    seen.0.lock().unwrap().push(
        headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string(),
    );
    Json(json!({"answers": {"ok": true}})).into_response()
}

async fn decision_mock() -> (String, SeenAuth) {
    let seen = SeenAuth::default();
    let app = Router::new().route("/v1/systemone", post(record_auth).with_state(seen.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

/// A rotating token endpoint: the presented token must be the current one.
async fn token_endpoint(State(current): State<Arc<Mutex<String>>>) -> Response {
    let mut guard = current.lock().unwrap();
    if *guard == "rt-initial" {
        *guard = "rt-rotated".into();
    }
    Json(json!({
        "access_token": "at-fresh",
        "refresh_token": *guard,
        "expires_in": 3600,
    }))
    .into_response()
}

async fn token_mock() -> String {
    let app = Router::new()
        .route("/token", post(token_endpoint))
        .with_state(Arc::new(Mutex::new("rt-initial".to_string())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}/token")
}

async fn env_guard() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

fn create_key(state: &server::state::AppState) -> String {
    db_repos::api_keys::create_api_key(
        &state.db,
        "test",
        "machine-test",
        "key-test",
        "secret-test",
        "2026-01-01T00:00:00.000Z",
    )
    .expect("api key")["key"]
        .as_str()
        .expect("key text")
        .to_string()
}

fn add_oauth_connection(
    state: &server::state::AppState,
    provider: &str,
    base_url: &str,
    expires_at: &str,
) -> String {
    let conn = json!({
        "provider": provider,
        "name": "systemone",
        "isActive": true,
        "authType": "oauth",
        "accessToken": "at-stale",
        "refreshToken": "rt-initial",
        "expiresAt": expires_at,
        "providerSpecificData": {"baseUrl": base_url},
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection")["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn call(state: Arc<server::state::AppState>, key: &str, model: &str) -> (StatusCode, Value) {
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/systemone")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({"model": model, "state": {"x": 1}, "questions": {"q": 1}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn systemone_sends_the_refreshed_token_when_the_stored_one_is_due() {
    let _serial = env_guard().await;
    let token_url = token_mock().await;
    let _url_hook = server::test_hooks::token_url_override(&token_url);

    let (base, seen) = decision_mock().await;
    let state = server::test_support::state();
    let key = create_key(&state);
    let id = add_oauth_connection(
        &state,
        "codex",
        &format!("{base}/v1/systemone"),
        "2020-01-01T00:00:00.000Z",
    );

    let (status, body) = call(state.clone(), &key, "codex/gpt-mock").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let auths = seen.0.lock().unwrap().clone();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0], "Bearer at-fresh", "the stale token was forwarded");

    let stored = db_repos::connections::get_provider_connection_by_id(&state.db, &id)
        .unwrap()
        .unwrap();
    assert_eq!(
        stored["refreshToken"], "rt-rotated",
        "rotation not persisted"
    );
    assert_eq!(stored["accessToken"], "at-fresh");
}

#[tokio::test]
async fn systemone_leaves_a_fresh_token_alone() {
    let _serial = env_guard().await;
    let token_url = token_mock().await;
    let _url_hook = server::test_hooks::token_url_override(&token_url);

    let (base, seen) = decision_mock().await;
    let state = server::test_support::state();
    let key = create_key(&state);
    // `claude` has no `maxRefreshAgeMs`; a future expiry is genuinely fresh.
    add_oauth_connection(
        &state,
        "claude",
        &format!("{base}/v1/systemone"),
        "2099-01-01T00:00:00.000Z",
    );

    let (status, body) = call(state, &key, "claude/gpt-mock").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let auths = seen.0.lock().unwrap().clone();
    assert_eq!(auths, vec!["Bearer at-stale".to_string()]);
}

#[tokio::test]
async fn systemone_does_not_refresh_an_api_key_connection() {
    let _serial = env_guard().await;
    let (base, seen) = decision_mock().await;
    let state = server::test_support::state();
    let key = create_key(&state);
    let conn = json!({
        "provider": "codex",
        "name": "apikey",
        "isActive": true,
        "authType": "apikey",
        "apiKey": "sk-live",
        "providerSpecificData": {"baseUrl": format!("{base}/v1/systemone")},
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");

    let (status, body) = call(state, &key, "codex/gpt-mock").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        seen.0.lock().unwrap().clone(),
        vec!["Bearer sk-live".to_string()]
    );
}
