#![cfg(feature = "test-hooks")]

//! `probeBedrockCredentials` through both dashboard paths: `GET
//! /api/providers/{id}/test` and `POST /api/providers/validate`.
//!
//! The mock stands in for `bedrock.<region>.amazonaws.com` (the **control**
//! plane, not `-runtime`), so what is asserted is the signed request and the
//! verdict mapping — in particular that `AccessDeniedException` counts as valid,
//! because a key that may not list models is still a working key.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<(String, std::collections::BTreeMap<String, String>)>>>;

async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

/// The control-plane mock; `reply` decides the verdict.
async fn mock_control(reply: impl Fn() -> Response + Send + Sync + 'static) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let reply = Arc::new(reply);
    let app = Router::new()
        .fallback(any(
            |State((seen, reply)): State<(Seen, Arc<dyn Fn() -> Response + Send + Sync>)>,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri,
             _body: Bytes| async move {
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
                reply()
            },
        ))
        .with_state((seen.clone(), reply));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn use_host(base: &str) -> server::test_hooks::ChatHostGuard {
    server::test_hooks::chat_host_override([(
        "https://bedrock.us-east-1.amazonaws.com".to_string(),
        base.to_string(),
    )])
}

/// The dashboard guard needs `requireLogin: false` (or a session); every other
/// route test sets it the same way.
fn open_state() -> Arc<server::state::AppState> {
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
    state
}

fn state_with_connection() -> (Arc<server::state::AppState>, String) {
    let state = open_state();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "bedrock",
            "name": "bedrock-probe",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "secret",
            "providerSpecificData": { "accessKeyId": "AKIA-TEST", "region": "us-east-1" },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    (state, conn["id"].as_str().unwrap().to_string())
}

async fn call(state: Arc<server::state::AppState>, request: Request<Body>) -> (StatusCode, Value) {
    let res = server::app::router(state).oneshot(request).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn test_request(id: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(format!("/api/providers/{id}/test"))
        .extension(axum::extract::ConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().unwrap(),
        ))
        .body(Body::empty())
        .unwrap()
}

fn validate_request(body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/providers/validate")
        .header("content-type", "application/json")
        .extension(axum::extract::ConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().unwrap(),
        ))
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// A 200 means the credentials work; the request is a signed GET on the
/// control-plane host.
#[tokio::test]
async fn the_test_route_probes_the_control_plane() {
    let _guard = lock().await;
    let (base, seen) = mock_control(|| Json(json!({ "modelSummaries": [] })).into_response()).await;
    let (state, id) = state_with_connection();
    let _hook = use_host(&base);

    let (status, body) = call(state, test_request(&id)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], json!(true), "{body}");
    assert!(body["error"].is_null(), "{body}");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "/foundation-models");
    let auth = seen[0].1.get("authorization").cloned().unwrap_or_default();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIA-TEST/"),
        "{auth}"
    );
    assert!(seen[0].1.contains_key("x-amz-date"));
}

/// `AccessDeniedException` is not a credential failure.
#[tokio::test]
async fn access_denied_still_means_the_key_works() {
    let _guard = lock().await;
    let (base, _seen) = mock_control(|| {
        let mut res = Json(json!({ "message": "no list permission" })).into_response();
        *res.status_mut() = StatusCode::FORBIDDEN;
        res.headers_mut().insert(
            "x-amzn-errortype",
            "AccessDeniedException:ListFoundationModels"
                .parse()
                .unwrap(),
        );
        res
    })
    .await;
    let (state, id) = state_with_connection();
    let _hook = use_host(&base);

    let (_, body) = call(state, test_request(&id)).await;
    assert_eq!(body["valid"], json!(true), "{body}");
}

/// Any other rejection names the type and the provider's message.
#[tokio::test]
async fn a_rejection_is_reported_with_its_type() {
    let _guard = lock().await;
    let (base, _seen) = mock_control(|| {
        let mut res = Json(json!({ "message": "The security token is invalid" })).into_response();
        *res.status_mut() = StatusCode::FORBIDDEN;
        res.headers_mut().insert(
            "x-amzn-errortype",
            "UnrecognizedClientException:foo".parse().unwrap(),
        );
        res
    })
    .await;
    let (state, id) = state_with_connection();
    let _hook = use_host(&base);

    let (_, body) = call(state, test_request(&id)).await;
    assert_eq!(body["valid"], json!(false), "{body}");
    let error = body["error"].as_str().unwrap_or("");
    assert!(error.contains("UnrecognizedClientException"), "{error}");
    assert!(error.contains("security token is invalid"), "{error}");
}

/// Incomplete static keys fail before any request, with the fixable message.
#[tokio::test]
async fn incomplete_credentials_fail_without_a_call() {
    let _guard = lock().await;
    let (base, seen) = mock_control(|| Json(json!({})).into_response()).await;
    let state = open_state();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "bedrock",
            "name": "bedrock-partial",
            "authType": "apikey",
            "isActive": true,
            // No apiKey: the secret is missing.
            "providerSpecificData": { "accessKeyId": "AKIA-TEST", "region": "us-east-1" },
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().unwrap().to_string();
    let _hook = use_host(&base);

    let (_, body) = call(state, test_request(&id)).await;
    assert_eq!(body["valid"], json!(false), "{body}");
    assert!(body["error"]
        .as_str()
        .unwrap_or("")
        .contains("static credentials are incomplete"));
    assert!(seen.lock().unwrap().is_empty(), "nothing was sent");
}

/// The validate route takes the raw form instead of a stored connection.
#[tokio::test]
async fn the_validate_route_probes_a_raw_form() {
    let _guard = lock().await;
    let (base, seen) = mock_control(|| Json(json!({ "modelSummaries": [] })).into_response()).await;
    let _hook = use_host(&base);
    let state = open_state();

    let (status, body) = call(
        state,
        validate_request(json!({
            "provider": "bedrock",
            "apiKey": "secret",
            "baseUrl": "https://bedrock-runtime.us-east-1.amazonaws.com",
            "providerSpecificData": { "accessKeyId": "AKIA-TEST", "region": "us-east-1" },
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], json!(true), "{body}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(seen.lock().unwrap()[0].0, "/foundation-models");
}
