//! End-to-end tests for a **Responses API client** (`POST /v1/responses`) behind
//! a Chat Completions upstream (`ADR-067` request pairs + non-streaming tail).
//!
//! The mock upstream is a local axum server on `127.0.0.1:0`, so nothing leaves
//! the machine and no real credential is involved.
//!
//! Run with `cargo test -p server --features test-hooks`.

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

/// The bodies the mock upstream received, in order.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Value>>>);

async fn record(
    State((seen, reply)): State<(Seen, Arc<dyn Fn() -> Response + Send + Sync>)>,
    body: axum::body::Bytes,
) -> Response {
    seen.0
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
    reply()
}

async fn mock_upstream(reply: impl Fn() -> Response + Send + Sync + 'static) -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new().route(
        "/chat/completions",
        post(record).with_state((seen.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

const PROVIDER: &str = "openai-compatible-chat-00000000-0000-4000-8000-0000000000ab";

fn state_with(key: &mut Option<String>, base_url: &str) -> Arc<server::state::AppState> {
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
    *key = Some(created["key"].as_str().expect("key text").to_string());
    let mut conn = json!({
        "provider": PROVIDER,
        "name": "mock",
        "isActive": true,
        "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": base_url},
    });
    conn["models"] = json!(["gpt-mock"]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    state
}

async fn post_responses(
    state: Arc<server::state::AppState>,
    key: &str,
    body: Value,
) -> (StatusCode, String) {
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/responses")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {key}"))
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// A Responses client body: `input[]` + `instructions` + a function tool.
fn responses_body(stream: bool) -> Value {
    json!({
        "model": format!("{PROVIDER}/gpt-mock"),
        "instructions": "be brief",
        "input": [
            {"role": "user", "content": [{"type": "input_text", "text": "ping"}]},
            {"type": "function_call", "call_id": "call_1", "name": "read", "arguments": "{\"p\":1}"},
            {"type": "function_call_output", "call_id": "call_1", "output": "file"},
        ],
        "tools": [{"type": "function", "name": "read",
                   "parameters": {"type": "object", "properties": {"p": {"type": "number"}}}}],
        "max_output_tokens": 32,
        "store": false,
        "stream": stream,
    })
}

#[tokio::test]
async fn a_responses_request_reaches_the_upstream_as_chat_completions() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "finish_reason": "tool_calls", "message": {
                "role": "assistant",
                "content": "pong",
                "tool_calls": [{"id": "call_9", "type": "function",
                                "function": {"name": "read", "arguments": "{\"p\":2}"}}],
            }}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 3, "total_tokens": 10},
        }))
        .into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) =
        post_responses(state, key.as_deref().unwrap(), responses_body(false)).await;
    assert_eq!(status, StatusCode::OK, "{text}");

    // The upstream saw the translated Chat Completions body, not the Responses one.
    let sent = seen.0.lock().unwrap();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let body = &sent[0];
    assert_eq!(body["messages"][0]["role"], json!("system"));
    assert_eq!(body["messages"][0]["content"], json!("be brief"));
    assert_eq!(
        body["messages"][1]["content"],
        json!([{"type": "text", "text": "ping"}])
    );
    assert_eq!(body["messages"][2]["tool_calls"][0]["id"], json!("call_1"));
    assert_eq!(body["messages"][3]["role"], json!("tool"));
    assert_eq!(body["messages"][3]["content"], json!("file"));
    assert_eq!(body["tools"][0]["function"]["name"], json!("read"));
    assert_eq!(body["max_tokens"], json!(32));
    // Responses-only fields are gone.
    for gone in [
        "input",
        "instructions",
        "store",
        "max_output_tokens",
        "_customToolNames",
    ] {
        assert!(body.get(gone).is_none(), "leaked {gone}: {body}");
    }

    // The client's answer is a `response` body with tool_calls as output items.
    let out: Value = serde_json::from_str(&text).expect("json body");
    assert_eq!(out["object"], json!("response"));
    assert_eq!(out["status"], json!("completed"));
    assert_eq!(out["output"][0]["type"], json!("message"));
    assert_eq!(out["output"][0]["content"][0]["text"], json!("pong"));
    assert_eq!(out["output"][1]["type"], json!("function_call"));
    assert_eq!(out["output"][1]["call_id"], json!("call_9"));
    assert_eq!(out["usage"]["input_tokens"], json!(7));
    assert_eq!(out["usage"]["output_tokens"], json!(3));
}

#[tokio::test]
async fn a_plain_string_input_becomes_one_user_message() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "c",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "finish_reason": "stop",
                         "message": {"role": "assistant", "content": "ok"}}],
        }))
        .into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_responses(
        state,
        key.as_deref().unwrap(),
        json!({"model": format!("{PROVIDER}/gpt-mock"), "input": "hi", "stream": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let sent = seen.0.lock().unwrap();
    assert_eq!(
        sent[0]["messages"][0],
        json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})
    );
}

#[tokio::test]
async fn a_streaming_responses_turn_emits_responses_events_and_completes() {
    let (url, _) = mock_upstream(|| {
        let sse = concat!(
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",",
            "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",",
            "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",",
            "\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1}}\n\n",
            "data: [DONE]\n\n",
        );
        ([("content-type", "text/event-stream")], sse).into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_responses(state, key.as_deref().unwrap(), responses_body(true)).await;
    assert_eq!(status, StatusCode::OK, "{text}");

    assert!(text.contains("response.created"), "{text}");
    assert!(text.contains("response.output_text.delta"), "{text}");
    assert!(text.contains("\"delta\":\"hi\""), "{text}");
    assert!(text.contains("response.completed"), "{text}");
    assert!(text.contains("data: [DONE]"), "{text}");
    // Usage reaches the terminal event, not just the trailer.
    assert!(text.contains("\"input_tokens\":2"), "{text}");
}

#[tokio::test]
async fn a_stream_that_never_sends_usage_still_completes() {
    let (url, _) = mock_upstream(|| {
        // No usage trailer at all: the flush is what must close the response.
        let sse = concat!(
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",",
            "\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"model\":\"m\",",
            "\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        );
        ([("content-type", "text/event-stream")], sse).into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_responses(state, key.as_deref().unwrap(), responses_body(true)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(text.contains("response.completed"), "{text}");
}
