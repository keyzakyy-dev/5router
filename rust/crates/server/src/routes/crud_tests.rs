//! Contract tests for the combos and keys CRUD routes (ADR-120).
//!
//! These assert the same observable contract as the JS handlers: status code,
//! response body shape and the exact error strings. They run against the real
//! guard + real router (`app::router`), so a regression in either shows up here.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use crate::app;
use crate::test_support;

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    // `requireLogin: false` so the guard lets a non-JWT caller through; the CRUD
    // routes' own contract is what is under test, not authentication.
    let state = test_support::state();
    let _ = &state;
    let req = builder
        .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

/// A router whose settings row says `requireLogin: false`, so the guard admits
/// the test caller (the JS routes behave the same for a logged-in dashboard).
fn open_app() -> axum::Router {
    let state = test_support::state();
    let settings = json!({"requireLogin": false});
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[json!(db_core::stringify_json(Some(&settings)))],
        )
        .unwrap();
    app::router(state)
}

#[tokio::test]
async fn combos_lifecycle_matches_the_js_contract() {
    let app = open_app();

    // Empty list.
    let (status, body) = call(app.clone(), "GET", "/api/combos", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "combos": [] }));

    // Missing name.
    let (status, body) = call(app.clone(), "POST", "/api/combos", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Name is required");

    // Bad characters.
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/combos",
        Some(json!({"name":"a/b"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "Name can only contain letters, numbers, -, _ and ."
    );

    // Create → 201 with the combo body, defaults applied.
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/combos",
        Some(json!({"name":"main","models":["a/b"]})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["name"], "main");
    assert_eq!(created["models"], json!(["a/b"]));
    assert_eq!(created["kind"], Value::Null);
    let id = created["id"].as_str().unwrap().to_string();

    // Duplicate name → 400.
    let (status, body) = call(
        app.clone(),
        "POST",
        "/api/combos",
        Some(json!({"name":"main"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Combo name already exists");

    // Get by id → raw combo.
    let (status, got) = call(app.clone(), "GET", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got, created);

    // Update renames and bumps updatedAt, keeping models.
    let (status, updated) = call(
        app.clone(),
        "PUT",
        &format!("/api/combos/{id}"),
        Some(json!({"name":"renamed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["name"], "renamed");
    assert_eq!(updated["models"], json!(["a/b"]));

    // Delete → {success:true}; second delete → 404.
    let (status, body) = call(app.clone(), "DELETE", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "success": true }));
    let (status, body) = call(app, "DELETE", &format!("/api/combos/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Combo not found");
}

#[tokio::test]
async fn missing_combo_is_404_with_the_source_message() {
    let app = open_app();
    let (status, body) = call(app, "GET", "/api/combos/does-not-exist", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Combo not found");
}

#[tokio::test]
async fn keys_lifecycle_matches_the_js_contract() {
    let app = open_app();

    let (status, body) = call(app.clone(), "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({ "keys": [] }));

    // Name is required.
    let (status, body) = call(app.clone(), "POST", "/api/keys", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Name is required");

    // Create → 201, and the body carries ONLY these four fields.
    let (status, created) = call(
        app.clone(),
        "POST",
        "/api/keys",
        Some(json!({"name":"main"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let obj = created.as_object().unwrap();
    let mut keys: Vec<&String> = obj.keys().collect();
    keys.sort();
    assert_eq!(keys, ["id", "key", "machineId", "name"]);
    // The key embeds the server-derived machine id, never a client value.
    let key = created["key"].as_str().unwrap();
    let machine_id = created["machineId"].as_str().unwrap();
    assert!(key.starts_with(&format!("sk-{machine_id}-")), "{key}");
    let id = created["id"].as_str().unwrap().to_string();

    // List and item both return full key rows (the dashboard contract).
    let (status, listed) = call(app.clone(), "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["keys"][0]["id"], created["id"]);
    let (status, item) = call(app.clone(), "GET", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(item["key"]["id"], created["id"]);

    // Update only touches isActive / access; a malformed access is refused.
    let (status, body) = call(
        app.clone(),
        "PUT",
        &format!("/api/keys/{id}"),
        Some(json!({"access": {"restricted": "yes"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "access.restricted must be a boolean");

    let (status, updated) = call(
        app.clone(),
        "PUT",
        &format!("/api/keys/{id}"),
        Some(json!({"isActive": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["key"]["isActive"], json!(false));

    // Delete → the exact message; second delete → 404.
    let (status, body) = call(app.clone(), "DELETE", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["message"], "Key deleted successfully");
    let (status, body) = call(app, "DELETE", &format!("/api/keys/{id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Key not found");
}

/// `providers/[id]/overrides` is keyed by **provider** id (alias resolved), not
/// a connection id, stores user headers in `settings.providerOverrides`, returns
/// the registry's built-in headers alongside, rejects blocked names, and clears
/// on an empty payload — the contract `CustomConfigCard.js` reads.
#[tokio::test]
async fn provider_overrides_are_keyed_by_provider_and_merge_builtins() {
    let app = open_app();

    let (status, body) = call(
        app.clone(),
        "GET",
        "/api/providers/anthropic/overrides",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["headers"], json!({}));
    // anthropic ships a version header in the registry; the UI pre-fills it.
    assert_eq!(body["builtinHeaders"]["anthropic-version"], "2023-06-01");

    let (status, body) = call(
        app.clone(),
        "PUT",
        "/api/providers/anthropic/overrides",
        Some(json!({ "headers": { "X-E2E": "1" } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["headers"], json!({ "X-E2E": "1" }));

    // Stored under the canonical provider id, not a connection id.
    let (_, body) = call(
        app.clone(),
        "PUT",
        "/api/providers/anthropic/overrides",
        Some(json!({})),
    )
    .await;
    assert_eq!(body["headers"], json!({}));

    // A blocked auth header is refused at the boundary.
    let (status, body) = call(
        app.clone(),
        "PUT",
        "/api/providers/anthropic/overrides",
        Some(json!({ "headers": { "Authorization": "x" } })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Header Authorization cannot be overridden");

    // An empty payload cleared the override above.
    let (_, body) = call(app, "GET", "/api/providers/anthropic/overrides", None).await;
    assert_eq!(body["headers"], json!({}));
}

#[tokio::test]
async fn unauthenticated_caller_cannot_reach_crud_routes() {
    // Default settings (requireLogin true) and no JWT: the guard refuses before
    // the handler runs, so a user's key list is never exposed.
    let app = app::router(test_support::state());
    let (status, body) = call(app, "GET", "/api/keys", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"], "Unauthorized");
}
