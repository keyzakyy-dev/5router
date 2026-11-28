#![cfg(feature = "test-hooks")]

//! `POST /v1/chat/completions` for Bedrock: SigV4 on the wire, `redirect:
//! "error"`, and EventStream → SSE.
//!
//! The upstream is a loopback mock standing in for `bedrock-runtime.<region>`,
//! so the assertions are about what Rust **sent** (signature headers, the body
//! Bedrock requires, the URL shape) and what it **emitted** from a real
//! `encode_event_frame` stream.
//!
//! Security: the connection carries the literal key `AKIA-TEST` / `secret`;
//! nothing here reaches AWS, and the mock only echoes shape, never a credential.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use base64::Engine as _;
use serde_json::{json, Value};
use tower::ServiceExt;

type Seen = Arc<Mutex<Vec<Captured>>>;

/// The host override is process-wide, so these tests must not run concurrently —
/// the same serialization the other wire tests use.
async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

#[derive(Clone, Default)]
struct Captured {
    path: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

thread_local! {
    static TEST_KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// One Anthropic event, framed the way Bedrock sends it.
fn chunk_frame(event: Value) -> Vec<u8> {
    let inner = serde_json::to_string(&event).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(inner);
    aws_core::encode_event_frame(
        &[
            (":event-type", "chunk"),
            (":content-type", "application/json"),
        ],
        Some(&json!({ "bytes": encoded })),
    )
}

/// The mock runtime: records the request, then answers with the chosen body.
async fn mock_bedrock(reply: impl Fn() -> Response + Send + Sync + 'static) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let reply = Arc::new(reply);
    let app = Router::new()
        .fallback(any(
            |State((seen, reply)): State<(Seen, Arc<dyn Fn() -> Response + Send + Sync>)>,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri,
             body: Bytes| async move {
                let mut captured = Captured {
                    path: uri.path().to_string(),
                    ..Default::default()
                };
                for (name, value) in headers.iter() {
                    captured.headers.insert(
                        name.as_str().to_ascii_lowercase(),
                        value.to_str().unwrap_or("").to_string(),
                    );
                }
                captured.body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                seen.lock().unwrap().push(captured);
                reply()
            },
        ))
        .with_state((seen.clone(), reply));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn state_with(provider: &str, region: &str) -> Arc<server::state::AppState> {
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
    TEST_KEY.with(|c| *c.borrow_mut() = created["key"].as_str().map(str::to_string));
    db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": provider,
            "name": "bedrock-mock",
            "authType": "apikey",
            "isActive": true,
            "apiKey": "secret",
            "providerSpecificData": {
                "accessKeyId": "AKIA-TEST",
                "region": region,
                "profileArn": null,
            },
            "models": ["us.anthropic.claude-sonnet-4-5-20250929-v1:0"],
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    state
}

async fn post_chat(
    state: Arc<server::state::AppState>,
    model: &str,
    stream: bool,
) -> (StatusCode, String) {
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
                        "model": model,
                        "messages": [{ "role": "user", "content": "hi" }],
                        "stream": stream,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

const CLAUDE_MODEL: &str = "us.anthropic.claude-sonnet-4-5-20250929-v1:0";

/// The request carries a SigV4 signature, the Bedrock body, and the URL shape.
#[tokio::test]
async fn a_bedrock_call_is_signed_and_reshaped() {
    let _guard = lock().await;
    let (base, seen) = mock_bedrock(|| {
        Json(json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "model": "claude",
            "content": [{ "type": "text", "text": "hi" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        }))
        .into_response()
    })
    .await;
    // The runtime host is registry-fixed, so the hook rewrites the origin and
    // keeps the real path (`/model/…/invoke`).
    let state = state_with("bedrock", "us-east-1");
    let _hook = server::test_hooks::chat_host_override([(
        "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
        base,
    )]);
    let (status, body) = post_chat(state, &format!("bedrock/{CLAUDE_MODEL}"), false).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    let request = &captured[0];
    // The model lives in the URL, escaped once.
    assert!(request
        .path
        .starts_with("/model/us.anthropic.claude-sonnet-4-5-20250929-v1%3A0/"));
    assert!(request.path.ends_with("/invoke"));
    // SigV4 headers, and no bearer token.
    let auth = request
        .headers
        .get("authorization")
        .cloned()
        .unwrap_or_default();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIA-TEST/"),
        "{auth}"
    );
    assert!(auth.contains("/bedrock/aws4_request"));
    assert!(auth.contains("Signature="));
    assert!(request.headers.contains_key("x-amz-date"));
    // The body dropped `model`/`stream` and carries the version pin.
    assert!(request.body.get("model").is_none());
    assert!(request.body.get("stream").is_none());
    assert_eq!(
        request.body["anthropic_version"],
        json!("bedrock-2023-05-31")
    );
    assert!(request.body.get("messages").is_some());
}

/// A streaming call decodes EventStream frames into Claude SSE.
#[tokio::test]
async fn a_bedrock_stream_becomes_sse() {
    let _guard = lock().await;
    let (base, _seen) = mock_bedrock(|| {
        let mut bytes = Vec::new();
        for event in [
            json!({ "type": "message_start", "message": { "id": "msg_1", "role": "assistant", "content": [], "usage": { "input_tokens": 1, "output_tokens": 0 } } }),
            json!({ "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "hello" } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": { "output_tokens": 1 } }),
            json!({ "type": "message_stop" }),
        ] {
            bytes.extend(chunk_frame(event));
        }
        let mut res = Response::new(Body::from(bytes));
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            "application/vnd.amazon.eventstream".parse().unwrap(),
        );
        res
    })
    .await;
    let state = state_with("bedrock", "us-east-1");
    let _hook = server::test_hooks::chat_host_override([(
        "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
        base,
    )]);
    let (status, text) = post_chat(state, &format!("bedrock/{CLAUDE_MODEL}"), true).await;
    assert_eq!(status, StatusCode::OK);
    // Claude SSE names each event and carries the delta text.
    assert!(text.contains("event: message_start"), "{text}");
    assert!(text.contains("event: content_block_delta"), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains("event: message_stop"), "{text}");
    // No truncation error: the stream reached its terminal event.
    assert!(!text.contains("ended before"), "{text}");
}

/// A model from the other family is refused before any request is made.
#[tokio::test]
async fn the_wrong_model_family_is_refused_up_front() {
    let _guard = lock().await;
    let (base, seen) = mock_bedrock(|| Json(json!({})).into_response()).await;
    let state = state_with("bedrock", "us-east-1");
    let _hook = server::test_hooks::chat_host_override([(
        "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
        base,
    )]);
    let (status, body) = post_chat(state, "bedrock/us.xai.grok-4.6", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("not supported"), "{body}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "no billed call for a rejected family"
    );
}

/// A redirect is not followed: the signed body must not replay elsewhere.
#[tokio::test]
async fn a_redirect_is_not_followed() {
    let _guard = lock().await;
    let (base, seen) = mock_bedrock(|| {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::TEMPORARY_REDIRECT;
        res.headers_mut()
            .insert(header::LOCATION, "http://127.0.0.1:1/evil".parse().unwrap());
        res
    })
    .await;
    let state = state_with("bedrock", "us-east-1");
    let _hook = server::test_hooks::chat_host_override([(
        "https://bedrock-runtime.us-east-1.amazonaws.com".to_string(),
        base,
    )]);
    let (status, _) = post_chat(state, &format!("bedrock/{CLAUDE_MODEL}"), false).await;
    // The 3xx surfaces as a failure instead of being followed.
    assert!(
        status.is_client_error() || status.is_server_error(),
        "{status}"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "the redirect target was not called"
    );
}
