//! Emits the combos/keys route contracts as JSON for
//! `tests/compat/crud-crosscheck.mjs`. Uses the real router over an in-memory DB.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Map, Value};
use tower::ServiceExt;

use auth_core::PeerToken;
use db_sqlite::Database;
use identity::MachineIdStore;
use server::app;
use server::config::{BindConfig, RuntimeConfig};
use server::state::AppState;

fn state() -> Arc<AppState> {
    let db = Database::open_in_memory().expect("in-memory db");
    db_sqlite::migrate::migration_001_initial(&db).expect("schema");
    // requireLogin:false so the guard admits the probe caller.
    db.run(
        "INSERT INTO settings(id, data) VALUES(1, ?)",
        &[json!(db_core::stringify_json(Some(
            &json!({"requireLogin": false})
        )))],
    )
    .expect("settings");
    let cfg = RuntimeConfig {
        app_version: "0.0.0-test".into(),
        bind: BindConfig::resolve(None, None).unwrap(),
        data_dir: ":memory:".into(),
        jwt_secret: "test".into(),
        initial_password: "123456".into(),
        force_secure_cookie: false,
        trust_proxy: false,
        debug: false,
    };
    let dir = std::env::temp_dir().join("9r-crud-example");
    Arc::new(AppState::new(
        Arc::new(db),
        PeerToken::from_env_value("t"),
        cfg,
        MachineIdStore::new(dir),
    ))
}

fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt")
        .block_on(f)
}

fn call(router: axum::Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    block_on(async move {
        let mut builder = Request::builder().method(method).uri(uri);
        if body.is_some() {
            builder = builder.header("content-type", "application/json");
        }
        let req = builder
            .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    })
}

fn combo_row(kind: &str, status: StatusCode, body: Value, input: Value) -> Value {
    json!({"kind": kind, "status": status.as_u16(), "body": body, "input": input})
}

fn main() {
    let mut combos = Vec::new();
    {
        let r = app::router(state());
        for input in [
            json!({}),
            json!({"name": "a/b"}),
            json!({"name": "main", "models": ["a/b"]}),
            json!({"name": "main-validentry"}),
        ] {
            let (st, body) = call(r.clone(), "POST", "/api/combos", Some(input.clone()));
            let kind = if body.get("error").is_some() {
                "create"
            } else {
                "created"
            };
            combos.push(combo_row(kind, st, body, input));
        }
        // Duplicate.
        let (st, body) = call(
            r.clone(),
            "POST",
            "/api/combos",
            Some(json!({"name":"main"})),
        );
        combos.push(combo_row("create", st, body, json!({"name":"main"})));
        // Missing.
        let (st, body) = call(r.clone(), "GET", "/api/combos/nope", None);
        combos.push(combo_row("not-found", st, body, Value::Null));
        // Delete a real one.
        let (_, created) = call(
            r.clone(),
            "POST",
            "/api/combos",
            Some(json!({"name":"todelete"})),
        );
        let id = created
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let (st, body) = call(r.clone(), "DELETE", &format!("/api/combos/{id}"), None);
        combos.push(combo_row("deleted", st, body, Value::Null));
    }

    let mut keys = Vec::new();
    {
        let r = app::router(state());
        for input in [json!({}), json!({"name":"main"})] {
            let (st, body) = call(r.clone(), "POST", "/api/keys", Some(input.clone()));
            keys.push(
                json!({"kind":"create-validation","status":st.as_u16(),"body":body,"input":input}),
            );
        }
        let (st, body) = call(r.clone(), "GET", "/api/keys/nope", None);
        keys.push(json!({"kind":"not-found","status":st.as_u16(),"body":body}));

        let (_, made) = call(r.clone(), "POST", "/api/keys", Some(json!({"name":"upd"})));
        let id = made
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let (st, body) = call(
            r.clone(),
            "PUT",
            &format!("/api/keys/{id}"),
            Some(json!({"access": {"restricted": "yes"}})),
        );
        keys.push(json!({"kind":"access-invalid","status":st.as_u16(),"body":body}));
        let (st, body) = call(r.clone(), "DELETE", &format!("/api/keys/{id}"), None);
        keys.push(json!({"kind":"deleted","status":st.as_u16(),"body":body}));
    }

    let mut out = Map::new();
    out.insert("combos".into(), json!({"rows": combos}));
    out.insert("keys".into(), json!({"rows": keys}));
    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
