#![cfg(feature = "test-hooks")]

//! `POST /v1/chat/completions` for Vertex: the URL each credential shape gets,
//! the Bearer, the Gemini request body, and the two refusals that must happen
//! before anything is sent.
//!
//! The upstream is a loopback mock standing in for
//! `aiplatform.googleapis.com`, so the assertions are about what Rust **sent**
//! and what it **emitted** from a real Gemini SSE stream.
//!
//! Security: the connection carries a throwaway service-account key
//! (`fixtures/vertex_test_key.pkcs8`) and the OAuth token is pre-seeded into the
//! cache, so nothing here reaches Google and no real credential exists. The mock
//! echoes shape only, never a key.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Json, Router};
use serde_json::{json, Value};
use tower::ServiceExt;

const HOST: &str = "https://aiplatform.googleapis.com";
const SA_EMAIL: &str = "sa@test.iam.gserviceaccount.com";
const SA_PRIVATE_KEY: &str = include_str!("fixtures/vertex_test_key.pkcs8");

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
    /// `path` plus the query, for the `?key=` / `?alt=sse` assertions.
    full: String,
    headers: BTreeMap<String, String>,
    body: Value,
}

thread_local! {
    static TEST_KEY: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn sa_json() -> String {
    sa_json_for(SA_EMAIL)
}

/// The same key under another `client_email`: the mint cache is keyed by it and
/// lives for the process, so a test that needs a fresh mint picks its own.
fn sa_json_for(email: &str) -> String {
    format!(
        r#"{{"type":"service_account","client_email":"{email}","private_key":{},"project_id":"test-project"}}"#,
        serde_json::to_string(SA_PRIVATE_KEY).unwrap()
    )
}

/// Pin the minted token so `refresh_vertex_token` answers from the cache instead
/// of signing a JWT and POSTing to the real Google token endpoint.
fn seed_token() {
    let now = server::services::token_refresh::test_now_ms();
    server::services::token_refresh::test_vertex_cache_insert(
        SA_EMAIL,
        "tok-test",
        now + 3_600_000,
    );
}

type Reply = dyn Fn(&str) -> Response + Send + Sync;

/// The mock: records the request, then answers with the chosen body. The reply
/// also sees the request line, so a test can route the `resolveProjectId` probe
/// apart from the real call.
async fn mock_vertex(reply: impl Fn(&str) -> Response + Send + Sync + 'static) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let reply = Arc::new(reply);
    let app = Router::new()
        .fallback(any(
            |State((seen, reply)): State<(Seen, Arc<Reply>)>,
             headers: axum::http::HeaderMap,
             uri: axum::http::Uri,
             body: Bytes| async move {
                let full = uri
                    .path_and_query()
                    .map(|p| p.as_str().to_string())
                    .unwrap_or_default();
                let mut captured = Captured {
                    path: uri.path().to_string(),
                    full: full.clone(),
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
                reply(&full)
            },
        ))
        .with_state((seen.clone(), reply));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), seen)
}

fn state_with(provider: &str, connection: Value) -> Arc<server::state::AppState> {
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
    let mut connection = connection;
    connection["provider"] = json!(provider);
    connection["name"] = json!("vertex-mock");
    connection["isActive"] = json!(true);
    db_repos::connections::create_provider_connection(
        &state.db,
        &connection,
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    state
}

/// A Vertex connection whose `apiKey` is the throwaway service-account JSON.
fn sa_state(provider: &str, extra_psd: Value) -> Arc<server::state::AppState> {
    seed_token();
    state_with(
        provider,
        json!({
            "authType": "apikey",
            "apiKey": sa_json(),
            "providerSpecificData": extra_psd,
            "models": ["gemini-2.5-flash", "gemini-4-argon"],
        }),
    )
}

/// A raw-key connection (no OAuth shape), optionally carrying a project.
fn raw_key_state(provider: &str, psd: Value) -> Arc<server::state::AppState> {
    raw_key_state_with(provider, psd, "AIzaTEST")
}

/// The same, with the key chosen by the test: the `resolveProjectId` cache is
/// keyed by key value and lives for the process.
fn raw_key_state_with(provider: &str, psd: Value, api_key: &str) -> Arc<server::state::AppState> {
    state_with(
        provider,
        json!({
            "authType": "apikey",
            "apiKey": api_key,
            "providerSpecificData": psd,
            "models": ["gemini-2.5-flash", "llama-4"],
        }),
    )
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

/// A whole `generateContent` body, as the mock answers a non-streaming call.
fn gemini_body() -> Value {
    json!({
        "responseId": "resp-1",
        "modelVersion": "gemini-2.5-flash",
        "candidates": [{
            "content": { "parts": [{ "text": "hello from vertex" }] },
            "finishReason": "STOP",
        }],
        "usageMetadata": {
            "promptTokenCount": 3,
            "candidatesTokenCount": 4,
            "totalTokenCount": 7,
        },
    })
}

/// SA JSON: project-scoped URL, Bearer, and the Gemini wire body — and the whole
/// answer comes back as one `chat.completion`, not an empty 502.
#[tokio::test]
async fn a_service_account_call_is_project_scoped_and_bears_a_token() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(gemini_body()).into_response()).await;
    let state = sa_state("vertex", json!({}));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-2.5-flash", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    let request = &captured[0];
    assert_eq!(
        request.path,
        "/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent",
        "{}",
        request.full
    );
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer tok-test")
    );
    assert_eq!(
        request.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    // The body is Gemini-shaped (`contents`, not `messages`).
    assert!(request.body.get("contents").is_some(), "{:?}", request.body);
    assert!(request.body.get("messages").is_none());

    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["object"], json!("chat.completion"));
    assert_eq!(parsed["model"], json!("gemini-2.5-flash"));
    assert_eq!(parsed["choices"][0]["message"]["role"], json!("assistant"));
    assert_eq!(
        parsed["choices"][0]["message"]["content"],
        json!("hello from vertex")
    );
    assert_eq!(parsed["choices"][0]["finish_reason"], json!("stop"));
    assert_eq!(parsed["usage"]["prompt_tokens"], json!(3));
    assert_eq!(parsed["usage"]["completion_tokens"], json!(4));
}

/// Streaming: `:streamGenerateContent?alt=sse`, and the Gemini SSE becomes
/// OpenAI chunks carrying the text.
#[tokio::test]
async fn a_vertex_stream_is_sse_and_translated() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| {
        let sse = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hello\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\" vertex\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        );
        let mut res = Response::new(Body::from(sse.to_string()));
        res.headers_mut()
            .insert(header::CONTENT_TYPE, "text/event-stream".parse().unwrap());
        res
    })
    .await;
    let state = sa_state("vertex", json!({}));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, text) = post_chat(state, "vertex/gemini-2.5-flash", true).await;
    assert_eq!(status, StatusCode::OK, "{text}");

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert_eq!(
        captured[0].path,
        "/v1/projects/test-project/locations/us-central1/publishers/google/models/gemini-2.5-flash:streamGenerateContent",
        "{}",
        captured[0].full
    );
    assert!(captured[0].full.contains("alt=sse"), "{}", captured[0].full);
    assert_eq!(
        captured[0].headers.get("accept").map(String::as_str),
        Some("text/event-stream")
    );

    assert!(text.contains("data: "), "{text}");
    assert!(text.contains("hello"), "{text}");
    assert!(text.contains(" vertex"), "{text}");
    // The client gets OpenAI chunk objects, not the Gemini body.
    assert!(text.contains("chat.completion.chunk"), "{text}");
    assert!(text.contains("[DONE]"), "{text}");
}

/// A model whose registry entry pins `defaultLocation: "global"` must not fall
/// back to the regional default.
#[tokio::test]
async fn a_global_only_model_uses_the_global_location() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(gemini_body()).into_response()).await;
    let state = sa_state("vertex", json!({}));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-4-argon", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let captured = seen.lock().unwrap().clone();
    assert!(
        captured[0].path.contains("/locations/global/"),
        "{}",
        captured[0].full
    );
}

/// An explicit `location` beats the model's default.
#[tokio::test]
async fn the_connection_location_beats_the_model_default() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(gemini_body()).into_response()).await;
    let state = sa_state("vertex", json!({ "location": "europe-west4" }));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-4-argon", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let captured = seen.lock().unwrap().clone();
    assert!(
        captured[0].path.contains("/locations/europe-west4/"),
        "{}",
        captured[0].full
    );
}

/// A partner model with no configured project probes for one (the source's
/// `resolveProjectId`) and, when the probe names none, throws before the real
/// call — the 502 `chatCore.js` gives a thrown executor error.
#[tokio::test]
async fn a_partner_call_without_a_project_is_refused_before_the_real_call() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(json!({})).into_response()).await;
    let state = raw_key_state("vertex-partner", json!({}));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex-partner/llama-4", false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("project_id"), "{body}");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1, "only the probe ran");
    assert!(
        captured[0].full.contains("__probe__"),
        "{}",
        captured[0].full
    );
}

/// A raw key with a project takes the global OpenAI-compatible partner endpoint
/// and the body is passed through as OpenAI.
#[tokio::test]
async fn a_partner_call_uses_the_global_openai_endpoint() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| {
        Json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "created": 1,
            "model": "llama-4",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "partner hi" },
                "finish_reason": "stop",
            }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3 },
        }))
        .into_response()
    })
    .await;
    let state = raw_key_state("vertex-partner", json!({ "projectId": "proj-1" }));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex-partner/llama-4", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(
        captured[0].path,
        "/v1/projects/proj-1/locations/global/endpoints/openapi/chat/completions"
    );
    // The raw key rides the query string, never a Bearer header.
    assert!(
        captured[0].full.contains("key=AIzaTEST"),
        "{}",
        captured[0].full
    );
    assert!(!captured[0].headers.contains_key("authorization"));
    assert_eq!(captured[0].body["messages"][0]["content"], json!("hi"));
    assert!(captured[0].body.get("contents").is_none());

    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["choices"][0]["message"]["content"],
        json!("partner hi")
    );
}

/// The Google token endpoint, mocked: records each form body and answers with
/// the OAuth wire shape the ADC lane parses.
async fn mock_token() -> (String, Arc<Mutex<Vec<String>>>) {
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let seen = bodies.clone();
    let app = Router::new().fallback(any(move |headers: axum::http::HeaderMap, body: Bytes| {
        let seen = seen.clone();
        async move {
            assert_eq!(
                headers.get("content-type").map(|v| v.to_str().unwrap()),
                Some("application/x-www-form-urlencoded")
            );
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&body).to_string());
            Json(json!({
                "access_token": "adc-token",
                "expires_in": 3600,
                "refresh_token": "rtok",
                "token_type": "Bearer",
            }))
            .into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), bodies)
}

fn adc_json() -> String {
    json!({
        "type": "authorized_user",
        "client_id": "cid.apps.googleusercontent.com",
        "client_secret": "csecret",
        "refresh_token": "rtok",
        "quota_project_id": "adc-project",
    })
    .to_string()
}

/// ADC (`authorized_user`): the JSON's refresh token is exchanged at Google's
/// token endpoint, the project comes from `quota_project_id`, and the caller's
/// Bearer is the exchanged token — not the raw JSON.
#[tokio::test]
async fn an_adc_connection_exchanges_its_refresh_token_and_uses_its_project() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(gemini_body()).into_response()).await;
    let (token_base, token_bodies) = mock_token().await;
    let _token_hook = server::test_hooks::token_url_override(token_base);
    let state = state_with(
        "vertex",
        json!({
            "authType": "apikey",
            "apiKey": adc_json(),
            "providerSpecificData": {},
            "models": ["gemini-2.5-flash"],
        }),
    );
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-2.5-flash", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let posted = token_bodies.lock().unwrap().clone();
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(
        posted[0].contains("grant_type=refresh_token"),
        "{}",
        posted[0]
    );
    assert!(posted[0].contains("refresh_token=rtok"), "{}", posted[0]);
    assert!(
        posted[0].contains("client_id=cid.apps.googleusercontent.com"),
        "{}",
        posted[0]
    );
    assert!(posted[0].contains("client_secret=csecret"), "{}", posted[0]);

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert!(
        captured[0]
            .path
            .starts_with("/v1/projects/adc-project/locations/"),
        "{}",
        captured[0].full
    );
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some("Bearer adc-token")
    );
    // The ADC JSON never travels upstream.
    assert!(!captured[0].full.contains("rtok"), "{}", captured[0].full);
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["object"], json!("chat.completion"));
}

/// An ADC connection with no project is refused locally — the source's
/// `buildUrl` throw, not a billed upstream call.
#[tokio::test]
async fn an_adc_connection_without_a_project_is_refused() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| Json(gemini_body()).into_response()).await;
    let (token_base, _token_bodies) = mock_token().await;
    let _token_hook = server::test_hooks::token_url_override(token_base);
    let mut adc: Value = serde_json::from_str(&adc_json()).unwrap();
    adc.as_object_mut().unwrap().remove("quota_project_id");
    let state = state_with(
        "vertex",
        json!({
            "authType": "apikey",
            "apiKey": adc.to_string(),
            "providerSpecificData": {},
            "models": ["gemini-2.5-flash"],
        }),
    );
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-2.5-flash", false).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("project_id"), "{body}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "a rejected configuration must not reach upstream"
    );
}

/// 401 from upstream: the forced refresh re-mints and the retry carries a new
/// Bearer — the source's `refreshWithRetry` + one retry. Without the forced-
/// refresh gate widening this is a bare 401 to the client.
#[tokio::test]
async fn a_401_triggers_one_forced_refresh_and_one_retry() {
    let _guard = lock().await;
    // The minted token lives under the 5-minute reuse window, so every mint is a
    // fresh POST; the mock issues a new token each time.
    let minted = Arc::new(Mutex::new(0usize));
    let token_seen = minted.clone();
    let token_app = Router::new().fallback(any(move || {
        let token_seen = token_seen.clone();
        async move {
            let mut n = token_seen.lock().unwrap();
            *n += 1;
            Json(json!({
                "access_token": format!("tok-{n}"),
                "expires_in": 60,
                "token_type": "Bearer",
            }))
        }
    }));
    let token_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let token_base = format!("http://{}", token_listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(token_listener, token_app).await.unwrap() });
    let _token_hook = server::test_hooks::token_url_override(token_base);

    // First call: 401. Anything after: 200 — so the retry is what decides.
    let calls = Arc::new(Mutex::new(0usize));
    let call_seen = calls.clone();
    let (base, seen) = mock_vertex(move |_| {
        let mut n = call_seen.lock().unwrap();
        *n += 1;
        if *n == 1 {
            let mut res = Response::new(Body::from(
                json!({ "error": { "code": 401, "message": "Invalid credentials" } }).to_string(),
            ));
            *res.status_mut() = StatusCode::UNAUTHORIZED;
            return res;
        }
        Json(gemini_body()).into_response()
    })
    .await;
    let state = state_with(
        "vertex",
        json!({
            "authType": "apikey",
            "apiKey": sa_json_for("forced-refresh@test.iam.gserviceaccount.com"),
            "providerSpecificData": {},
            "models": ["gemini-2.5-flash"],
        }),
    );
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-2.5-flash", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 2, "one call plus exactly one retry");
    assert_eq!(
        captured[0].headers.get("authorization").map(String::as_str),
        Some("Bearer tok-1")
    );
    // The mock hands out a 60 s token, so every step re-mints: what matters is
    // that the retry does not re-send the token the upstream just rejected.
    assert_ne!(
        captured[1].headers.get("authorization"),
        captured[0].headers.get("authorization"),
        "the retry carries a newly minted token"
    );
    assert!(*minted.lock().unwrap() >= 2, "a forced refresh re-minted");
}

/// A partner raw key with no project: the probe's 404 names the project, and
/// the real call then uses it — the source's `resolveProjectId`.
#[tokio::test]
async fn a_partner_raw_key_resolves_its_project_from_the_probe_error() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|full| {
        if full.contains("__probe__") {
            let mut res = Response::new(Body::from(
                json!({ "error": { "code": 404, "message":
                    "Publisher Model `projects/acme-123/locations/global/...` was not found" } })
                .to_string(),
            ));
            *res.status_mut() = StatusCode::NOT_FOUND;
            return res;
        }
        Json(json!({
            "id": "chatcmpl-2",
            "object": "chat.completion",
            "model": "llama-4",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "resolved hi" },
                "finish_reason": "stop",
            }],
        }))
        .into_response()
    })
    .await;
    let state = raw_key_state_with("vertex-partner", json!({}), "AIzaRESOLVE1");
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex-partner/llama-4", false).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 2, "probe, then the real call");
    assert!(
        captured[0].full.contains("__probe__"),
        "{}",
        captured[0].full
    );
    assert!(
        captured[0].full.contains("key=AIzaRESOLVE1"),
        "{}",
        captured[0].full
    );
    assert_eq!(
        captured[1].path,
        "/v1/projects/acme-123/locations/global/endpoints/openapi/chat/completions"
    );
    let parsed: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        parsed["choices"][0]["message"]["content"],
        json!("resolved hi")
    );
}

/// A probe that names no project is a local error with the source's message —
/// and the real call is never attempted.
#[tokio::test]
async fn a_partner_raw_key_that_cannot_resolve_its_project_fails_locally() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|full| {
        if full.contains("__probe__") {
            let mut res = Response::new(Body::from(
                json!({ "error": { "code": 400, "message": "API key not valid" } }).to_string(),
            ));
            *res.status_mut() = StatusCode::BAD_REQUEST;
            return res;
        }
        Json(json!({})).into_response()
    })
    .await;
    let state = raw_key_state_with("vertex-partner", json!({}), "AIzaRESOLVE2");
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex-partner/llama-4", false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("could not resolve project_id"), "{body}");
    let captured = seen.lock().unwrap().clone();
    assert_eq!(captured.len(), 1, "only the probe ran");
    assert!(
        captured[0].full.contains("__probe__"),
        "{}",
        captured[0].full
    );
}

/// An upstream failure surfaces with its own status and a summarized message,
/// not a swallowed empty body.
#[tokio::test]
async fn an_upstream_error_is_surfaced() {
    let _guard = lock().await;
    let (base, seen) = mock_vertex(|_| {
        let mut res = Response::new(Body::from(
            json!({ "error": { "code": 429, "message": "Quota exceeded" } }).to_string(),
        ));
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        res.headers_mut()
            .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        res
    })
    .await;
    let state = sa_state("vertex", json!({}));
    let _hook = server::test_hooks::chat_host_override([(HOST.to_string(), base)]);
    let (status, body) = post_chat(state, "vertex/gemini-2.5-flash", false).await;
    // The retry ladder owns the final status, but the upstream's own text must
    // survive into the client's error rather than becoming a bare "empty".
    assert!(!status.is_success(), "{status} {body}");
    assert!(body.contains("Quota exceeded"), "{body}");
    assert!(!seen.lock().unwrap().is_empty(), "the call was attempted");
}
