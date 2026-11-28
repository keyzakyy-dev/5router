//! `/api/providers/web-login` end to end, with the upstream probe pointed at a
//! loopback mock.
//!
//! No browser and no account: `POST` is only checked for the config gate it
//! applies before it ever spawns Chromium, and the save path is driven from a
//! session this test plants in the manager. That keeps the interactive half
//! (`services::web_login`) covered by its own unit tests and this file focused
//! on the **wire**: what the probe sends, what the reply says, and which row the
//! connection write lands on.
//!
//! Run with `cargo test -p server --features test-hooks`.

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

/// What the mock upstream saw: (path, headers of interest).
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, Value)>>>);

async fn record(
    State((seen, reply)): State<(Seen, Arc<dyn Fn() -> Response + Send + Sync>)>,
    request: Request<Body>,
) -> Response {
    let path = request.uri().path().to_string();
    let mut headers = serde_json::Map::new();
    for name in ["cookie", "authorization", "x-client-platform"] {
        if let Some(value) = request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
        {
            headers.insert(name.to_string(), json!(value));
        }
    }
    seen.0.lock().unwrap().push((path, Value::Object(headers)));
    reply()
}

/// A mock at `GET /<path>`; returns its base URL and the recorder.
async fn mock(
    path: &'static str,
    reply: impl Fn() -> Response + Send + Sync + 'static,
) -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new().route(
        path,
        get(record).with_state((seen.clone(), Arc::new(reply))),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

fn ok_json(body: Value) -> impl Fn() -> Response + Send + Sync + 'static {
    move || axum::Json(body.clone()).into_response()
}

/// Plant a finished, unsaved capture for `provider`.
fn plant_success(state: &Arc<server::state::AppState>, provider: &str, credential: &str) {
    use server::services::web_login::{LoginSession, LoginStatus};
    state.web_logins.plant(LoginSession {
        provider_id: provider.into(),
        profile: "default".into(),
        status: LoginStatus::Success,
        started_at_ms: 1_700_000_000_000,
        credential: Some(credential.into()),
        error: None,
        saved_connection_id: None,
        account_email: None,
        cancelled: false,
    });
}

/// A request from a loopback peer — what the guard sees for a local dashboard.
fn local(method: &str, uri: &str, body: Option<Body>) -> Request<Body> {
    let mut builder =
        Request::builder()
            .method(method)
            .uri(uri)
            .extension(axum::extract::ConnectInfo::<SocketAddr>(
                "127.0.0.1:5000".parse().unwrap(),
            ));
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    builder.body(body.unwrap_or_else(Body::empty)).unwrap()
}

fn get_status_request(provider: &str) -> Request<Body> {
    local(
        "GET",
        &format!("/api/providers/web-login?provider={provider}"),
        None,
    )
}

/// `requireLogin: false` mirrors the other route tests: the guard's own auth is
/// not what these pin, the web-login contract is.
fn open_state() -> Arc<server::state::AppState> {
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
    state
}

#[tokio::test]
async fn a_successful_deepseek_login_writes_the_connection_and_names_it_by_email() {
    let _serial = serial().await;
    let (base, seen) = mock(
        "/api/v0/users/current",
        ok_json(json!({
            "code": 0,
            "data": {"biz_data": {"token": "t", "email": "a@b.c"}},
        })),
    )
    .await;
    let _hook =
        server::test_hooks::chat_host_override([("https://chat.deepseek.com".to_string(), base)]);

    let state = open_state();
    // The capture already unwrapped `{"value": …}`; the manager stores the bare
    // token, exactly as `session.credential = val` does in the source.
    plant_success(&state, "deepseek-web", "tok-1");

    let response = server::app::router(state.clone())
        .oneshot(get_status_request("deepseek-web"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = json_body(response).await;
    assert_eq!(body["status"], "success");
    assert_eq!(body["email"], "a@b.c");
    assert!(body["connectionId"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
    // The secret never leaves the process; only a 10-char head is previewed.
    assert_eq!(body["credentialPreview"], "tok-1…");

    // The probe unwrapped the JSON object and sent the bare token.
    let seen = seen.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "/api/v0/users/current");
    assert_eq!(seen[0].1["authorization"], "Bearer tok-1");

    // The row landed with the harvested credential and the source's fields.
    let rows = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("deepseek-web"),
            is_active: None,
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "a@b.c");
    assert_eq!(rows[0]["authType"], "cookie");
    assert_eq!(rows[0]["apiKey"], "tok-1");
    assert_eq!(rows[0]["testStatus"], "active");
    assert_eq!(rows[0]["providerSpecificData"]["authMethod"], "web-login");
    assert_eq!(
        rows[0]["providerSpecificData"]["tokenSource"],
        "localStorage"
    );

    // A second poll does not write a second row.
    let again = server::app::router(state.clone())
        .oneshot(get_status_request("deepseek-web"))
        .await
        .unwrap();
    assert_eq!(json_body(again).await["connectionId"], body["connectionId"]);
    assert_eq!(
        db_repos::connections::get_provider_connections(
            &state.db,
            &db_repos::connections::ConnFilter {
                provider: Some("deepseek-web"),
                is_active: None,
            },
        )
        .unwrap()
        .len(),
        1
    );
}

#[tokio::test]
async fn an_invalid_verdict_turns_the_capture_into_an_error_and_writes_nothing() {
    let _serial = serial().await;
    let (base, _seen) = mock("/api/auth/session", || {
        (
            StatusCode::UNAUTHORIZED,
            axum::Json(json!({"error": "nope"})),
        )
            .into_response()
    })
    .await;
    let _hook = server::test_hooks::chat_host_override([("https://chatgpt.com".to_string(), base)]);

    let state = open_state();
    plant_success(
        &state,
        "chatgpt-web",
        "__Secure-next-auth.session-token=abc",
    );

    let response = server::app::router(state.clone())
        .oneshot(get_status_request("chatgpt-web"))
        .await
        .unwrap();
    let body = json_body(response).await;
    assert_eq!(body["status"], "error");
    assert_eq!(body["error"], "Session cookie is invalid or expired");
    assert_eq!(body["connectionId"], Value::Null);
    assert!(db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("chatgpt-web"),
            is_active: None,
        },
    )
    .unwrap()
    .is_empty());
}

#[tokio::test]
async fn an_unreachable_probe_still_saves_the_capture() {
    let _serial = serial().await;
    // Nothing is listening there: the probe is `unknown`, never `invalid`.
    let _hook = server::test_hooks::chat_host_override([(
        "https://muse.ai".to_string(),
        "http://127.0.0.1:1".to_string(),
    )]);

    let state = open_state();
    plant_success(&state, "muse-web", "hatch_sess=s1; other=2");

    let response = server::app::router(state.clone())
        .oneshot(get_status_request("muse-web"))
        .await
        .unwrap();
    let body = json_body(response).await;
    assert_eq!(body["status"], "success");
    // No email could be read, so the row is named after the provider.
    assert_eq!(body["email"], "");
    let rows = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("muse-web"),
            is_active: None,
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "Muse Web");
}

#[tokio::test]
async fn a_second_login_for_the_same_email_updates_the_row_in_place() {
    let _serial = serial().await;
    let (base, _seen) = mock(
        "/api/auth/session",
        ok_json(json!({"user": {"email": "same@x.y"}})),
    )
    .await;
    let _hook = server::test_hooks::chat_host_override([("https://chatgpt.com".to_string(), base)]);

    let state = open_state();
    plant_success(
        &state,
        "chatgpt-web",
        "__Secure-next-auth.session-token=first",
    );
    let first = json_body(
        server::app::router(state.clone())
            .oneshot(get_status_request("chatgpt-web"))
            .await
            .unwrap(),
    )
    .await;

    plant_success(
        &state,
        "chatgpt-web",
        "__Secure-next-auth.session-token=second",
    );
    let second = json_body(
        server::app::router(state.clone())
            .oneshot(get_status_request("chatgpt-web"))
            .await
            .unwrap(),
    )
    .await;

    assert_eq!(first["connectionId"], second["connectionId"]);
    let rows = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some("chatgpt-web"),
            is_active: None,
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["apiKey"], "__Secure-next-auth.session-token=second");
}

#[tokio::test]
async fn an_unsupported_provider_is_refused_before_any_browser_starts() {
    let _serial = serial().await;
    let state = open_state();
    let response = server::app::router(state.clone())
        .oneshot(local(
            "POST",
            "/api/providers/web-login",
            Some(Body::from(json!({"provider": "openai"}).to_string())),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = json_body(response).await;
    assert_eq!(body["error"], "Web login not supported for \"openai\"");
}

#[tokio::test]
async fn an_unknown_provider_has_no_session_and_an_empty_cancel() {
    let _serial = serial().await;
    let state = open_state();

    let listing = server::app::router(state.clone())
        .oneshot(local("GET", "/api/providers/web-login", None))
        .await
        .unwrap();
    let body = json_body(listing).await;
    assert_eq!(body["providers"].as_array().map(Vec::len), Some(6));

    let missing = server::app::router(state.clone())
        .oneshot(get_status_request("grok-web"))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    let cancel = server::app::router(state.clone())
        .oneshot(local(
            "DELETE",
            "/api/providers/web-login?provider=grok-web",
            None,
        ))
        .await
        .unwrap();
    assert_eq!(json_body(cancel).await["cancelled"], false);
}

#[tokio::test]
async fn a_cancel_without_a_provider_is_a_bad_request() {
    let _serial = serial().await;
    let response = server::app::router(open_state())
        .oneshot(local("DELETE", "/api/providers/web-login", None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

async fn json_body(response: Response) -> Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

/// The probe override is process-wide, so these tests run one at a time.
///
/// A tokio mutex, not a std one: the guard is held across every `await` in each
/// test.
async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}
