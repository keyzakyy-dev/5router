//! End-to-end tests for the OpenCode Free (`opencode` / `oc`) routing path:
//! noAuth synthetic credentials, `/inference/v1/{chat/completions,responses,messages}`
//! endpoint routing, v2 session headers, and the fingerprint body pass.
//!
//! Run with `cargo test -p server --features test-hooks --test opencode_route`.

#![cfg(feature = "test-hooks")]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Clone, Debug)]
struct Recorded {
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<Recorded>>>);

async fn record(
    Path(tail): Path<String>,
    State(seen): State<Seen>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let mut header_map = HashMap::new();
    for (k, v) in &headers {
        if let Ok(text) = v.to_str() {
            header_map.insert(k.as_str().to_ascii_lowercase(), text.to_string());
        }
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = format!("/inference/v1/{tail}");
    seen.0.lock().unwrap().push(Recorded {
        path: path.clone(),
        headers: header_map,
        body: parsed,
    });

    if path.ends_with("/responses") {
        let sse = [
            json!({"type": "response.created", "response": {"id": "resp_1", "created_at": 1}}),
            json!({"type": "response.output_item.done", "output_index": 0,
                   "item": {"type": "message", "role": "assistant",
                            "content": [{"type": "output_text", "text": "ok"}]}}),
            json!({"type": "response.completed", "response": {
                "usage": {"input_tokens": 2, "output_tokens": 1, "total_tokens": 3}}}),
        ]
        .iter()
        .map(|d| format!("event: {}\ndata: {d}\n\n", d["type"].as_str().unwrap()))
        .collect::<String>();
        return ([("content-type", "text/event-stream")], sse).into_response();
    }

    if path.ends_with("/messages") {
        let sse = [
            ("message_start", json!({"type": "message_start", "message": {"id": "msg_1", "model": "union-alpha", "role": "assistant", "usage": {"input_tokens": 2, "output_tokens": 0}}})),
            ("content_block_start", json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}})),
            ("content_block_delta", json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "ok"}})),
            ("content_block_stop", json!({"type": "content_block_stop", "index": 0})),
            ("message_delta", json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 1}})),
            ("message_stop", json!({"type": "message_stop"})),
        ]
        .iter()
        .map(|(ev, d)| format!("event: {ev}\ndata: {d}\n\n"))
        .collect::<String>();
        return ([("content-type", "text/event-stream")], sse).into_response();
    }

    let sse = [
        json!({"id": "chat_1", "object": "chat.completion.chunk", "created": 1, "model": "big-pickle",
               "choices": [{"index": 0, "delta": {"role": "assistant", "content": "ok"}, "finish_reason": null}]}),
        json!({"id": "chat_1", "object": "chat.completion.chunk", "created": 1, "model": "big-pickle",
               "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
               "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}}),
    ]
    .iter()
    .map(|d| format!("data: {d}\n\n"))
    .collect::<String>();
    (
        [("content-type", "text/event-stream")],
        format!("{sse}data: [DONE]\n\n"),
    )
        .into_response()
}

async fn mock_opencode() -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new().route(
        "/inference/v1/{*tail}",
        post(record).with_state(seen.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen)
}

async fn post_chat(
    state: Arc<server::state::AppState>,
    key: &str,
    body: Value,
) -> (StatusCode, String) {
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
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

fn state_no_connections(key: &mut Option<String>) -> Arc<server::state::AppState> {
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
    state
}

fn assert_common_headers(h: &HashMap<String, String>) {
    assert_eq!(
        h.get("authorization").map(String::as_str),
        Some("Bearer public")
    );
    assert_eq!(
        h.get("user-agent").map(String::as_str),
        Some("opencode/latest/2.0.26/cli")
    );
    assert_eq!(h.get("x-opencode-client").map(String::as_str), Some("cli"));
    assert_eq!(
        h.get("x-opencode-project").map(String::as_str),
        Some("global")
    );
    let ses = h.get("x-opencode-session").expect("x-opencode-session");
    assert!(
        executor_core::opencode::is_opencode_session_id(ses),
        "bad session: {ses}"
    );
    assert_eq!(h.get("x-opencode-session-id"), Some(ses));
    assert_eq!(h.get("x-session-affinity"), Some(ses));
    assert_eq!(h.get("x-session-id"), Some(ses));
}

#[tokio::test]
async fn opencode_free_routes_all_three_lanes_with_no_db_connection() {
    let (url, seen) = mock_opencode().await;
    let _hook = server::test_hooks::chat_host_override([("https://opencode.ai".to_string(), url)]);

    let mut key = None;
    let state = state_no_connections(&mut key);
    let key = key.unwrap();

    // 1) Chat Completions lane (noAuth, stream: false as /api/models/test sends)
    let (status, text) = post_chat(
        state.clone(),
        &key,
        json!({
            "model": "oc/big-pickle",
            "max_tokens": 1024,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let out: Value = serde_json::from_str(&text).expect("JSON completion");
    assert_eq!(out["choices"][0]["message"]["content"], json!("ok"));

    // 2) Responses lane (`muse-spark-1.3-contributor-free`)
    let (status, text) = post_chat(
        state.clone(),
        &key,
        json!({
            "model": "oc/muse-spark-1.3-contributor-free",
            "max_tokens": 1024,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");

    // 3) Messages lane (`union-alpha`)
    let (status, text) = post_chat(
        state,
        &key,
        json!({
            "model": "oc/union-alpha",
            "max_tokens": 1024,
            "stream": false,
            "messages": [{"role": "user", "content": "hi"}],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");

    let reqs = seen.0.lock().unwrap();
    assert_eq!(reqs.len(), 3, "expected 3 upstream hits");

    // Chat lane checks
    assert_eq!(reqs[0].path, "/inference/v1/chat/completions");
    assert_common_headers(&reqs[0].headers);
    assert!(!reqs[0].headers.contains_key("anthropic-version"));
    assert_eq!(reqs[0].body["stream"], json!(true));
    assert!(reqs[0].body.get("_toolNameMap").is_none());
    let chat_tools: Vec<&str> = reqs[0].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
        .collect();
    assert!(chat_tools.contains(&"read") && chat_tools.contains(&"shell"));

    // Responses lane checks
    assert_eq!(reqs[1].path, "/inference/v1/responses");
    assert_common_headers(&reqs[1].headers);
    assert_eq!(reqs[1].body["stream"], json!(true));
    assert_eq!(reqs[1].body["store"], json!(false));
    assert!(reqs[1].body["instructions"]
        .as_str()
        .is_some_and(|s| s.contains(opencode_fingerprint_core::ENV_TAG)));
    let resp_tools: Vec<&str> = reqs[1].body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    assert!(resp_tools.contains(&"read") && resp_tools.contains(&"shell"));

    // Messages lane checks
    assert_eq!(reqs[2].path, "/inference/v1/messages");
    assert_common_headers(&reqs[2].headers);
    assert!(reqs[2].headers.contains_key("anthropic-version"));
    assert_eq!(reqs[2].body["stream"], json!(true));
}
