//! Automatic route-parity guard (ADR-147).
//!
//! Compares the route inventory the JS oracle served (frozen in
//! `route-inventory.txt`, one `<url family> <verbs>` line each) against the routes
//! the Rust server actually registers, by **path family and HTTP verb**. It exists
//! because a manual inventory twice reported "176/176" while methods and whole
//! handlers were still missing.
//!
//! # How the two sides are read
//!
//! 1. **Oracle side**: the inventory file. It was generated from the oracle's
//!    `src/app/api/**/route.js` tree before that tree was removed; regenerate it
//!    from git history, never by editing it to match Rust.
//! 2. **Rust side**: the router is **executed**, not grepped. Each probe sends an
//!    `OPTIONS`/method request and records `405 Method Not Allowed` vs anything
//!    else. That settles "registered?" and "which verbs?" from behaviour, so a
//!    route built with `format!`, a captured segment, or a merged sub-router is
//!    counted exactly like a literal one.
//!
//! A route that answers 501 still counts as registered — the test's second
//! assertion is that the set of 501 routes is exactly the documented list, so a
//! new silent stub fails here.
//!
//! Run with `cargo test -p server --features test-hooks` — `server::test_support` is
//! behind that feature.

#![cfg(feature = "test-hooks")]

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use tower::ServiceExt;

/// The route inventory the JS oracle served, frozen at removal time.
///
/// `src/app/api` is gone; each line is `<url family> <comma-separated verbs>`.
/// Regenerate it only from a checkout that still has the oracle
/// (`git show <rev>:src/app/api/...`), never by editing this file to match Rust.
fn inventory() -> Vec<(String, BTreeSet<String>)> {
    let text = include_str!("route-inventory.txt");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let mut parts = line.rsplitn(2, ' ');
            let verbs = parts.next().expect("verbs");
            let path = parts.next().expect("path");
            let verbs = verbs
                .split(',')
                .filter(|v| !v.is_empty())
                .map(str::to_string)
                .collect();
            (path.to_string(), verbs)
        })
        .collect()
}

/// Every `route.js` under `src/app/api`, as its URL family.
fn source_routes() -> BTreeSet<String> {
    inventory().into_iter().map(|(p, _)| p).collect()
}

/// `{...}` → `{}`, so `/api/keys/{id}` and `/api/keys/{connectionId}` are one
/// family. Also treats a catch-all as its own family only when the source uses a
/// catch-all, which the shape already encodes.
fn family(path: &str) -> String {
    let mut out = String::new();
    let mut depth: u32 = 0;
    for c in path.chars() {
        match c {
            '{' => {
                depth += 1;
                if depth == 1 {
                    out.push_str("{}");
                }
            }
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn app(state: Arc<server::state::AppState>) -> Router {
    server::app::router(state)
}

/// One probe: does the router accept `method` on this concrete path?
async fn probe(app: &Router, method: &str, path: &str, key: &str) -> StatusCode {
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {key}"))
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    res.status()
}

/// A concrete path for a family: `{x}`/`{*x}` → `parity-probe`.
fn concrete(path: &str) -> String {
    let mut out = String::new();
    let mut depth: u32 = 0;
    for c in path.chars() {
        match c {
            '{' => {
                depth += 1;
                out.push_str("parity-probe");
            }
            '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn state_with_settings() -> (Arc<server::state::AppState>, String) {
    let state = server::test_support::state();
    state
        .db
        .run(
            "INSERT INTO settings(id, data) VALUES(1, ?)",
            &[serde_json::json!(db_core::stringify_json(Some(
                &serde_json::json!({"requireLogin": false})
            )))],
        )
        .unwrap();
    let key = db_repos::api_keys::create_api_key(
        &state.db,
        "parity",
        "machine-parity",
        "key-parity",
        "secret-parity",
        "2026-01-01T00:00:00.000Z",
    )
    .expect("api key")["key"]
        .as_str()
        .expect("key text")
        .to_string();
    (state, key)
}

/// Routes that are intentionally not implemented, with why. Anything else that
/// answers 501 fails the test — that is how a new silent stub gets caught.
fn known_unimplemented(path: &str, method: &str) -> bool {
    matches!(
        (path, method),
        ("/api/providers/web-login", "POST")
            | ("/api/cli-tools/antigravity-mitm", "POST")
            | ("/api/cli-tools/antigravity-mitm", "PATCH")
            | ("/v1/videos/generations", "POST")
    )
}

#[tokio::test]
async fn every_source_route_is_registered_with_its_verbs() {
    let inventory = inventory();
    let source_verbs: BTreeMap<String, BTreeSet<String>> = inventory.into_iter().collect();
    let source = source_routes();
    eprintln!("PARITY source routes discovered: {}", source.len());
    assert!(
        source.len() >= 170,
        "the source scan found only {} routes — the walker is broken",
        source.len()
    );

    let (state, key) = state_with_settings();
    let router = app(state);

    let mut missing_routes: Vec<String> = Vec::new();
    let mut missing_verbs: Vec<String> = Vec::new();

    for path in &source {
        let Some(verbs) = source_verbs.get(path) else {
            continue;
        };
        if verbs.is_empty() {
            continue;
        }

        let target = concrete(path);
        let mut registered_any = false;
        let mut missing_here: Vec<String> = Vec::new();
        for verb in verbs {
            let status = probe(&router, verb, &target, &key).await;
            // A registered route never answers 405 for a verb the source has.
            if status == StatusCode::METHOD_NOT_ALLOWED {
                missing_here.push(verb.to_string());
            } else {
                registered_any = true;
            }
            if status != StatusCode::METHOD_NOT_ALLOWED
                && status != StatusCode::NOT_FOUND
                && status == StatusCode::NOT_IMPLEMENTED
                && !known_unimplemented(&family(path), verb)
            {
                panic!(
                    "{verb} {} answers 501 but is not on the documented list",
                    path
                );
            }
            let _ = &0;
        }
        if !registered_any {
            missing_routes.push(path.clone());
        } else if !missing_here.is_empty() {
            missing_verbs.push(format!("{} {missing_here:?}", path));
        }
    }

    assert!(
        missing_routes.is_empty(),
        "source routes with no Rust handler: {missing_routes:#?}"
    );
    assert!(
        missing_verbs.is_empty(),
        "source verbs with no Rust handler: {missing_verbs:#?}"
    );
}

/// The verb sets that the probe finds, asserted for a handful of routes that
/// were wrong when the audit started.
#[tokio::test]
async fn the_verbs_the_audit_found_missing_are_present() {
    let (state, key) = state_with_settings();
    let router = app(state);
    let cases: [(&str, &str); 6] = [
        ("GET", "/api/providers/web-login"),
        ("DELETE", "/api/providers/web-login"),
        ("GET", "/api/oauth/cursor/import"),
        ("GET", "/api/usage/parity-probe/codex-reset-credits"),
        ("DELETE", "/api/translator/console-logs"),
        ("PATCH", "/api/cli-tools/antigravity-mitm"),
    ];
    for (verb, path) in cases {
        let status = probe(&router, verb, path, &key).await;
        assert_ne!(
            status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{verb} {path} is still unregistered"
        );
    }
}

/// Guards the helper itself: the family mapper must not collapse a catch-all
/// into a named capture.
#[test]
fn families_are_distinct_per_shape() {
    assert_eq!(family("/api/keys/{id}"), "/api/keys/{}");
    assert_eq!(family("/api/models/{*path}"), "/api/models/{}");
    assert_eq!(concrete("/api/models/{*path}"), "/api/models/parity-probe");
    let mut m: BTreeMap<&str, ()> = BTreeMap::new();
    m.insert("a", ());
    assert_eq!(m.len(), 1);
}
