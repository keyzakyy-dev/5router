#![cfg(feature = "test-hooks")]

//! The chat lane's per-connection proxy (`chatCore.handleChatCore`'s
//! `proxyOptions`), proven on the wire.
//!
//! | case | expected hop |
//! |---|---|
//! | pool active + reachable | through the pool's proxy |
//! | pool `type: "vercel"` | the relay origin, with `x-relay-target`/`-path` |
//! | pool inactive | direct |
//! | `strictProxy` with an unusable pool | refused, never direct |
//!
//! The upstream is a real loopback mock, so a case that says "direct" is direct
//! to a real server, not to a stubbed client. Every connection row lives in an
//! in-memory DB and carries the literal key `sk-mock`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

type Wire = Arc<Mutex<Vec<String>>>;

/// A registry-less provider id whose executor is the default one — the same
/// shape `chat_route.rs` uses, so the path under test is the generic executor.
const PROVIDER: &str = "openai-compatible-chat-00000000-0000-4000-8000-000000000001";

thread_local! {
    static TEST_KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

/// The upstream reply the mock serves — a minimal non-streaming completion.
fn completion() -> Response {
    Json(json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "model": "gpt-mock",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "hi" },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    }))
    .into_response()
}

/// A vendor mock; every hit is recorded.
async fn mock_vendor() -> (String, Wire) {
    let seen: Wire = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State(seen): State<Wire>, uri: axum::http::Uri| async move {
                seen.lock().unwrap().push(uri.path().to_string());
                completion()
            },
        ))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

/// A forward proxy on a raw listener: records the absolute-form target, then
/// forwards the POST so the vendor still answers the real request.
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
                // Read headers (and hope the body arrived with them).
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

                let (mut headers, mut body) = (Vec::new(), Vec::new());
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
                    body = b.as_bytes().to_vec();
                }

                let mut forwarded = reqwest::Client::new()
                    .request(
                        reqwest::Method::from_bytes(method.as_bytes())
                            .unwrap_or(reqwest::Method::POST),
                        &target,
                    )
                    .body(body);
                for (name, value) in headers {
                    forwarded = forwarded.header(name, value);
                }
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

/// One state holding both the pool (when asked for) and the connection, so the
/// id the connection references is really present in the DB it reads.
fn state_with(provider: &str, base_url: &str, psd: Value) -> Arc<server::state::AppState> {
    state_with_pool(provider, base_url, psd, None)
}

fn state_with_pool(
    provider: &str,
    base_url: &str,
    mut psd: Value,
    pool_data: Option<Value>,
) -> Arc<server::state::AppState> {
    let state = server::test_support::state();
    let created = db_repos::api_keys::create_api_key(
        &state.db,
        "test",
        "machine-test",
        "key-test",
        "secret-test",
        "2026-01-01T00:00:00.000Z",
    )
    .expect("api key");
    let key = created["key"].as_str().expect("key text").to_string();
    TEST_KEY.with(|cell| *cell.borrow_mut() = Some(key));
    if let Some(pool_data) = pool_data {
        let created = db_repos::proxy_pools::create_proxy_pool(
            &state.db,
            &pool_data,
            "2026-01-01T00:00:00.000Z",
        )
        .expect("pool");
        psd["proxyPoolId"] = created["id"].clone();
    }
    // The registry name is what the executor becomes, so a "custom" provider
    // uses the same default executor as the real one (`openai-compatible-chat-…`
    // style), which is the path under test here.
    let mut data = psd;
    data["baseUrl"] = json!(base_url);
    let conn = json!({
        "provider": provider,
        "name": "mock",
        "isActive": true,
        "apiKey": "sk-mock",
        "providerSpecificData": data,
        "models": ["gpt-mock"],
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    state
}

async fn post_chat(state: Arc<server::state::AppState>) -> StatusCode {
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header(
                    "authorization",
                    format!("Bearer {}", TEST_KEY.with(|c| c.borrow().clone()).unwrap()),
                )
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({
                        "model": format!("{PROVIDER}/gpt-mock"),
                        "messages": [{ "role": "user", "content": "hi" }],
                        "stream": false,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    res.status()
}

/// No pool: the vendor is reached directly.
#[tokio::test]
async fn a_plain_connection_goes_direct() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor().await;
    let (proxy, proxy_wire) = mock_proxy().await;
    let state = state_with(PROVIDER, &vendor, json!({ "connectionProxyUrl": proxy }));
    assert_eq!(post_chat(state).await, StatusCode::OK);
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
    assert!(proxy_wire.lock().unwrap().is_empty());
}

/// An active pool carries the chat request too, not just the usage lane.
#[tokio::test]
async fn an_active_pool_carries_the_chat_request() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor().await;
    let (proxy, proxy_wire) = mock_proxy().await;
    let state = state_with_pool(
        PROVIDER,
        &vendor,
        json!({}),
        Some(json!({ "name": "chat-pool", "proxyUrl": proxy, "type": "http", "isActive": true })),
    );
    assert_eq!(post_chat(state).await, StatusCode::OK);
    let seen = proxy_wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "the hop went through the pool");
    assert!(
        seen[0].starts_with(&vendor),
        "absolute-form vendor URL: {seen:?}"
    );
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
}

/// A relay pool rewrites the hop and carries the two relay headers.
#[tokio::test]
async fn a_relay_pool_rewrites_the_chat_hop() {
    let _guard = lock().await;

    type RelaySeen = Arc<Mutex<Vec<Vec<(String, String)>>>>;
    let seen: RelaySeen = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State(seen): State<RelaySeen>, headers: axum::http::HeaderMap| async move {
                let pairs = headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_ascii_lowercase(),
                            v.to_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect();
                seen.lock().unwrap().push(pairs);
                completion()
            },
        ))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let relay = format!("http://{addr}");

    // `.invalid` cannot resolve, so only the relay can answer — a success is
    // proof the direct path was not taken.
    let state = state_with_pool(
        PROVIDER,
        "http://vendor.invalid",
        json!({}),
        Some(json!({ "name": "relay", "proxyUrl": relay, "type": "vercel", "isActive": true })),
    );

    assert_eq!(post_chat(state).await, StatusCode::OK);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one hop, at the relay");
    let header = |name: &str| {
        seen[0]
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(header("x-relay-target"), "http://vendor.invalid");
    assert_eq!(header("x-relay-path"), "/chat/completions");
}

/// `strictProxy` on an unusable pool must refuse, never fall back to direct —
/// the leak `#4333` exists to prevent.
#[tokio::test]
async fn a_strict_unusable_pool_refuses_instead_of_going_direct() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor().await;
    let state = state_with_pool(
        PROVIDER,
        &vendor,
        json!({}),
        Some(
            json!({ "name": "dead", "proxyUrl": "http://127.0.0.1:1", "type": "http",
                     "isActive": true, "strictProxy": true }),
        ),
    );

    let status = post_chat(state).await;
    assert!(
        status.is_server_error() || status == StatusCode::BAD_GATEWAY,
        "{status}"
    );
    assert!(
        vendor_wire.lock().unwrap().is_empty(),
        "a strict pool must not leak the request directly"
    );
}
