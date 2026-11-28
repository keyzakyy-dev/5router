//! `src/app/api/health/route.js` — `GET` → `{ok:true}` + CORS; `OPTIONS` → 204.
//!
//! CORS is `*` on both verbs and every header, exactly as the source. This route
//! is on the public allow-list, so remote callers reach it without a key; that is
//! the source's contract and it exposes nothing (a constant body).

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

use crate::state::AppState;

/// `CORS_HEADERS`, byte for byte.
fn cors() -> [(header::HeaderName, HeaderValue); 3] {
    [
        (
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            HeaderValue::from_static("*"),
        ),
        (
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, OPTIONS"),
        ),
        (
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("*"),
        ),
    ]
}

async fn get_health() -> Response {
    (cors(), axum::Json(serde_json::json!({ "ok": true }))).into_response()
}

async fn options_health() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (name, value) in cors() {
        res.headers_mut().insert(name, value);
    }
    res
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/api/health", get(get_health).options(options_health))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn app() -> Router {
        Router::<Arc<AppState>>::new()
            .merge(router())
            .with_state(crate::test_support::state())
    }

    #[tokio::test]
    async fn health_ok_body_and_cors() {
        let res = app()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .unwrap(),
            "*"
        );
        assert_eq!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_METHODS)
                .unwrap(),
            "GET, OPTIONS"
        );
        let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], br#"{"ok":true}"#);
    }

    #[tokio::test]
    async fn options_is_204_with_cors() {
        let res = app()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            res.headers()
                .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
                .unwrap(),
            "*"
        );
        assert!(res.headers().get(header::CONTENT_TYPE).is_none());
    }
}
