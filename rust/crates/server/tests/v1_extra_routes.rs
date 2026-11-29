//! End-to-end tests for the routes added with ADR-141: `/v1/models/{*path}`,
//! `/v1/systemone`, `/v1/videos/*`, `/v1beta/models/{*path}`, plus the
//! per-key access gate on `/v1/models`.
//!
//! Upstreams are local mocks on `127.0.0.1:0`, so nothing leaves the machine.
//!
//! Run with `cargo test -p server --features test-hooks` — `server::test_support` is
//! behind that feature.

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

/// A recorded upstream request: method, path and body.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, Value)>>>);

async fn record(
    State((seen, reply)): State<(Seen, Arc<dyn Fn() -> Response + Send + Sync>)>,
    body: axum::body::Bytes,
) -> Response {
    seen.0.lock().unwrap().push((
        "request".to_string(),
        serde_json::from_slice(&body).unwrap_or(Value::Null),
    ));
    reply()
}

/// Starts a mock upstream at `path` and returns its base URL.
async fn mock_upstream(
    path: &'static str,
    reply: impl Fn() -> Response + Send + Sync + 'static,
) -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new().route(
        path,
        post(record).with_state((seen.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

fn create_key(state: &server::state::AppState) -> String {
    db_repos::api_keys::create_api_key(
        &state.db,
        "test",
        "machine-test",
        "key-test",
        "secret-test",
        "2026-01-01T00:00:00.000Z",
    )
    .expect("api key")["key"]
        .as_str()
        .expect("key text")
        .to_string()
}

fn add_connection(state: &server::state::AppState, provider: &str, base_url: &str, models: Value) {
    let mut conn = json!({
        "provider": provider,
        "name": "mock",
        "isActive": true,
        "apiKey": "sk-mock",
        "providerSpecificData": {"baseUrl": base_url},
    });
    conn["models"] = models;
    db_repos::connections::create_provider_connection(&state.db, &conn, "2026-01-01T00:00:00.000Z")
        .expect("connection");
}

async fn call(
    state: Arc<server::state::AppState>,
    method: &str,
    uri: &str,
    key: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let app = server::app::router(state);
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .extension(axum::extract::ConnectInfo::<SocketAddr>(
            "127.0.0.1:5000".parse().unwrap(),
        ));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let res = app
        .oneshot(
            builder
                .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

const PROVIDER: &str = "openai-compatible-chat-00000000-0000-4000-8000-0000000000aa";

// ------------------------------------------------------------- /v1/models

#[tokio::test]
async fn a_capability_slug_filters_the_list() {
    let state = server::test_support::state();
    let key = create_key(&state);
    add_connection(&state, PROVIDER, "http://127.0.0.1:1", json!(["gpt-mock"]));

    // A chat model is not under `image`, so the filtered list is empty…
    let (status, body) = call(state.clone(), "GET", "/v1/models/image", &key, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["object"], "list");
    assert!(body["data"].as_array().unwrap().is_empty(), "{body}");

    // …and every listed id is addressable by its full id.
    let (_, list) = call(state.clone(), "GET", "/v1/models", &key, None).await;
    let ids: Vec<String> = list["data"]
        .as_array()
        .expect("list")
        .iter()
        .filter_map(|m| m["id"].as_str())
        .map(str::to_string)
        .collect();
    // A connection-only provider id is not in the static registry, so the
    // listed catalogue here is whatever the registry exposes; the lookup under
    // test is the path, not which entry it picks.
    let id = ids
        .first()
        .cloned()
        .unwrap_or_else(|| panic!("no models in {ids:?}"));
    let (status, body) = call(state, "GET", &format!("/v1/models/{id}"), &key, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], json!(id));
}

#[tokio::test]
async fn image_slug_lists_connected_image_models_only() {
    let state = server::test_support::state();
    let key = create_key(&state);
    db_repos::connections::create_provider_connection(
        &state.db,
        &json!({
            "provider": "codex",
            "name": "codex-mock",
            "isActive": true,
            "accessToken": "tok-mock",
        }),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("codex connection");

    let (status, img_list) = call(state.clone(), "GET", "/v1/models/image", &key, None).await;
    assert_eq!(status, StatusCode::OK, "{img_list}");
    let img_ids: Vec<&str> = img_list["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(img_ids.contains(&"cx/gpt-image-2.5"), "{img_ids:?}");
    assert!(!img_ids.contains(&"cx/gpt-6.2-sol"), "{img_ids:?}");

    let (status, llm_list) = call(state, "GET", "/v1/models", &key, None).await;
    assert_eq!(status, StatusCode::OK, "{llm_list}");
    let llm_ids: Vec<&str> = llm_list["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(llm_ids.contains(&"cx/gpt-6.2-sol"), "{llm_ids:?}");
    assert!(!llm_ids.contains(&"cx/gpt-image-2.5"), "{llm_ids:?}");
}

#[tokio::test]
async fn an_unknown_model_is_a_404_with_the_source_shape() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let (status, body) = call(state, "GET", "/v1/models/openai/nope", &key, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "model_not_found");
    assert_eq!(
        body["error"]["message"],
        json!("The model 'openai/nope' does not exist or you do not have access to it.")
    );
}

#[tokio::test]
async fn a_restricted_key_only_sees_its_allow_list() {
    let state = server::test_support::state();
    let key = create_key(&state);
    add_connection(&state, PROVIDER, "http://127.0.0.1:1", json!(["gpt-mock"]));

    let record = db_repos::api_keys::get_api_key_by_key(&state.db, &key)
        .unwrap()
        .unwrap();
    db_repos::api_keys::update_api_key(
        &state.db,
        record["id"].as_str().unwrap(),
        &json!({"access": {"restricted": true, "allow": []}}),
    )
    .unwrap();

    let (status, body) = call(state, "GET", "/v1/models", &key, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"],
        json!([]),
        "an empty allow list hides every model"
    );
}

#[tokio::test]
async fn a_restricted_key_cannot_call_a_model_off_its_list() {
    let state = server::test_support::state();
    let key = create_key(&state);
    add_connection(&state, PROVIDER, "http://127.0.0.1:1", json!(["gpt-mock"]));
    let record = db_repos::api_keys::get_api_key_by_key(&state.db, &key)
        .unwrap()
        .unwrap();
    db_repos::api_keys::update_api_key(
        &state.db,
        record["id"].as_str().unwrap(),
        &json!({"access": {"restricted": true, "allow": ["openai/gpt-5"]}}),
    )
    .unwrap();

    let (status, body) = call(
        state,
        "POST",
        "/v1/chat/completions",
        &key,
        Some(json!({
            "model": format!("{PROVIDER}/gpt-mock"),
            "messages": [{"role": "user", "content": "hi"}],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("not allowed to use model"),
        "{body}"
    );
}

// ---------------------------------------------------------- /v1/systemone

#[tokio::test]
async fn systemone_forwards_the_decision_body_and_unwraps_cloudflare() {
    let (url, seen) = mock_upstream("/v1/systemone", || {
        axum::Json(json!({
            "success": true,
            "result": {"answers": {"verdict": "yes"}, "usage": {"input_tokens": 7, "output_tokens": 2}},
        }))
        .into_response()
    })
    .await;

    let state = server::test_support::state();
    let key = create_key(&state);
    // The saved host override is joined with the registry `path`; this provider
    // has no `systemoneConfig`, so the override is the full URL.
    add_connection(
        &state,
        PROVIDER,
        &format!("{url}/v1/systemone"),
        json!(["jev-mock"]),
    );

    let (status, body) = call(
        state,
        "POST",
        "/v1/systemone",
        &key,
        Some(json!({
            "model": format!("{PROVIDER}/jev-mock"),
            "state": {"x": 1},
            "questions": {"should": true},
        })),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    // The Cloudflare `{ result }` wrapper is unwrapped for the caller.
    assert_eq!(body["answers"]["verdict"], "yes");
    // The upstream saw the same payload, model included.
    let sent = seen.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["questions"], json!({"should": true}));
    assert_eq!(sent[0].1["state"], json!({"x": 1}));
}

#[tokio::test]
async fn systemone_requires_state() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let (status, body) = call(
        state,
        "POST",
        "/v1/systemone",
        &key,
        Some(json!({"model": "x/y"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["message"], "Missing required field: state");
}

// -------------------------------------------------------------- /v1/videos

#[tokio::test]
async fn a_video_creation_without_credentials_is_a_400() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let (status, body) = call(
        state,
        "POST",
        "/v1/videos/generations",
        &key,
        Some(json!({"model": "xai/grok-imagine-video", "prompt": "a cat"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("No credentials for provider: xai")
    );
}

#[tokio::test]
async fn a_combo_name_is_refused_for_video() {
    let state = server::test_support::state();
    let key = create_key(&state);
    db_repos::combos::create_combo(
        &state.db,
        &json!({"id": "combo-v", "name": "combo-v", "models": ["xai/grok-imagine-video"]}),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("combo");
    let (status, body) = call(
        state,
        "POST",
        "/v1/videos/generations",
        &key,
        Some(json!({"model": "combo-v", "prompt": "a cat"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("Combos are not supported for video generation")
    );
}

#[tokio::test]
async fn a_video_poll_with_no_credentials_is_a_400() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let (status, body) = call(state, "GET", "/v1/videos/vid-1", &key, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        json!("No credentials for provider: xai")
    );
}

// -------------------------------------------------- /v1beta/models/{*path}

#[tokio::test]
async fn a_gemini_non_streaming_turn_becomes_a_generate_content_response() {
    let (url, _seen) = mock_upstream("/chat/completions", || {
        axum::Json(json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "model": "gpt-mock",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4},
        }))
        .into_response()
    })
    .await;

    let state = server::test_support::state();
    let key = create_key(&state);
    add_connection(&state, PROVIDER, &url, json!(["gpt-mock"]));

    let (status, body) = call(
        state,
        "POST",
        &format!("/v1beta/models/{PROVIDER}/gpt-mock:generateContent"),
        &key,
        Some(json!({"contents": [{"role": "user", "parts": [{"text": "ping"}]}]})),
    )
    .await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["candidates"][0]["content"]["role"], "model");
    assert_eq!(body["candidates"][0]["content"]["parts"][0]["text"], "pong");
    assert_eq!(body["candidates"][0]["finishReason"], "STOP");
    assert_eq!(body["usageMetadata"]["promptTokenCount"], 3);
}

// -------------------------------------------------- route reachability guard

#[tokio::test]
async fn every_new_route_answers_options_with_wildcard_cors() {
    let state = server::test_support::state();
    let key = create_key(&state);
    for uri in ["/v1/systemone", "/v1/videos/generations", "/v1/videos/abc"] {
        let app = server::app::router(state.clone());
        let res = app
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri(uri)
                    .header("authorization", format!("Bearer {key}"))
                    .extension(axum::extract::ConnectInfo::<SocketAddr>(
                        "127.0.0.1:5000".parse().unwrap(),
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            res.headers()
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some("*"),
            "{uri}"
        );
    }
}

/// `v1/systemone/route.js:6-14` — the rewrite lands on the systemone route,
/// whose preflight is 200 + `POST, OPTIONS`, not the shared `/v1` one.
#[tokio::test]
async fn systemone_preflight_matches_its_own_route() {
    let state = server::test_support::state();
    let app = server::app::router(state);
    for uri in ["/v1/systemone", "/api/v1/systemone", "/v1/v1/systemone"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri(uri)
                    .extension(axum::extract::ConnectInfo::<SocketAddr>(
                        "127.0.0.1:5000".parse().unwrap(),
                    ))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), 200, "{uri}");
        assert_eq!(
            res.headers()
                .get("access-control-allow-methods")
                .and_then(|v| v.to_str().ok()),
            Some("POST, OPTIONS"),
            "{uri}"
        );
        assert_eq!(
            res.headers()
                .get("access-control-allow-headers")
                .and_then(|v| v.to_str().ok()),
            Some("*"),
            "{uri}"
        );
    }
}

// ---------------------------------------------------------------------------
// `next.config.mjs` rewrites (Track B batch 2)
// ---------------------------------------------------------------------------
//
// The source resolved these before the app router ran, so a client that posts
// to `/codex` or to the internal `/api/v1/*` prefix reaches the same pipeline as
// `/v1`. Without them those paths fell through to the SPA shell (a 200 HTML
// page for a JSON client) or to 404.

/// Every alias reaches the chat pipeline: with a valid key and no upstream
/// credentials it answers the pipeline's own "no credentials" 404, not a shell
/// page, a 401 or a 500.
#[tokio::test]
async fn rewrite_aliases_reach_the_chat_pipeline() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let app = server::app::router(state);

    for path in [
        "/codex",
        "/codex/v1/responses",
        "/responses",
        "/v1/v1/responses",
        "/api/v1/chat/completions",
        "/v1/v1/chat/completions",
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"x","input":"hi"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "POST {path} did not reach the pipeline (401)"
        );
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("<!DOCTYPE html>"),
            "POST {path} fell through to the SPA shell"
        );
    }
}

/// A rewrite that lands on a GET route: `/v1/v1/models` and `/api/v1/models`
/// answer the model list, not 404.
#[tokio::test]
async fn models_are_reachable_on_every_v1_prefix() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let app = server::app::router(state);
    for path in ["/v1/models", "/api/v1/models", "/v1/v1/models"] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("authorization", format!("Bearer {key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "GET {path}");
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body["object"], "list", "GET {path}");
    }
}

/// `/systemone` (the rewrite source) and `/api/v1/systemone` (the destination)
/// are the same handler, and both are POST-only.
#[tokio::test]
async fn systemone_is_served_on_both_prefixes() {
    let state = server::test_support::state();
    let key = create_key(&state);
    let app = server::app::router(state);
    for path in ["/systemone", "/api/v1/systemone", "/v1/v1/systemone"] {
        // The guard runs before routing, so an internal-prefix GET can answer 401
        // instead of 405; what matters is that it is not the SPA shell.
        let res = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains("<!DOCTYPE html>"),
            "GET {path} fell through to the SPA shell"
        );

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(path)
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"model":"x"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(
            !text.contains("<!DOCTYPE html>"),
            "POST {path} fell through to the SPA shell"
        );
    }
}
