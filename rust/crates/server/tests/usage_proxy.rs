#![cfg(feature = "test-hooks")]

//! The usage lane's per-connection proxy (`proxyAwareFetch` parity).
//!
//! These tests prove the **wire**: a connection bound to a proxy pool reaches
//! the vendor through that proxy, and a connection with no pool still goes
//! direct. The mock proxy here is a plain HTTP forward proxy (absolute-form
//! request line), which is what `reqwest::Proxy::all` sends for an `http:`
//! target, so nothing about the vendor call is faked out — only its hop.
//!
//! Security note: every connection row is created in an in-memory DB, the
//! tokens are the literal `"token"`, and both the mock proxy and the mock
//! vendor bind `127.0.0.1:0`. Nothing here touches `~/.9router` or a real
//! credential.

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

/// A mock vendor that answers any path with `body`.
async fn mock_vendor(body: Value) -> (String, Wire) {
    let wire: Wire = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State((wire, body)): State<(Wire, Arc<Value>)>, uri: axum::http::Uri| async move {
                wire.lock().unwrap().push(uri.path().to_string());
                Json(body.as_ref().clone()).into_response()
            },
        ))
        .with_state((wire.clone(), Arc::new(body)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), wire)
}

/// A forward proxy built on a raw listener: it records the absolute-form
/// request target and then **forwards the GET**, so the vendor still observes
/// the real request. The assertion is therefore about where the hop went, not
/// about a replayed canned reply.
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
                let mut buf = vec![0u8; 16384];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let target = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                seen.lock().unwrap().push(target.clone());
                // Forward the method/headers as received; only the request line
                // went absolute-form.
                let method = head
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().next())
                    .unwrap_or("GET")
                    .to_string();
                let mut forwarded = reqwest::Client::new().request(
                    reqwest::Method::from_bytes(method.as_bytes()).unwrap_or(reqwest::Method::GET),
                    &target,
                );
                for line in head.lines().skip(1) {
                    if let Some((name, value)) = line.split_once(':') {
                        let name = name.trim();
                        if name.eq_ignore_ascii_case("host")
                            || name.eq_ignore_ascii_case("proxy-connection")
                            || name.eq_ignore_ascii_case("connection")
                            || name.is_empty()
                        {
                            continue;
                        }
                        forwarded = forwarded.header(name, value.trim());
                    }
                }
                let mut reply = match forwarded.send().await {
                    Ok(res) => {
                        let status = res.status();
                        let body = res.bytes().await.unwrap_or_default();
                        let mut out = format!(
                            "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            status.as_u16(),
                            body.len()
                        )
                        .into_bytes();
                        out.extend_from_slice(&body);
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

/// Insert the connection and GET `/api/usage/{id}` through the real router.
async fn call_usage(provider: &str, data: Value, mock_url: &str) -> (StatusCode, Value) {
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
    let auth_type = if data.get("accessToken").is_some() {
        "oauth"
    } else {
        "apikey"
    };
    let mut conn_body = json!({
        "provider": provider,
        "name": format!("{provider}-usage"),
        "authType": auth_type,
        "isActive": true,
    });
    if let (Some(fields), Some(extra)) = (conn_body.as_object_mut(), data.as_object()) {
        for (k, v) in extra {
            fields.insert(k.clone(), v.clone());
        }
    }
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &conn_body,
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let _guard = server::test_hooks::usage_url_override(mock_url);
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

/// No proxy configured: the vendor sees the request, the proxy sees nothing.
#[tokio::test]
async fn a_connection_without_a_proxy_goes_direct() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor(json!({ "buckets": [] })).await;
    let (proxy, proxy_wire) = mock_proxy().await;

    let (status, body) = call_usage(
        "groq",
        json!({
            "apiKey": "token",
            "providerSpecificData": {
                "proxyPoolId": proxy,
                // legacy fields off: a pool id alone must not enable routing
                "connectionProxyEnabled": false,
            },
        }),
        &vendor,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Groq"));
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
    assert!(
        proxy_wire.lock().unwrap().is_empty(),
        "no pool is resolved from a bare proxyPoolId"
    );
}

/// A usable pool (active + url) routes the request through it.
#[tokio::test]
async fn an_active_proxy_pool_carries_the_usage_request() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor(json!({ "buckets": [] })).await;
    let (proxy, proxy_wire) = mock_proxy().await;

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({
            "name": "usage-pool",
            "proxyUrl": proxy,
            "type": "http",
            "isActive": true,
            "noProxy": "",
            "strictProxy": true,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();

    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "groq",
            "name": "groq-usage",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "token",
            "providerSpecificData": { "proxyPoolId": pool_id },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let _guard = server::test_hooks::usage_url_override(&vendor);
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
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Groq"));
    // The proxy saw an absolute-form request for the vendor's own URL …
    let seen = proxy_wire.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one hop through the pool");
    assert_eq!(seen[0].trim_end_matches('/'), vendor.trim_end_matches('/'));
    // … and the vendor still got the real path.
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
}

/// An inactive pool is not usable, so the request stays direct. The source's
/// `isValidPool` gate is `isActive === true && proxyUrl`.
#[tokio::test]
async fn an_inactive_pool_does_not_route() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor(json!({ "buckets": [] })).await;
    let (proxy, proxy_wire) = mock_proxy().await;

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({
            "name": "idle-pool",
            "proxyUrl": proxy,
            "type": "http",
            "isActive": false,
            "noProxy": "",
            "strictProxy": false,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();

    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "groq",
            "name": "groq-usage",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "token",
            "providerSpecificData": { "proxyPoolId": pool_id },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let _guard = server::test_hooks::usage_url_override(&vendor);
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
    assert!(
        proxy_wire.lock().unwrap().is_empty(),
        "an inactive pool must not carry traffic"
    );
}

/// A legacy connection proxy (`connectionProxyEnabled` + URL) routes too.
#[tokio::test]
async fn a_legacy_connection_proxy_routes() {
    let _guard = lock().await;
    let (vendor, vendor_wire) = mock_vendor(json!({ "buckets": [] })).await;
    let (proxy, proxy_wire) = mock_proxy().await;

    let (status, body) = call_usage(
        "groq",
        json!({
            "apiKey": "token",
            "providerSpecificData": {
                "connectionProxyEnabled": true,
                "connectionProxyUrl": proxy,
            },
        }),
        &vendor,
    )
    .await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["plan"], json!("Groq"));
    assert_eq!(proxy_wire.lock().unwrap().len(), 1);
    assert_eq!(vendor_wire.lock().unwrap().len(), 1);
}

/// A regression guard for the quoting bug this work found:
/// `resolveConnectionProxyConfig` must read the raw string, not a re-quoted
/// JSON value — the pool id otherwise never matches and a bound connection
/// silently goes direct.
#[test]
fn a_pool_id_is_read_verbatim_not_json_quoted() {
    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({ "name": "p", "proxyUrl": "http://127.0.0.1:9", "type": "http", "isActive": true }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();
    let config = server::chat::accounts::resolve_connection_proxy_config(
        &state,
        &json!({ "proxyPoolId": format!("  {pool_id}  ") }),
    );
    // Trimmed, unquoted, and resolved to the pool's own URL.
    assert_eq!(config["connectionProxyPoolId"], json!(pool_id));
    assert_eq!(config["connectionProxyUrl"], json!("http://127.0.0.1:9"));
    assert_eq!(config["connectionProxyEnabled"], json!(true));
}

/// The resolved config the usage route hands to a handler, for one connection.
#[tokio::test]
async fn the_route_resolves_the_pool_for_a_connection() {
    let _guard = lock().await;
    let (proxy, _wire) = mock_proxy().await;
    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({
            "name": "diag-pool",
            "proxyUrl": proxy,
            "type": "http",
            "isActive": true,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();
    let config = server::chat::accounts::resolve_connection_proxy_config(
        &state,
        &json!({ "proxyPoolId": pool_id }),
    );
    assert_eq!(config["connectionProxyEnabled"], json!(true), "{config}");
    let options = server::usage::proxy::ProxyOptions::from_config(&config, false);
    assert!(
        options.resolve_for("https://api.groq.com/x").is_some(),
        "{config}"
    );
}

/// A relay pool (`type: "vercel"`) rewrites the hop: the request goes to the
/// relay's own origin carrying `x-relay-target` (the vendor origin) and
/// `x-relay-path` (its pathname + search), exactly as `proxyFetch.js`'s
/// `vercelRelayUrl` branch does. Nothing here can reach the vendor's real
/// host, so a success also proves the direct path was not taken.
#[tokio::test]
async fn a_relay_pool_rewrites_the_hop_and_carries_the_two_headers() {
    let _guard = lock().await;

    type RelaySeen = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;
    let seen: RelaySeen = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State(seen): State<RelaySeen>,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri| async move {
                let pairs: Vec<(String, String)> = headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_ascii_lowercase(),
                            v.to_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect();
                seen.lock().unwrap().push((uri.path().to_string(), pairs));
                Json(json!({ "buckets": [] })).into_response()
            },
        ))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let relay = format!("http://{addr}");

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({
            "name": "vercel-relay",
            "proxyUrl": relay,
            "type": "vercel",
            "isActive": true,
            "noProxy": "",
            "strictProxy": false,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();

    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "groq",
            "name": "groq-usage",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "token",
            "providerSpecificData": { "proxyPoolId": pool_id },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    // `.invalid` is guaranteed not to resolve, so only the relay can answer.
    let target = "http://vendor.invalid/openai/v1/models";
    let _guard = server::test_hooks::usage_url_override(target);
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "exactly one hop, and it went to the relay");
    let (path, headers) = &seen[0];
    assert_eq!(path, "/", "the relay answers at its own origin");
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(header("x-relay-target"), "http://vendor.invalid");
    assert_eq!(header("x-relay-path"), "/openai/v1/models");
    // The vendor's own auth header still rides along, unchanged.
    assert_eq!(header("authorization"), "Bearer token");
}

/// The relay header values are `new URL(...)` output, not the raw string —
/// pinned here through the same product path (a relay pool + a query string),
/// so a normalisation slip cannot hide behind a unit test alone.
#[tokio::test]
async fn the_relay_path_carries_the_query_and_no_origin_port_is_invented() {
    let _guard = lock().await;

    type RelaySeen = Arc<Mutex<Vec<(String, Vec<(String, String)>)>>>;
    let seen: RelaySeen = Arc::default();
    let app = Router::new()
        .fallback(any(
            |State(seen): State<RelaySeen>,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri| async move {
                let pairs = headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_ascii_lowercase(),
                            v.to_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect();
                seen.lock().unwrap().push((uri.path().to_string(), pairs));
                Json(json!({ "buckets": [] })).into_response()
            },
        ))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let relay = format!("http://{addr}");

    let state = server::test_support::state();
    let pool = db_repos::proxy_pools::create_proxy_pool(
        &state.db,
        &json!({
            "name": "vercel-relay-q",
            "proxyUrl": relay,
            "type": "vercel",
            "isActive": true,
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("pool");
    let pool_id = pool["id"].as_str().expect("pool id").to_string();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({ "requireLogin": false })
            )))],
        )
        .unwrap();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "groq",
            "name": "groq-usage-q",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "token",
            "providerSpecificData": { "proxyPoolId": pool_id },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().expect("connection id").to_string();

    let _guard =
        server::test_hooks::usage_url_override("https://API.Groq.com:443/v1/models?limit=5#frag");
    let res = server::app::router(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/usage/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let header = |name: &str| {
        seen[0]
            .1
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    // Lowercased host, default `:443` dropped, fragment removed, query kept.
    assert_eq!(header("x-relay-target"), "https://api.groq.com");
    assert_eq!(header("x-relay-path"), "/v1/models?limit=5");
}
