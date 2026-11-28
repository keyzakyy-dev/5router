#![cfg(feature = "test-hooks")]

//! The usage route's token refresh over a per-connection proxy.
//!
//! `usage/[connectionId]/route.js:55` calls
//! `executor.refreshCredentials(credentials, console, proxyOptions)` — so a
//! connection bound to a proxy pool must reach the **token endpoint** through
//! it too, not just the usage GET. The chat lane passes no proxy
//! (`checkAndRefreshToken(provider, credentials)`), which is why
//! `ensure_fresh_credentials` keeps its plain form.
//!
//! Every connection row lives in an in-memory DB and carries the literal token
//! `"old-refresh"`; the token endpoint is the test hook, never a real provider.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

type Wire = Arc<Mutex<Vec<String>>>;

async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

/// A token endpoint that records every hit and answers a fresh token.
async fn mock_token_endpoint() -> (String, Wire) {
    let seen: Wire = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State(seen): State<Wire>, uri: axum::http::Uri| async move {
                seen.lock().unwrap().push(uri.path().to_string());
                Json(json!({
                    "access_token": "fresh-access",
                    "expires_in": 3600,
                }))
                .into_response()
            },
        ))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A forward proxy on a raw listener: records the absolute-form target and
/// forwards the POST, so the token endpoint still answers the real request.
async fn mock_proxy() -> (String, Wire) {
    let seen: Wire = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    let seen_for_task = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let seen = seen_for_task.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 65536];
                let mut n = 0usize;
                while n < buf.len() {
                    let read = socket.read(&mut buf[n..]).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    n += read;
                    if String::from_utf8_lossy(&buf[..n]).contains("\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let mut lines = head.split("\r\n");
                let request_line = lines.next().unwrap_or("");
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or("POST").to_string();
                let target = parts.next().unwrap_or("").to_string();
                seen.lock().unwrap().push(target.clone());

                let (mut headers, body) = (Vec::new(), Vec::new());
                if let Some((h, b)) = head.split_once("\r\n\r\n") {
                    for line in h.lines().skip(1) {
                        if let Some((name, value)) = line.split_once(':') {
                            let name = name.trim();
                            if name.eq_ignore_ascii_case("host")
                                || name.eq_ignore_ascii_case("connection")
                                || name.eq_ignore_ascii_case("proxy-connection")
                                || name.eq_ignore_ascii_case("content-length")
                                || name.is_empty()
                            {
                                continue;
                            }
                            headers.push((name.to_string(), value.trim().to_string()));
                        }
                    }
                    let _ = b;
                }
                let mut forwarded = reqwest::Client::new().request(
                    reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::POST),
                    &target,
                );
                for (name, value) in headers {
                    forwarded = forwarded.header(name, value);
                }
                let body_vec = body;
                forwarded = forwarded.body(body_vec);
                let mut reply = match forwarded.send().await {
                    Ok(res) => {
                        let status = res.status();
                        let bytes = res.bytes().await.unwrap_or_default();
                        let mut out = format!(
                            "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            status.as_u16(),
                            bytes.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&bytes);
                        out
                    }
                    Err(e) => format!(
                        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        e.to_string().len(),
                        e
                    )
                    .into_bytes(),
                };
                reply.push(0);
                let _ = socket.write_all(&reply).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

/// A state whose OAuth connection is due for a refresh and references `psd`.
fn state_with(token: &str, psd: Value) -> Arc<server::state::AppState> {
    let state = server::test_support::state();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let mut data = psd;
    data["baseUrl"] = json!("http://127.0.0.1:9"); // never reached
    let conn = json!({
        "provider": "claude",
        "name": "claude-refresh",
        "authType": "oauth",
        "isActive": true,
        "refreshToken": token,
        "accessToken": "stale-access",
        // Already expired, so the usage route refreshes before the handler.
        "expiresAt": "2020-01-01T00:00:00.000Z",
        "providerSpecificData": data,
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    state
}

async fn get_usage(state: Arc<server::state::AppState>) -> (StatusCode, Value) {
    let id = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("claude"),
            is_active: None,
        },
    )
    .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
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

/// Drive the usage route and report `(status, endpoint hits, proxy hits)`.
///
/// The route refreshes the expired OAuth connection first, so every token POST
/// happens before the handler's own (stubbed, unreachable) vendor call.
async fn run(
    state: Arc<server::state::AppState>,
    endpoint: &str,
    token_wire: &Wire,
    proxy_wire: &Wire,
) -> (StatusCode, usize, usize) {
    let _hook = server::test_hooks::token_url_override(endpoint);
    let (status, _) = get_usage(state).await;
    let tokens = token_wire.lock().unwrap().len();
    let proxied = proxy_wire
        .lock()
        .unwrap()
        .iter()
        .filter(|target| target.contains("token") || target.contains(host_of(endpoint).as_str()))
        .count();
    (status, tokens, proxied)
}

/// The `host[:port]` part of a URL, i.e. what an absolute-form target starts with.
fn host_of(url: &str) -> String {
    url.split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(rest).to_string())
        .unwrap_or_default()
}

/// No pool: the refresh token POST goes straight to the endpoint, so the proxy
/// never sees it — even though a (disabled) legacy proxy URL is present.
#[tokio::test]
async fn a_plain_connection_refreshes_directly() {
    let _guard = lock().await;
    let (endpoint, token_wire) = mock_token_endpoint().await;
    let (proxy, proxy_wire) = mock_proxy().await;
    let state = state_with("direct-refresh", json!({ "connectionProxyUrl": proxy }));

    let (_, tokens, proxied) = run(state, &endpoint, &token_wire, &proxy_wire).await;
    assert_eq!(tokens, 1, "the refresh ran");
    assert_eq!(proxied, 0, "and it did not travel through the proxy");
}

/// An active pool carries the refresh POST as well as the usage GET.
#[tokio::test]
async fn an_active_pool_carries_the_refresh_post() {
    let _guard = lock().await;
    let (endpoint, token_wire) = mock_token_endpoint().await;
    let (proxy, proxy_wire) = mock_proxy().await;

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({ "name": "refresh-pool", "proxyUrl": proxy, "type": "http", "isActive": true }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().unwrap().to_string();
    let state = state_with_for(&state, "pool-refresh", json!({ "proxyPoolId": pool_id }));

    let (_, tokens, proxied) = run(state, &endpoint, &token_wire, &proxy_wire).await;
    assert_eq!(tokens, 1, "the refresh ran once");
    assert_eq!(proxied, 1, "and it went through the pool");
}

/// The usage route forces `strictProxy:false`, so a dead pool falls back to a
/// direct refresh instead of failing the request — the source's own behaviour
/// for this route (it does **not** inherit the pool's strictness).
#[tokio::test]
async fn a_dead_pool_still_refreshes_directly() {
    let _guard = lock().await;
    let (endpoint, token_wire) = mock_token_endpoint().await;

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({ "name": "dead", "proxyUrl": "http://127.0.0.1:1", "type": "http",
                 "isActive": true, "strictProxy": true }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().unwrap().to_string();
    let state = state_with_for(
        &state,
        "dead-pool-refresh",
        json!({ "proxyPoolId": pool_id }),
    );

    let proxy_wire: Wire = Arc::default();
    let (_, tokens, _) = run(state, &endpoint, &token_wire, &proxy_wire).await;
    assert_eq!(tokens, 1, "the refresh happened");
}

/// Insert the connection into an existing state (so a pool created there is
/// visible), then return the state.
fn state_with_for(
    state: &Arc<server::state::AppState>,
    token: &str,
    psd: Value,
) -> Arc<server::state::AppState> {
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let mut data = psd;
    data["baseUrl"] = json!("http://127.0.0.1:9");
    db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "claude",
            "name": "claude-refresh",
            "authType": "oauth",
            "isActive": true,
            "refreshToken": token,
            "accessToken": "stale-access",
            "expiresAt": "2020-01-01T00:00:00.000Z",
            "providerSpecificData": data,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    state.clone()
}
