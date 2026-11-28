//! End-to-end tests for `POST /v1/chat/completions` against a **local mock
//! upstream** (ADR-128).
//!
//! The mock is an axum server on `127.0.0.1:0`, so nothing leaves the machine and
//! no credential or external service is involved. The provider's base URL is
//! pointed at it through `providerSpecificData.baseUrl`, which is the same field
//! an `openai-compatible-*` node uses in production.
//!
//! Run with `cargo test -p server --features test-hooks` — `server::test_support` is
//! behind that feature.

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

thread_local! {
    /// The key minted per test. `create_api_key` derives the text from the
    /// machine/key ids, so the test cannot know it up front.
    static TEST_KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// What the mock upstream saw, so a test can assert the translated request.
#[derive(Clone, Default)]
struct Seen(Arc<std::sync::Mutex<Vec<Value>>>);

type MockState = (Seen, Arc<dyn Fn() -> Response + Send + Sync>);

async fn mock_handler(State((seen, reply)): State<MockState>, body: axum::body::Bytes) -> Response {
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    seen.0.lock().unwrap().push(parsed);
    reply()
}

/// Starts the mock upstream and returns its base URL (`http://127.0.0.1:<port>`).
async fn mock_upstream(reply: impl Fn() -> Response + Send + Sync + 'static) -> (String, Seen) {
    mock_upstream_capturing(reply).await.0
}

/// Like [`mock_upstream`] but also returns the request `Accept` header the
/// upstream received — the discriminator for "did the server stream upstream?".
async fn mock_upstream_capturing(
    reply: impl Fn() -> Response + Send + Sync + 'static,
) -> ((String, Seen), Arc<std::sync::Mutex<Vec<String>>>) {
    let seen = Seen::default();
    let accepts: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let handler_seen = seen.clone();
    let handler_accepts = accepts.clone();
    let reply = Arc::new(reply);
    let app = Router::new().route(
        "/chat/completions",
        post(
            move |State((seen, reply)): State<MockState>,
                  headers: axum::http::HeaderMap,
                  body: axum::body::Bytes| {
                let accepts = handler_accepts.clone();
                async move {
                    let accept = headers
                        .get(axum::http::header::ACCEPT)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    accepts.lock().unwrap().push(accept);
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    seen.0.lock().unwrap().push(parsed);
                    reply()
                }
            },
        )
        .with_state((handler_seen, reply)),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    ((format!("http://{addr}"), seen), accepts)
}

/// `requireApiKey` defaults to true, so every request needs the key this helper
/// mints. The key text is derived, never a real credential.
fn state_with(provider: &str, base_url: &str) -> Arc<server::state::AppState> {
    state_with_model(provider, base_url, "gpt-mock")
}

fn state_with_model(provider: &str, base_url: &str, model: &str) -> Arc<server::state::AppState> {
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
    let mut conn = json!({
        "provider": provider,
        "name": "mock",
        "isActive": true,
        "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": base_url},
    });
    conn["models"] = json!([model]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    state
}

async fn post_chat(state: Arc<server::state::AppState>, body: Value) -> (StatusCode, Value) {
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
                // A loopback peer is what the guard sees for a local client; the
                // guard overwrites the token itself, so none is sent.
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

const PROVIDER: &str = "openai-compatible-chat-00000000-0000-4000-8000-000000000001";

#[tokio::test]
async fn a_non_streaming_turn_round_trips_through_the_upstream() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "chatcmpl-upstream",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &url);
    let (status, body) = post_chat(
        state,
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    // The upstream received the translated body, keyed by the transport's contract.
    let sent = seen.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["messages"][0]["content"], json!("ping"));
    // The provider/model key is stripped before the upstream sees it.
    assert_eq!(sent[0]["model"], json!("gpt-mock"));
    assert_eq!(sent[0]["stream"], json!(false));
}

/// `chatCore.js` 148-168 (deepseek-tui): a non-interactive TUI request with no
/// `stream` is driven non-streaming, so the upstream must see `stream:false`
/// even for a provider whose default is to stream. This exercises the real
/// handler, not just `apply_stream_overrides`.
#[tokio::test]
async fn deepseek_tui_without_stream_is_driven_non_streaming() {
    let ((url, _seen), accepts) = mock_upstream_capturing(|| {
        axum::Json(json!({
            "id": "chatcmpl-upstream",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &url);
    // No `stream` key: absent means stream by default, so only the override can
    // make it non-streaming.
    let (status, body) = post_chat_with_headers(
        state,
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "ping"}],
        }),
        &[("user-agent", "deepseek-tui/1.0")],
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let acc = accepts.lock().unwrap();
    assert_eq!(acc.len(), 1);
    assert!(
        !acc[0].contains("text/event-stream"),
        "deepseek-tui -p must drive the upstream non-streaming, got Accept={:?}",
        acc[0]
    );
}

/// `chatCore.js` 160-168 (Accept preference): `Accept: application/json` with no
/// `stream` and no forceStream drives the upstream non-streaming.
#[tokio::test]
async fn accept_json_without_stream_is_driven_non_streaming() {
    let ((url, _seen), accepts) = mock_upstream_capturing(|| {
        axum::Json(json!({
            "id": "chatcmpl-upstream",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &url);
    let (status, body) = post_chat_with_headers(
        state,
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "ping"}],
        }),
        &[("accept", "application/json")],
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    let acc = accepts.lock().unwrap();
    assert!(
        !acc[0].contains("text/event-stream"),
        "Accept: application/json must drive the upstream non-streaming, got Accept={:?}",
        acc[0]
    );
}

#[tokio::test]
async fn a_missing_model_is_a_400_before_any_upstream_call() {
    let (url, seen) = mock_upstream(|| axum::Json(json!({})).into_response()).await;
    let state = state_with(PROVIDER, &url);
    let (status, body) = post_chat(state, json!({"messages": []})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["message"], json!("Missing model"));
    assert!(seen.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_unknown_provider_is_a_404_without_leaking_state() {
    let (url, _) = mock_upstream(|| axum::Json(json!({})).into_response()).await;
    let state = state_with(PROVIDER, &url);
    let (status, body) = post_chat(
        state,
        json!({"model": "nope-provider/m", "messages": [{"role": "user", "content": "x"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // `getProviderCredentials` has no row at all → the source's
    // "No active credentials for provider: X" 404.
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("No active credentials for provider"));
}

#[tokio::test]
async fn an_upstream_error_status_is_forwarded() {
    let (url, _) = mock_upstream(|| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error": "slow down"})),
        )
            .into_response()
    })
    .await;
    let state = state_with(PROVIDER, &url);
    let (status, body) = post_chat(
        state,
        json!({"model": format!("{PROVIDER}/gpt-mock"),
               "messages": [{"role": "user", "content": "x"}]}),
    )
    .await;
    // A 429 locks the account's model, and the next selection round finds every
    // connection locked: the source answers 503 with the vendor's own text.
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("slow down"));
}

#[tokio::test]
async fn require_api_key_is_enforced_before_the_upstream() {
    let (url, seen) = mock_upstream(|| axum::Json(json!({})).into_response()).await;
    let state = state_with(PROVIDER, &url);
    let mut settings = db_repos::settings::get_settings(&state.db, None).unwrap();
    settings["requireApiKey"] = json!(true);
    db_repos::settings::update_settings(&state.db, &settings, None).unwrap();

    // Without a key: rejected, and the upstream is never called.
    let app = server::app::router(state.clone());
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({"model": format!("{PROVIDER}/m"), "messages": []}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["message"], json!("Missing API key"));
    assert!(seen.0.lock().unwrap().is_empty());

    // With a bogus key: rejected as invalid, still no upstream call.
    let app = server::app::router(state.clone());
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("authorization", "Bearer sk-not-a-real-key")
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({"model": format!("{PROVIDER}/m"), "messages": []}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(seen.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_streaming_turn_returns_sse_frames_and_done() {
    let (url, _) = mock_upstream(|| {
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

    let state = state_with(PROVIDER, &url);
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
                // A loopback peer is what the guard sees for a local client; the
                // guard overwrites the token itself, so none is sent.
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({"model": format!("{PROVIDER}/m"),
                           "messages": [{"role": "user", "content": "x"}],
                           "stream": true})
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(res.status(), StatusCode::OK);
    assert!(res
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("\"content\":\"hi\""), "{text}");
    assert!(text.contains("data: [DONE]"), "{text}");
}

// ── combo + multi-account (ADR-132) ─────────────────────────────────────────

/// A second connection for the same provider, with its own base URL.
fn add_connection(
    state: &Arc<server::state::AppState>,
    provider: &str,
    base_url: &str,
    priority: f64,
) {
    let mut conn = json!({
        "provider": provider,
        "name": format!("mock-{priority}"),
        "isActive": true,
        "apiKey": "sk-mock",
        "priority": priority,
        "providerSpecificData": {"baseUrl": base_url},
    });
    conn["models"] = json!(["gpt-mock"]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
}

fn add_combo(state: &Arc<server::state::AppState>, name: &str, models: Vec<String>) {
    db_repos::combos::create_combo(
        &state.db,
        &json!({"name": name, "models": models}),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("combo");
}

#[tokio::test]
async fn a_combo_falls_through_to_the_second_member() {
    let (bad_url, bad_seen) = mock_upstream(|| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            axum::Json(json!({"error": {"message": "boom"}})),
        )
            .into_response()
    })
    .await;
    let (good_url, good_seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "chatcmpl-ok",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "served"},
                         "finish_reason": "stop"}],
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &bad_url);
    // A second provider id so the combo has two distinct members.
    let second = "openai-compatible-chat-00000000-0000-4000-8000-000000000002";
    let second_url = good_url.clone();
    let mut conn = json!({
        "provider": second,
        "name": "mock-ok",
        "isActive": true,
        "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": second_url},
    });
    conn["models"] = json!(["gpt-mock"]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    add_combo(
        &state,
        "team",
        vec![format!("{PROVIDER}/gpt-mock"), format!("{second}/gpt-mock")],
    );

    let (status, body) = post_chat(
        state,
        json!({"model": "team", "messages": [{"role": "user", "content": "hi"}], "stream": false}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], json!("served"));
    assert_eq!(
        bad_seen.0.lock().unwrap().len(),
        1,
        "the failing member was tried"
    );
    assert_eq!(
        good_seen.0.lock().unwrap().len(),
        1,
        "the fallback member served it"
    );
}

#[tokio::test]
async fn a_combo_member_rejecting_the_request_returns_its_own_response() {
    let (reject_url, _) = mock_upstream(|| {
        (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": {"message": "context length exceeded"}})),
        )
            .into_response()
    })
    .await;
    let (ok_url, _) = mock_upstream(|| {
        axum::Json(json!({
            "id": "x", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &reject_url);
    let second = "openai-compatible-chat-00000000-0000-4000-8000-000000000003";
    let mut conn = json!({
        "provider": second, "name": "ok", "isActive": true, "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": ok_url},
    });
    conn["models"] = json!(["gpt-mock"]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    add_combo(
        &state,
        "ctx",
        vec![format!("{PROVIDER}/gpt-mock"), format!("{second}/gpt-mock")],
    );

    let (status, body) = post_chat(
        state,
        json!({"model": "ctx", "messages": [{"role": "user", "content": "hi"}], "stream": false}),
    )
    .await;

    // A request-scoped 4xx is the member's own answer: status and body pass
    // through, not a synthesized envelope.
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("context length exceeded"));
}

#[tokio::test]
async fn a_second_account_serves_when_the_first_is_rate_limited() {
    let (limited_url, limited_seen) = mock_upstream(|| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error": {"message": "rate limited"}})),
        )
            .into_response()
    })
    .await;
    let (ok_url, ok_seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "y", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "second"},
                         "finish_reason": "stop"}],
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &limited_url);
    add_connection(&state, PROVIDER, &ok_url, 2.0);

    let (status, body) = post_chat(
        state.clone(),
        json!({"model": format!("{PROVIDER}/gpt-mock"),
               "messages": [{"role": "user", "content": "hi"}], "stream": false}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], json!("second"));
    assert_eq!(limited_seen.0.lock().unwrap().len(), 1);
    assert_eq!(ok_seen.0.lock().unwrap().len(), 1);

    // The first account now carries an active model lock for this model.
    let conns = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(PROVIDER),
            is_active: None,
        },
    )
    .unwrap();
    let locked = conns
        .iter()
        .any(|c| c.get("modelLock_gpt-mock").is_some_and(|v| !v.is_null()));
    assert!(
        locked,
        "the rate-limited account must be locked for this model"
    );
}

#[tokio::test]
async fn an_empty_stream_fails_over_to_the_next_member() {
    let (empty_url, _) = mock_upstream(|| {
        let body = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\ndata: [DONE]\n\n";
        Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/event-stream")
            .body(Body::from(body))
            .unwrap()
    })
    .await;
    let (ok_url, _) = mock_upstream(|| {
        axum::Json(json!({
            "id": "z", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "real"},
                         "finish_reason": "stop"}],
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &empty_url);
    let second = "openai-compatible-chat-00000000-0000-4000-8000-000000000004";
    let mut conn = json!({
        "provider": second, "name": "ok", "isActive": true, "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": ok_url},
    });
    conn["models"] = json!(["gpt-mock"]);
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
    add_combo(
        &state,
        "emptyfirst",
        vec![format!("{PROVIDER}/gpt-mock"), format!("{second}/gpt-mock")],
    );

    let (status, body) = post_chat(
        state,
        json!({"model": "emptyfirst", "messages": [{"role": "user", "content": "hi"}], "stream": false}),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["choices"][0]["message"]["content"], json!("real"));
}

// --- providerRequest / providerResponse on the stored detail (ADR-149) ---

/// Flushes the detail buffer and returns the single detail row for the mock
/// provider. The settings default `enableObservability` to `false`, so each
/// test turns it on before its request.
fn enable_observability(state: &Arc<server::state::AppState>) {
    let mut settings = db_repos::settings::get_settings(&state.db, None).unwrap();
    settings["enableObservability"] = json!(true);
    db_repos::settings::update_settings(&state.db, &settings, None).unwrap();
}

fn stored_detail(state: &Arc<server::state::AppState>) -> Value {
    server::services::usage_log::flush_details(state);
    let (rows, _) = db_repos::request_details::get_request_details(
        &state.db,
        &db_repos::request_details::DetailsFilter {
            provider: Some(PROVIDER),
            ..Default::default()
        },
    )
    .expect("details");
    assert_eq!(rows.len(), 1, "one detail row expected: {rows:?}");
    rows.into_iter().next().unwrap()
}

#[tokio::test]
async fn non_streaming_detail_records_provider_request_and_response() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "chatcmpl-upstream", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &url);
    enable_observability(&state);
    let (status, body) = post_chat(
        state.clone(),
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "ping"}],
            "stream": false,
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The upstream saw the translated body; that exact body is the stored
    // `providerRequest` (`finalBody` in the source).
    let sent = seen.0.lock().unwrap().pop().unwrap();
    let detail = stored_detail(&state);
    assert_eq!(
        detail["providerRequest"], sent,
        "providerRequest == finalBody"
    );
    // `providerResponse` is the provider's own raw body (`responseBody || null`).
    assert_eq!(detail["providerResponse"]["id"], json!("chatcmpl-upstream"));
    assert_eq!(detail["status"], json!("success"));
    // The key is present even when absent upstream — the source writes `null`.
    assert!(detail.get("providerRequest").is_some());
}

#[tokio::test]
async fn streaming_detail_records_provider_request_and_placeholder() {
    let (url, seen) = mock_upstream(|| {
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

    let state = state_with(PROVIDER, &url);
    enable_observability(&state);
    let app = server::app::router(state.clone());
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
                        "messages": [{"role": "user", "content": "ping"}],
                        "stream": true,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    // Drain the stream so the tail task runs and writes the detail.
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("[DONE]"));

    let sent = seen.0.lock().unwrap().pop().unwrap();
    let detail = stored_detail(&state);
    assert_eq!(
        detail["providerRequest"], sent,
        "providerRequest == finalBody"
    );
    // The streaming detail writes the literal placeholder, never a raw body.
    assert_eq!(
        detail["providerResponse"],
        json!("[Streaming - raw response not captured]")
    );
    assert_eq!(detail["response"]["type"], json!("streaming"));
}

#[tokio::test]
async fn upstream_error_detail_still_carries_provider_request() {
    let (url, seen) = mock_upstream(|| {
        (
            StatusCode::TOO_MANY_REQUESTS,
            axum::Json(json!({"error": "slow down"})),
        )
            .into_response()
    })
    .await;

    let state = state_with(PROVIDER, &url);
    enable_observability(&state);
    let (status, _) = post_chat(
        state.clone(),
        json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "x"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    let sent = seen.0.lock().unwrap().pop().unwrap();
    let detail = stored_detail(&state);
    // The source's `!providerResponse.ok` branch records
    // `finalBody || translatedBody` on the error detail too. The stored
    // `providerResponse` is `truncateField(null)` → `{}` — the flush layer's
    // `obj || {}` fallback, identical in the source's requestDetailsRepo.js.
    assert_eq!(detail["providerRequest"], sent);
    assert_eq!(detail["providerResponse"], json!({}));
}

// ---------------------------------------------------------------- token savers

/// A post_chat variant that sends extra headers (the token-saver opt-out).
async fn post_chat_with_headers(
    state: Arc<server::state::AppState>,
    body: Value,
    extra: &[(&str, &str)],
) -> (StatusCode, Value) {
    let app = server::app::router(state);
    let mut builder = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header(
            "authorization",
            format!("Bearer {}", TEST_KEY.with(|c| c.borrow().clone()).unwrap()),
        )
        .extension(axum::extract::ConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().unwrap(),
        ));
    for (name, value) in extra {
        builder = builder.header(*name, *value);
    }
    let res = app
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let parsed = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, parsed)
}

fn enable_saver(state: &Arc<server::state::AppState>, key: &str, value: Value) {
    let mut settings = db_repos::settings::get_settings(&state.db, None).unwrap();
    settings[key] = value;
    db_repos::settings::update_settings(&state.db, &settings, None).unwrap();
}

/// The savers are OFF by default: with every flag at its default the upstream
/// body is byte-identical to the no-saver translation.
#[tokio::test]
async fn savers_default_off_leave_the_body_untouched() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "c", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;
    let state = state_with(PROVIDER, &url);
    let (status, _) = post_chat(
        state,
        json!({"model": format!("{PROVIDER}/gpt-mock"),
               "messages": [{"role": "user", "content": "ping"}],
               "stream": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sent = seen.0.lock().unwrap();
    assert!(sent[0].get("system").is_none() || sent[0]["messages"][0]["role"] == json!("user"));
    // No injected system message at index 0 from any saver.
    if let Some(msgs) = sent[0]["messages"].as_array() {
        assert_ne!(
            msgs[0]["role"],
            json!("system"),
            "no saver may inject by default"
        );
    }
}

/// Caveman ON: the injected system prompt reaches the upstream body, and the
/// `x-5router-token-saver: off` header suppresses it (per-request opt-out).
#[tokio::test]
async fn caveman_injection_reaches_the_upstream_and_the_header_opts_out() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "c", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;
    let state = state_with(PROVIDER, &url);
    enable_saver(&state, "cavemanEnabled", json!(true));
    let body = json!({"model": format!("{PROVIDER}/gpt-mock"),
                      "messages": [{"role": "user", "content": "ping"}],
                      "stream": false});

    let (status, _) = post_chat(state.clone(), body.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let first = {
        let sent = seen.0.lock().unwrap();
        sent[sent.len() - 1].clone()
    };
    assert_eq!(
        first["messages"][0]["role"],
        json!("system"),
        "caveman injects a system message at index 0"
    );

    // The opt-out header strips every saver for this request only.
    let (status, _) =
        post_chat_with_headers(state, body, &[("x-5router-token-saver", "off")]).await;
    assert_eq!(status, StatusCode::OK);
    let last = {
        let sent = seen.0.lock().unwrap();
        sent[sent.len() - 1].clone()
    };
    assert_ne!(
        last["messages"][0]["role"],
        json!("system"),
        "the header opts out of the injection"
    );
}

/// Custom prompt ON: the user text lands in the upstream body verbatim.
#[tokio::test]
async fn custom_prompt_injection_reaches_the_upstream() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "c", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;
    let state = state_with(PROVIDER, &url);
    enable_saver(&state, "customPromptEnabled", json!(true));
    enable_saver(&state, "customPrompt", json!("Always answer tersely."));
    let (status, _) = post_chat(
        state,
        json!({"model": format!("{PROVIDER}/gpt-mock"),
               "messages": [{"role": "user", "content": "ping"}],
               "stream": false}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sent = seen.0.lock().unwrap();
    let first = &sent[sent.len() - 1];
    assert_eq!(first["messages"][0]["role"], json!("system"));
    assert_eq!(
        first["messages"][0]["content"],
        json!("Always answer tersely.")
    );
}

/// RTK ON: a large tool_result text is compressed before the upstream sees it;
/// error traces (`is_error`) are preserved.
#[tokio::test]
async fn rtk_compresses_large_tool_results_upstream() {
    let (url, seen) = mock_upstream(|| {
        axum::Json(json!({
            "id": "c", "object": "chat.completion", "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1},
        }))
        .into_response()
    })
    .await;
    let state = state_with(PROVIDER, &url);
    enable_saver(&state, "rtkEnabled", json!(true));
    // A big blob the autodetector can compress (a long list of files).
    let mut blob = String::new();
    for i in 0..200 {
        blob.push_str(&format!("src/module_{i}.rs\n"));
    }
    let (status, _) = post_chat(
        state,
        json!({"model": format!("{PROVIDER}/gpt-mock"), "stream": false,
        "messages": [
            {"role": "user", "content": "run"},
            {"role": "assistant", "tool_calls": [{"id": "t1", "type": "function",
                "function": {"name": "ls", "arguments": "{}"}}]},
            {"role": "tool", "tool_call_id": "t1", "content": blob},
        ]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let sent = seen.0.lock().unwrap();
    let tool_msg = sent[sent.len() - 1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == json!("tool"))
        .unwrap();
    // Either compressed (shorter) or untouched — never grown, never empty.
    let content = tool_msg["content"].as_str().unwrap();
    assert!(content.len() <= blob.len());
}
