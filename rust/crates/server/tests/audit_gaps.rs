//! Contract tests for the gaps the closure audit found (ADR-146).
//!
//! Each test names the source behaviour it pins, so a later "fix" that drifts
//! from `src/` fails here rather than in production.
//!
//! Run with `cargo test -p server --features test-hooks` — `server::test_support` is
//! behind that feature.

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

/// A router whose settings row says `requireLogin: false`, with one dashboard
/// key, so the guard admits the caller and the route's own contract is under
/// test.
fn open_state() -> (Arc<server::state::AppState>, String) {
    let state = server::test_support::state();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(
                &json!({"requireLogin": false})
            )))],
        )
        .unwrap();
    let key = db_repos::api_keys::create_api_key(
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
        .to_string();
    (state, key)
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

// ------------------------------------------------------------- mask_key

#[test]
fn mask_key_matches_the_cli_source() {
    // `cli/src/cli/commands/connect.js` maskKey.
    assert_eq!(server::cli::mask_key("sk-1234567890abcd"), "sk-123…abcd");
    assert_eq!(server::cli::mask_key("12345678901"), "****");
    assert_eq!(server::cli::mask_key("123456789012"), "123456…9012");
    assert_eq!(server::cli::mask_key(""), "****");
}

// ------------------------------------------------------- web-login verbs

#[tokio::test]
async fn web_login_get_lists_providers_and_profiles() {
    let (state, key) = open_state();
    let (status, body) = call(state, "GET", "/api/providers/web-login", &key, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let providers = body["providers"].as_array().expect("providers");
    // The six entries of `WEB_LOGIN_CONFIGS`, in source order.
    assert_eq!(providers.len(), 6, "{body}");
    assert_eq!(providers[0], "grok-web");
    assert_eq!(providers[5], "uc-web");
    // No profile directory on a fresh data dir.
    assert_eq!(body["profiles"], json!([]));
}

#[tokio::test]
async fn web_login_status_for_a_provider_without_a_session_is_404() {
    let (state, key) = open_state();
    let (status, body) = call(
        state,
        "GET",
        "/api/providers/web-login?provider=grok-web",
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "No login session for this provider");
}

#[tokio::test]
async fn web_login_delete_without_a_provider_is_400() {
    let (state, key) = open_state();
    let (status, body) = call(state, "DELETE", "/api/providers/web-login", &key, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "provider is required");
}

#[tokio::test]
async fn web_login_delete_reports_nothing_cancelled() {
    let (state, key) = open_state();
    let (status, body) = call(
        state,
        "DELETE",
        "/api/providers/web-login?provider=grok-web",
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cancelled"], false);
}

// ------------------------------------------------------- cursor import GET

#[tokio::test]
async fn cursor_import_get_matches_the_source_instructions() {
    let (state, key) = open_state();
    let (status, body) = call(state, "GET", "/api/oauth/cursor/import", &key, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider"], "cursor");
    assert_eq!(body["method"], "import_token");
    assert_eq!(
        body["instructions"]["title"],
        "How to get your Cursor token"
    );
    let fields = body["requiredFields"].as_array().expect("fields");
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0]["name"], "accessToken");
    assert_eq!(fields[0]["type"], "textarea");
    assert_eq!(fields[1]["name"], "machineId");
    assert_eq!(fields[1]["type"], "text");
    // The Linux path the source prints.
    let steps = body["instructions"]["steps"].as_array().expect("steps");
    assert!(steps.iter().any(|s| s
        .as_str()
        .unwrap_or("")
        .contains("~/.config/Cursor/User/globalStorage/state.vscdb")));
}

// ------------------------------------------------- console log buffer

#[tokio::test]
async fn console_logs_get_reports_success_and_streams_are_real() {
    let (state, key) = open_state();
    // Seed the buffer the logger writes into.
    server::services::console_logs::record("log", "hello from the server");
    let (status, body) = call(
        state.clone(),
        "GET",
        "/api/translator/console-logs",
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    let logs = body["logs"].as_array().expect("logs");
    assert!(
        logs.iter()
            .any(|l| l.as_str() == Some("log hello from the server")),
        "{body}"
    );

    // DELETE clears it.
    let (status, body) = call(
        state.clone(),
        "DELETE",
        "/api/translator/console-logs",
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["success"], true);
    let (_, body) = call(state, "GET", "/api/translator/console-logs", &key, None).await;
    assert_eq!(body["logs"], json!([]));
}

// ---------------------------------------------------- provider test contract

#[tokio::test]
async fn testing_a_missing_connection_is_a_404() {
    let (state, key) = open_state();
    let (status, body) = call(state, "POST", "/api/providers/nope/test", &key, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "Connection not found");
}

#[tokio::test]
async fn testing_a_provider_without_a_validate_url_is_an_explicit_failure() {
    let (state, key) = open_state();
    // `sdwebui` has no `validateUrl` in the registry.
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({"provider": "sdwebui", "name": "x", "isActive": true, "apiKey": "k"}),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().unwrap();
    let (status, body) = call(
        state,
        "POST",
        &format!("/api/providers/{id}/test"),
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Exactly the source's shape — and never a fake success or `skipped`.
    assert_eq!(body["valid"], false, "{body}");
    assert_eq!(body["error"], "Provider test not supported");
    assert_eq!(body["refreshed"], false);
    assert!(
        body.get("ok").is_none(),
        "the `ok` shape is not the source's"
    );
    assert!(body.get("skipped").is_none());
}

// -------------------------------------------------------------- mitm verbs

#[tokio::test]
async fn mitm_patch_validates_tool_and_action() {
    let (state, key) = open_state();
    let (status, body) = call(
        state.clone(),
        "PATCH",
        "/api/cli-tools/antigravity-mitm",
        &key,
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "tool and action required");

    let (status, body) = call(
        state,
        "PATCH",
        "/api/cli-tools/antigravity-mitm",
        &key,
        Some(json!({"tool": "cursor", "action": "nope", "sudoPassword": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        "action must be enable, disable, or trust-cert"
    );
}

#[tokio::test]
async fn mitm_delete_answers_the_stop_shape() {
    let (state, key) = open_state();
    let (status, body) = call(
        state,
        "DELETE",
        "/api/cli-tools/antigravity-mitm",
        &key,
        Some(json!({})),
    )
    .await;
    // On Linux the source requires sudoPassword; this build has no cached one.
    let expected = if cfg!(windows) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    assert_eq!(status, expected, "{body}");
}

// ------------------------------------------------------ tags CORS preflight

#[tokio::test]
async fn tags_answers_options_with_the_cors_set() {
    let (state, key) = open_state();
    let app = server::app::router(state);
    let res = app
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/api/tags")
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
        Some("*")
    );
    assert_eq!(
        res.headers()
            .get("access-control-allow-methods")
            .and_then(|v| v.to_str().ok()),
        Some("GET, OPTIONS")
    );
}

// ------------------------------------------------ codex reset credits guard

#[tokio::test]
async fn codex_reset_credits_rejects_a_non_codex_connection() {
    let (state, key) = open_state();
    let conn = db_repos::connections::create_provider_connection(
        &state.db,
        &json!({"provider": "claude", "name": "c", "authType": "oauth", "isActive": true}),
        "2026-01-01T00:00:00.000Z",
    )
    .expect("connection");
    let id = conn["id"].as_str().unwrap();
    let (status, body) = call(
        state,
        "GET",
        &format!("/api/usage/{id}/codex-reset-credits"),
        &key,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"],
        "Codex reset credits are only available for Codex connections."
    );
}
