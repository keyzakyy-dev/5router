#![cfg(feature = "test-hooks")]

//! `deepseek-web` end to end against a loopback mock.
//!
//! The executor is reached through the **real router** (`POST /v1/chat/completions`
//! is not needed here: the attempt function is what the route calls, so the test
//! drives the same code path with a translated body). What these tests pin is the
//! wire the source produces: the three hops in order, the credential each carries,
//! the `X-Ds-Pow-Response` header, the session cleanup, and the OpenAIShape of the
//! final answer.
//!
//! The PoW challenge the mock hands out is solved by the port itself, so a hash
//! mismatch shows up as a failed request rather than a green test.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

/// `ExecuteOptions` with the per-request env the executor reads.
fn opts(
    model: &str,
    body: Value,
    stream: bool,
    credentials: Value,
) -> executor_runtime::ExecuteOptions {
    executor_runtime::ExecuteOptions::new(
        model,
        body,
        stream,
        credentials,
        executor_core::headers::HeaderEnv {
            app_version: "0.0.0".into(),
            platform: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            hostname: "test".into(),
            node_version: "v22".into(),
            now_ms: 1_700_000_000_000,
        },
        executor_core::headers::RequestIds {
            request_id: "req-1".into(),
            conversation_id: "conv-1".into(),
            timezone_offset_seconds: 0,
            session_id: None,
        },
    )
}

/// `DeepSeekHashV1("mock_1700000000_" + "0")` — the digest nonce 0 produces, so
/// the port's own solver must find nonce 0. Generated with the JS oracle over
/// the same tables (`/tmp/gen_challenge.mjs`); a hash mismatch turns every
/// request into "PoW solver failed" instead of a silent pass.
const SOLVABLE: &str = "5bb0a7cf7c25574b5b2609876910cdd57e6a3ad17f0848dc967bc6390182f944";

/// One observed request: `(method path, authorization, extra headers of interest)`.
type Wire = Arc<Mutex<Vec<(String, String, Vec<(String, String)>)>>>;

/// Serializes the tests: the chat-host override is process-wide.
async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(())).lock().await
}

/// A loopback server that answers each deepseek hop by path suffix.
async fn mock(completion_body: String) -> (String, Wire) {
    let wire: Wire = Arc::default();
    let completion_body = Arc::new(completion_body);
    let app = Router::new()
        .fallback(any(
            |State((wire, completion_body)): State<(Wire, Arc<String>)>,
             method: axum::http::Method,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri| async move {
                let authorization = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let mut interesting = Vec::new();
                for name in ["x-ds-pow-response", "content-type"] {
                    if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
                        interesting.push((name.to_string(), value.to_string()));
                    }
                }
                let path = uri.path().to_string();
                wire.lock().unwrap().push((
                    format!("{} {path}", method.as_str()),
                    authorization,
                    interesting,
                ));
                let reply = if path.ends_with("/v0/users/current") {
                    Json(json!({"data": {"biz_data": {"token": "access-token-1"}}}))
                } else if path.ends_with("/chat_session/create") {
                    Json(json!({"data": {"biz_data": {"chat_session": {"id": "sess-1"}}}}))
                } else if path.ends_with("/chat/create_pow_challenge") {
                    Json(json!({"data": {"biz_data": {"challenge": {
                        "algorithm": "DeepSeekHashV1",
                        "challenge": SOLVABLE,
                        "salt": "mock",
                        "difficulty": 4,
                        "expire_at": 1_700_000_000,
                        "signature": "sig-v1"
                    }}}}))
                } else if path.ends_with("/v0/chat/completion") {
                    return Response::builder()
                        .status(200)
                        .header("content-type", "text/event-stream")
                        .body(Body::from(completion_body.as_str().to_string()))
                        .unwrap();
                } else if path.ends_with("/chat_session/delete") {
                    Json(json!({"code": 0}))
                } else {
                    Json(json!({}))
                };
                reply.into_response()
            },
        ))
        .with_state((wire.clone(), completion_body));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), wire)
}

/// A complete SSE body the source would accept (`FINISHED` + answer fragments).
fn sse_body() -> String {
    [
        r#"data: {"v":{"response":{"thinking_enabled":true,"fragments":[{"type":"THINK","content":"let me "}]}}}"#,
        r#"data: {"p":"response/fragments","v":[{"type":"ANSWER","content":"Hello "},{"type":"ANSWER","content":"world"}]}"#,
        r#"data: {"p":"response/search_results","v":[{"title":"T","url":"https://t"}]}"#,
        r#"data: {"p":"response/status","v":"FINISHED"}"#,
        "data: [DONE]",
        "",
    ]
    .join("\n\n")
}

async fn call(stream: bool, psd: Value) -> (StatusCode, Value) {
    let (url, wire) = mock(sse_body()).await;
    let pairs = vec![(
        "https://chat.deepseek.com".to_string(),
        url.trim_end_matches('/').to_string(),
    )];
    let _guard = server::test_hooks::chat_host_override(pairs);

    let state = server::test_support::state();
    let opts = opts(
        "deepseek-chat",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
        stream,
        json!({
            "apiKey": "user-token-1",
            "providerSpecificData": psd,
        }),
    );
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, stream).await;
    let response = match attempt {
        server::chat::combo::Attempt::Success(response) => response,
        server::chat::combo::Attempt::Failed {
            status, response, ..
        } => {
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            return (
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            );
        }
        server::chat::combo::Attempt::Error(message) => {
            return (StatusCode::BAD_GATEWAY, json!({ "error": message }))
        }
        server::chat::combo::Attempt::Empty { .. } => return (StatusCode::OK, Value::Null),
    };
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    let _ = wire;
    (status, body)
}

#[tokio::test]
async fn three_hops_run_in_order_with_the_pow_header() {
    let _serial = lock().await;
    let (url, wire) = mock(sse_body()).await;
    let _guard = server::test_hooks::chat_host_override(vec![(
        "https://chat.deepseek.com".to_string(),
        url.trim_end_matches('/').to_string(),
    )]);
    let state = server::test_support::state();
    let opts = opts(
        "deepseek-chat",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
        false,
        json!({"apiKey": "user-token-1"}),
    );
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, false).await;
    match &attempt {
        server::chat::combo::Attempt::Success(_) => {}
        server::chat::combo::Attempt::Failed {
            error_text, status, ..
        } => {
            panic!("failed {status}: {error_text}")
        }
        server::chat::combo::Attempt::Error(message) => panic!("error: {message}"),
        server::chat::combo::Attempt::Empty { .. } => panic!("empty"),
    }

    let seen = wire.lock().unwrap().clone();
    eprintln!("SEEN {seen:?}");
    let paths: Vec<&str> = seen.iter().map(|(p, _, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        vec![
            "GET /api/v0/users/current",
            "POST /api/v0/chat_session/create",
            "POST /api/v0/chat/create_pow_challenge",
            "POST /api/v0/chat/completion",
            "POST /api/v0/chat_session/delete",
        ],
        "{seen:?}"
    );
    // Hop 1 authenticates with the pasted user token; the rest with the derived one.
    assert_eq!(seen[0].1, "Bearer user-token-1");
    assert_eq!(seen[2].1, "Bearer access-token-1");
    // The completion carries a base64 PoW envelope.
    let pow = seen[3]
        .2
        .iter()
        .find(|(name, _)| name == "x-ds-pow-response")
        .map(|(_, value)| value.clone())
        .expect("X-Ds-Pow-Response");
    assert!(!pow.is_empty(), "the PoW header must be present");
}

#[tokio::test]
async fn the_answer_is_an_openai_completion() {
    let _serial = lock().await;
    let (status, body) = call(false, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["object"], json!("chat.completion"));
    assert_eq!(
        body["choices"][0]["message"]["content"],
        json!("Hello world")
    );
    assert_eq!(
        body["choices"][0]["message"]["reasoning_content"],
        json!("let me ")
    );
    assert_eq!(body["choices"][0]["finish_reason"], json!("stop"));
}

#[tokio::test]
async fn streaming_emits_reasoning_then_content_then_done() {
    let _serial = lock().await;
    let (status, body) = call(true, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let raw = body["raw"].as_str().unwrap_or_default();
    assert!(raw.contains("\"reasoning_content\":\"let me \""), "{raw}");
    assert!(raw.contains("\"content\":\"Hello \""), "{raw}");
    assert!(raw.contains("\"content\":\"world\""), "{raw}");
    assert!(raw.contains("\"finish_reason\":\"stop\""), "{raw}");
    assert!(raw.contains("data: [DONE]"), "{raw}");
    // Reasoning must not be interleaved as content: every reasoning chunk comes
    // before the first content chunk.
    let reasoning_at = raw.find("reasoning_content").unwrap();
    let content_at = raw.find("\"content\":\"Hello \"").unwrap();
    assert!(reasoning_at < content_at, "role/reasoning precedes content");
}

#[tokio::test]
async fn a_body_without_finished_is_a_502_not_a_partial_success() {
    let _serial = lock().await;
    let (url, _wire) = mock("data: {\"p\":\"response/fragments\",\"v\":[{\"type\":\"ANSWER\",\"content\":\"partial\"}]}\n\n".to_string()).await;
    let _guard = server::test_hooks::chat_host_override(vec![(
        "https://chat.deepseek.com".to_string(),
        url.trim_end_matches('/').to_string(),
    )]);
    let state = server::test_support::state();
    let opts = opts(
        "deepseek-chat",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
        false,
        json!({"apiKey": "user-token-1"}),
    );
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, false).await;
    match attempt {
        server::chat::combo::Attempt::Failed { status, .. } => assert_eq!(status, 502),
        _ => panic!("a truncated session must not be reported as success"),
    }
}

#[tokio::test]
async fn a_json_200_error_payload_maps_to_its_http_status() {
    let _serial = lock().await;
    let (url, _wire) = mock("__NOT_USED__".to_string()).await;
    // Rebuild the mock so the completion hop answers JSON instead of SSE.
    let _ = url;
    let (url, _wire) = {
        let wire: Wire = Arc::default();
        let app = Router::new()
            .fallback(any(
                |State(wire): State<Wire>,
                 method: axum::http::Method,
                 headers: axum::http::HeaderMap,
                 uri: axum::http::Uri| async move {
                    let authorization = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    wire.lock().unwrap().push((
                        format!("{} {}", method.as_str(), uri.path()),
                        authorization,
                        vec![],
                    ));
                    let path = uri.path().to_string();
                    if path.ends_with("/v0/users/current") {
                        return Json(json!({"data": {"biz_data": {"token": "a"}}})).into_response();
                    }
                    if path.ends_with("/chat_session/create") {
                        return Json(json!({"data": {"biz_data": {"chat_session": {"id": "s"}}}}))
                            .into_response();
                    }
                    if path.ends_with("/chat/create_pow_challenge") {
                        return Json(json!({"data": {"biz_data": {"challenge": {
                            "algorithm": "DeepSeekHashV1",
                            "challenge": SOLVABLE,
                            "salt": "mock",
                            "difficulty": 4,
                            "expire_at": 1_700_000_000,
                            "signature": "x"
                        }}}}))
                        .into_response();
                    }
                    if path.ends_with("/v0/chat/completion") {
                        return Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(Body::from(
                                json!({"code": 40003, "msg": "token expired"}).to_string(),
                            ))
                            .unwrap();
                    }
                    Json(json!({})).into_response()
                },
            ))
            .with_state(wire.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), wire)
    };
    let _guard = server::test_hooks::chat_host_override(vec![(
        "https://chat.deepseek.com".to_string(),
        url.trim_end_matches('/').to_string(),
    )]);
    let state = server::test_support::state();
    let opts = opts(
        "deepseek-chat",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
        false,
        json!({"apiKey": "user-token-1"}),
    );
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, false).await;
    match attempt {
        server::chat::combo::Attempt::Failed {
            status, error_text, ..
        } => {
            assert_eq!(status, 401, "40003 maps to 401");
            assert!(error_text.contains("40003"), "{error_text}");
        }
        _ => panic!("expected the mapped failure"),
    }
}

#[tokio::test]
async fn a_missing_user_token_is_a_400_without_any_call() {
    let _serial = lock().await;
    let state = server::test_support::state();
    let opts = opts("deepseek-chat", json!({"messages": []}), false, json!({}));
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, false).await;
    match attempt {
        server::chat::combo::Attempt::Failed { status, .. } => assert_eq!(status, 400),
        _ => panic!("a missing token must be rejected before the token hop"),
    }
}

#[tokio::test]
async fn a_json_wrapped_user_token_is_unwrapped_for_the_first_hop() {
    let _serial = lock().await;
    let (url, wire) = mock(sse_body()).await;
    let _guard = server::test_hooks::chat_host_override(vec![(
        "https://chat.deepseek.com".to_string(),
        url.trim_end_matches('/').to_string(),
    )]);
    let state = server::test_support::state();
    let opts = opts(
        "deepseek-chat",
        json!({"messages": [{"role": "user", "content": "hi"}]}),
        false,
        json!({"apiKey": "{\"value\":\"wrapped-token\"}"}),
    );
    let attempt =
        server::routes::chat::deepseek_web::attempt_deepseek_web(&state, &opts, false).await;
    assert!(matches!(attempt, server::chat::combo::Attempt::Success(_)));
    assert_eq!(wire.lock().unwrap()[0].1, "Bearer wrapped-token");
}

/// The router still builds (this file compiles against the real app type).
#[tokio::test]
async fn the_router_accepts_a_request() {
    let _serial = lock().await;
    let state = server::test_support::state();
    let response = server::app::router(state)
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(response.status().is_success() || response.status().is_redirection());
}
