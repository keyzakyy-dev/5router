//! End-to-end tests for the **forced-SSE-to-JSON** path (ADR-067):
//! a `stream: false` client against a provider that always streams.
//!
//! The mock upstream answers `text/event-stream` regardless of the request, so
//! the server must convert it instead of failing on "invalid JSON".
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
        "/responses",
        post(record).with_state((seen.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

/// The Responses-API node id form: `target_format` picks `openai-responses`
/// because the id contains `responses`.
const PROVIDER: &str = "openai-compatible-responses-00000000-0000-4000-8000-0000000000ac";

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

async fn post_json(
    state: Arc<server::state::AppState>,
    uri: &str,
    key: &str,
    body: Value,
) -> (StatusCode, String) {
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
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

/// A Responses-API upstream stream: reasoning + message + function_call, with usage.
fn responses_sse() -> String {
    [
        json!({"type": "response.created", "response": {"id": "resp_up", "created_at": 4321}}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "hmm"}]}}),
        json!({"type": "response.output_item.done", "output_index": 1,
               "item": {"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "pong"}]}}),
        json!({"type": "response.output_item.done", "output_index": 2,
               "item": {"type": "function_call", "call_id": "call_5",
                        "name": "read", "arguments": "{\"p\":1}"}}),
        json!({"type": "response.completed", "response": {
            "usage": {"input_tokens": 9, "output_tokens": 3, "total_tokens": 12}}}),
    ]
    .iter()
    .map(|d| format!("event: {}\ndata: {d}\n\n", d["type"].as_str().unwrap()))
    .collect()
}

/// A plain Chat Completions upstream stream (provider not Responses-shaped).
fn chat_sse() -> &'static str {
    concat!(
        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":55,\"model\":\"m\",",
        "\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},",
        "\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"c1\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n",
    )
}

#[tokio::test]
async fn a_non_streaming_responses_client_gets_json_from_an_sse_upstream() {
    let (url, _) = mock_upstream(|| {
        ([("content-type", "text/event-stream")], responses_sse()).into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let db = state.db.clone();
    let (status, text) = post_json(
        state,
        "/v1/responses",
        key.as_deref().unwrap(),
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "input": "ping",
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{text}");
    let body: Value = serde_json::from_str(&text).expect("JSON, not SSE");
    assert_eq!(body["object"], json!("response"), "{body}");
    assert_eq!(body["id"], json!("resp_up"));
    assert_eq!(body["status"], json!("completed"));
    // Every output item survives, in index order.
    assert_eq!(body["output"].as_array().unwrap().len(), 3);
    assert_eq!(body["output"][0]["type"], json!("reasoning"));
    assert_eq!(body["output"][1]["content"][0]["text"], json!("pong"));
    assert_eq!(body["output"][2]["call_id"], json!("call_5"));
    assert_eq!(body["usage"]["input_tokens"], json!(9));
    assert_eq!(body["usage"]["output_tokens"], json!(3));

    // `saveUsageStats` on the forced-SSE path: one usage row lands in the DB, with
    // the tokens the converter read from the Responses stream (9 prompt / 3
    // completion via `input_tokens`/`output_tokens`).
    let rows = db
        .all(
            "SELECT provider, model, status, promptTokens, completionTokens \
             FROM usageHistory ORDER BY timestamp DESC",
            &[],
        )
        .expect("usage rows");
    assert_eq!(rows.len(), 1, "exactly one usage row for one request");
    assert_eq!(
        rows[0].get("provider").and_then(Value::as_str),
        Some(PROVIDER)
    );
    assert_eq!(
        rows[0].get("status").and_then(Value::as_str),
        Some("success")
    );
    assert_eq!(rows[0].get("promptTokens").and_then(Value::as_i64), Some(9));
    assert_eq!(
        rows[0].get("completionTokens").and_then(Value::as_i64),
        Some(3)
    );
}

#[tokio::test]
async fn a_non_streaming_chat_client_gets_chat_json_from_a_responses_upstream() {
    // Same upstream, the other client: an OpenAI Chat client on `/v1/chat/completions`.
    // The branch is chosen by the **upstream** format, so the Responses stream is
    // folded into one Responses body and then cast into `chat.completion`.
    let (url, _) = mock_upstream(|| {
        ([("content-type", "text/event-stream")], responses_sse()).into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_json(
        state,
        "/v1/chat/completions",
        key.as_deref().unwrap(),
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{text}");
    let body: Value = serde_json::from_str(&text).expect("JSON, not SSE");
    assert_eq!(body["object"], json!("chat.completion"), "{body}");
    assert_eq!(body["id"], json!("resp_up"));
    assert_eq!(body["created"], json!(4321));
    // The last non-empty message item wins, and the function_call becomes a tool_call.
    assert_eq!(body["choices"][0]["message"]["content"], json!("pong"));
    assert_eq!(
        body["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        json!("read")
    );
    assert_eq!(body["choices"][0]["finish_reason"], json!("tool_calls"));
    // Chat-shaped usage, not the Responses `input_tokens` names.
    assert_eq!(body["usage"]["prompt_tokens"], json!(9));
    assert_eq!(body["usage"]["completion_tokens"], json!(3));
}

#[tokio::test]
async fn an_error_frame_without_an_event_line_is_ignored_by_the_responses_converter() {
    // The Responses converter (`processSSEMessage`) requires **both** an `event:`
    // and a `data:` line; a bare `{"error": …}` data frame updates nothing, so the
    // client still receives the `in_progress` default rather than an error page.
    // The structured 4xx/5xx mapping lives on the Chat branch (`forcedChatError`
    // in `sse-to-json-crosscheck.mjs`), which needs a `forceStream` chat provider.
    let (url, _) = mock_upstream(|| {
        (
            [("content-type", "text/event-stream")],
            "data: {\"error\":{\"message\":\"quota exhausted\",\"status\":429}}\n\n",
        )
            .into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_json(
        state,
        "/v1/responses",
        key.as_deref().unwrap(),
        json!({"model": format!("{PROVIDER}/gpt-mock"), "input": "hi", "stream": false}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(
        !text.contains("data:"),
        "SSE leaked to a JSON client: {text}"
    );
    let body: Value = serde_json::from_str(&text).expect("JSON body");
    assert_eq!(body["object"], json!("response"));
    assert_eq!(body["status"], json!("in_progress"));
}

#[tokio::test]
async fn a_streaming_client_on_the_same_upstream_still_gets_sse() {
    let (url, _) = mock_upstream(|| {
        ([("content-type", "text/event-stream")], responses_sse()).into_response()
    })
    .await;

    let mut key = None;
    let state = state_with(&mut key, &url);
    let (status, text) = post_json(
        state,
        "/v1/responses",
        key.as_deref().unwrap(),
        json!({"model": format!("{PROVIDER}/gpt-mock"), "input": "hi", "stream": true}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{text}");
    // Passthrough: the client asked for SSE and the upstream speaks Responses.
    assert!(text.contains("data:"), "{text}");
}

// ---------------------------------------------------------------------------
// The `forceStream` half of the source's gate: a Chat-native registry provider
// (not Responses-shaped) that always streams. `openai` is `forceStream: true`
// with `format: "openai"`, so the request goes out over the generic executor
// lane — no executor of its own — and the mock is pinned through the
// `test_hooks::chat_host_url` seam.
// ---------------------------------------------------------------------------

use std::sync::OnceLock;

/// The host override is process-wide, so the tests below never run together.
async fn lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

const REGISTRY_PROVIDER: &str = "openai";
const REGISTRY_HOST: &str = "https://api.openai.com";

#[derive(Clone, Debug)]
struct ChatRequest {
    accept: Option<String>,
    body: Value,
}

/// Requests seen by the chat mock: the upstream `Accept` header plus the body.
#[derive(Clone, Default)]
struct ChatSeen(Arc<Mutex<Vec<ChatRequest>>>);

async fn record_chat(
    State((seen, reply)): State<(ChatSeen, Arc<dyn Fn() -> Response + Send + Sync>)>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    seen.0.lock().unwrap().push(ChatRequest {
        accept: headers
            .get("accept")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    reply()
}

/// The same mock shape, on the chat path a registry provider's `baseUrl` uses.
async fn mock_chat_upstream(
    reply: impl Fn() -> Response + Send + Sync + 'static,
) -> (String, ChatSeen) {
    let seen = ChatSeen::default();
    let app = Router::new().route(
        "/v1/chat/completions",
        post(record_chat).with_state((seen.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

/// A registry provider's connection: no `baseUrl` in `providerSpecificData`
/// (the registry row supplies it), so only the hook can redirect it.
fn registry_state_with(
    key: &mut Option<String>,
    provider: &str,
    model: &str,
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
    *key = Some(created["key"].as_str().expect("key text").to_string());
    let conn = json!({
        "provider": provider,
        "name": "mock",
        "isActive": true,
        "apiKey": "sk-mock",
        "models": [model],
    });
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    state
}

#[tokio::test]
async fn a_non_streaming_client_on_a_force_stream_chat_provider_gets_json() {
    let _serial = lock().await;
    let (url, seen) = mock_chat_upstream(|| {
        ([("content-type", "text/event-stream")], chat_sse()).into_response()
    })
    .await;
    let _hook = server::test_hooks::chat_host_override([(REGISTRY_HOST.to_string(), url)]);

    let mut key = None;
    let state = registry_state_with(&mut key, REGISTRY_PROVIDER, "gpt-4o-mini");
    let (status, text) = post_json(
        state,
        "/v1/chat/completions",
        key.as_deref().unwrap(),
        json!({
            "model": format!("{REGISTRY_PROVIDER}/gpt-4o-mini"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{text}");
    let body: Value = serde_json::from_str(&text).expect("JSON, not SSE");
    assert_eq!(body["object"], json!("chat.completion"), "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], json!("hi"));
    assert_eq!(body["usage"]["prompt_tokens"], json!(4));
    assert_eq!(body["usage"]["completion_tokens"], json!(1));
    // `providerRequiresStreaming` drives the upstream even for a `stream: false`
    // client (`chatCore.js:147`), but only through the `Accept` header
    // (`executors/base.js:71`, `executor-core/src/headers.rs`). Neither side
    // rewrites `stream` in the body, so the upstream still sees the client's
    // `false` while answering SSE.
    let sent = seen.0.lock().unwrap().clone();
    assert_eq!(
        sent[0].accept.as_deref(),
        Some("text/event-stream"),
        "{sent:?}"
    );
    assert_eq!(sent[0].body["stream"], json!(false), "{sent:?}");
}

#[tokio::test]
async fn a_stream_error_chunk_returns_its_status_on_the_chat_lane() {
    let _serial = lock().await;
    let (url, _) = mock_chat_upstream(|| {
        (
            [("content-type", "text/event-stream")],
            "data: {\"error\":{\"message\":\"teapot upstream\",\"status\":418}}\n\n",
        )
            .into_response()
    })
    .await;
    let _hook = server::test_hooks::chat_host_override([(REGISTRY_HOST.to_string(), url)]);

    let mut key = None;
    let state = registry_state_with(&mut key, REGISTRY_PROVIDER, "gpt-4o-mini");
    let (status, text) = post_json(
        state,
        "/v1/chat/completions",
        key.as_deref().unwrap(),
        json!({
            "model": format!("{REGISTRY_PROVIDER}/gpt-4o-mini"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::IM_A_TEAPOT, "{text}");
    let body: Value = serde_json::from_str(&text).expect("JSON error body");
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("teapot upstream"), "{body}");
}

#[tokio::test]
async fn an_sse_body_with_no_data_frames_is_a_502_and_fails_over_to_a_503() {
    // The converter classifies an unusable stream as **502**
    // (`sseToJsonHandler.js` → `HTTP_STATUS.BAD_GATEWAY`). `checkFallbackError`
    // treats 502 as transient (only 4xx other than 401/402/403/429 is
    // request-scoped), so the account is cooled down and the loop runs dry —
    // the client sees the source's `unavailableResponse` 503 envelope carrying
    // that same message. With a second connection it would retry instead.
    let _serial = lock().await;
    let (url, _) = mock_chat_upstream(|| {
        (
            [("content-type", "text/event-stream")],
            "event: ping\ndata: not-json\n\n",
        )
            .into_response()
    })
    .await;
    let _hook = server::test_hooks::chat_host_override([(REGISTRY_HOST.to_string(), url)]);

    let mut key = None;
    let state = registry_state_with(&mut key, REGISTRY_PROVIDER, "gpt-4o-mini");
    let (status, text) = post_json(
        state,
        "/v1/chat/completions",
        key.as_deref().unwrap(),
        json!({
            "model": format!("{REGISTRY_PROVIDER}/gpt-4o-mini"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{text}");
    assert!(
        text.contains("Invalid SSE response for non-streaming request"),
        "{text}"
    );
}
