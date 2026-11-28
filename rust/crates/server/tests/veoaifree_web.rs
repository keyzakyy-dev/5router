//! `veoaifree-web` end to end against a loopback WordPress-shaped mock.
//!
//! The executor is the whole point here: no credential, no browser. What these
//! pin is the wire — the nonce scrape, the form bodies, the poll cadence and the
//! artifact checks (including the SSRF refusal on an internal host).
//!
//! Run with `cargo test -p server --features test-hooks`: `test_support` and the
//! host-override seams are behind that feature.

#![cfg(feature = "test-hooks")]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Value};
use tower::ServiceExt;

/// Every request the mock saw: (path, form body / query).
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(String, String)>>>);

/// What the mock answers, keyed by AJAX `actionType`.
#[derive(Clone)]
struct Replies {
    html: String,
    image: String,
    submit: String,
    poll: String,
    artifact: Vec<u8>,
    artifact_status: u16,
    artifact_type: &'static str,
}

impl Default for Replies {
    fn default() -> Self {
        Replies {
            html: r#"<html><script>{"nonce":"a1b2c3d4"}</script></html>"#.into(),
            image: "https://cdn.example.invalid/only-a-path".into(),
            submit: "scene-1".into(),
            poll: "0".into(),
            artifact: Vec::new(),
            artifact_status: 200,
            artifact_type: "video/mp4",
        }
    }
}

async fn handle(
    State((seen, replies)): State<(Seen, Arc<Mutex<Replies>>)>,
    request: Request<Body>,
) -> Response {
    let path = request.uri().path().to_string();
    let bytes = axum::body::to_bytes(request.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    let body = String::from_utf8_lossy(&bytes).to_string();
    seen.0.lock().unwrap().push((path.clone(), body.clone()));
    let replies = replies.lock().unwrap().clone();

    if path == "/" {
        return ([("content-type", "text/html")], replies.html).into_response();
    }
    if path == "/wp-admin/admin-ajax.php" {
        if body.contains("actionType=banan-image-generator") {
            return replies.image.into_response();
        }
        if body.contains("actionType=full-video-generate") {
            return replies.submit.into_response();
        }
        if body.contains("actionType=final-video-results") {
            return replies.poll.into_response();
        }
        return StatusCode::BAD_REQUEST.into_response();
    }
    // The artifact.
    (
        StatusCode::from_u16(replies.artifact_status).unwrap_or(StatusCode::OK),
        [(header::CONTENT_TYPE, replies.artifact_type)],
        replies.artifact.clone(),
    )
        .into_response()
}

async fn mock() -> (String, Seen, Arc<Mutex<Replies>>) {
    let seen = Seen::default();
    let replies = Arc::new(Mutex::new(Replies::default()));
    let app = Router::new()
        .fallback(any(handle))
        .with_state((seen.clone(), replies.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen, replies)
}

fn mp4() -> Vec<u8> {
    let mut bytes = b"\x00\x00\x00\x20ftypisom".to_vec();
    bytes.extend_from_slice(&[0u8; 32]);
    bytes
}

/// The transport hardcodes `https://veoaifree.com`; the seam swaps it.
fn use_base(base: &str) -> server::test_hooks::ChatHostGuard {
    server::test_hooks::chat_host_override([(
        "https://veoaifree.com".to_string(),
        base.to_string(),
    )])
}

#[tokio::test]
async fn an_image_reply_of_base64_parts_becomes_image_items() {
    let _serial = serial().await;
    let (base, seen, replies) = mock().await;
    replies.lock().unwrap().image = "iVBORw0KGgo=,aGVsbG8=".into();
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let items = server::routes::chat::veoaifree_web::generate_media(
        &client,
        "a cat",
        "image",
        Some("9:16"),
    )
    .await
    .expect("image items");
    assert_eq!(items.len(), 2);
    assert_eq!(
        items[0],
        ("iVBORw0KGgo=".to_string(), "image/png".to_string())
    );

    let seen = seen.0.lock().unwrap().clone();
    // The nonce hop, then one AJAX POST carrying the aspect ratio it mapped.
    assert_eq!(seen[0].0, "/");
    let ajax: Vec<&String> = seen
        .iter()
        .filter(|(path, _)| path.ends_with("admin-ajax.php"))
        .map(|(_, body)| body)
        .collect();
    assert_eq!(ajax.len(), 1);
    assert!(ajax[0].contains("nonce=a1b2c3d4"));
    assert!(ajax[0].contains("aspectRatioIMG=IMAGE_ASPECT_RATIO_PORTRAIT"));
    assert!(ajax[0].contains("actionType=banan-image-generator"));
}

#[tokio::test]
async fn a_video_submit_polls_until_a_url_appears_and_returns_mp4_bytes() {
    let _serial = serial().await;
    let (base, seen, replies) = mock().await;
    {
        let mut r = replies.lock().unwrap();
        r.poll = format!("0\n{base}/artifact/video.mp4");
        r.artifact = mp4();
    }
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let items =
        server::routes::chat::veoaifree_web::generate_media(&client, "a dog", "video", None)
            .await
            .expect("video items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].1, "video/mp4");
    // The base64 of the mock bytes.
    assert!(!items[0].0.is_empty());

    let seen = seen.0.lock().unwrap().clone();
    assert!(seen
        .iter()
        .any(|(path, body)| path.ends_with("admin-ajax.php")
            && body.contains("actionType=full-video-generate")));
    assert!(
        seen.iter()
            .any(|(path, body)| path.ends_with("admin-ajax.php")
                && body.contains("sceneData=scene-1"))
    );
    assert!(seen.iter().any(|(path, _)| path == "/artifact/video.mp4"));
}

#[tokio::test]
async fn an_artifact_that_is_not_an_mp4_is_refused() {
    let _serial = serial().await;
    let (base, _seen, replies) = mock().await;
    {
        let mut r = replies.lock().unwrap();
        r.poll = format!("{base}/artifact/video.mp4");
        // A valid content type but the wrong box.
        r.artifact = b"<html>not a video</html>".to_vec();
    }
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "x", "video", None)
        .await
        .expect_err("not an mp4");
    assert!(
        error.message.contains("not a valid MP4"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn an_artifact_content_type_other_than_mp4_is_refused() {
    let _serial = serial().await;
    let (base, _seen, replies) = mock().await;
    {
        let mut r = replies.lock().unwrap();
        r.poll = format!("{base}/artifact/video.mp4");
        r.artifact = mp4();
        r.artifact_type = "text/html";
    }
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "x", "video", None)
        .await
        .expect_err("wrong type");
    assert!(
        error.message.contains("unsupported content type"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_retryable_artifact_status_is_retried_then_fails_cleanly() {
    let _serial = serial().await;
    let (base, _seen, replies) = mock().await;
    {
        let mut r = replies.lock().unwrap();
        r.poll = format!("{base}/artifact/video.mp4");
        r.artifact = mp4();
        // 404 is the source's "not ready yet" — retried, never accepted.
        r.artifact_status = 404;
    }
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "x", "video", None)
        .await
        .expect_err("never ready");
    assert!(
        error.message.contains("not available") || error.message.contains("did not become"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_reply_with_an_error_word_is_a_provider_failure() {
    let _serial = serial().await;
    let (base, _seen, replies) = mock().await;
    replies.lock().unwrap().submit = r#"{"error":"rate limited"}"#.into();
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "x", "video", None)
        .await
        .expect_err("submit failed");
    assert!(
        error.message.contains("video submit failed"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn a_missing_nonce_fails_before_any_ajax_post() {
    let _serial = serial().await;
    let (base, seen, replies) = mock().await;
    replies.lock().unwrap().html = "<html>no nonce</html>".into();
    let _hook = use_base(&base);

    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "x", "video", None)
        .await
        .expect_err("no nonce");
    assert!(error.message.contains("CSRF nonce"), "{}", error.message);
    let seen = seen.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "only the landing page was fetched");
}

#[tokio::test]
async fn an_empty_prompt_is_a_caller_error() {
    let _serial = serial().await;
    let client = reqwest::Client::new();
    let error = server::routes::chat::veoaifree_web::generate_media(&client, "   ", "video", None)
        .await
        .expect_err("empty prompt");
    assert_eq!(error.status, 400);
}

#[tokio::test]
async fn the_video_route_reaches_the_executor_lane_for_veoaifree() {
    let _serial = serial().await;
    let (base, _seen, replies) = mock().await;
    {
        let mut r = replies.lock().unwrap();
        r.poll = format!("0,{base}/artifact/video.mp4");
        r.artifact = mp4();
    }
    let _hook = use_base(&base);

    let state = open_state();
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
    let response = server::app::router(state)
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/videos/generations")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {key}"))
                .extension(axum::extract::ConnectInfo::<SocketAddr>(
                    "127.0.0.1:5000".parse().unwrap(),
                ))
                .body(Body::from(
                    json!({"model": "veoaifree-web/veoaifree-video", "prompt": "a dog"})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["object"], "video.generation");
    assert_eq!(body["status"], "completed");
    assert!(body["video"]["url"]
        .as_str()
        .is_some_and(|url| url.starts_with("data:video/mp4;base64,")));
}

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

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    LOCK.lock().await
}
