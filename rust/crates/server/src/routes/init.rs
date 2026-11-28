//! `src/app/api/init/route.js` — `GET` → plain text `Initialized`, 200.
//!
//! The body is text, not JSON. The source returns `new Response("Initialized")`,
//! which also sets `content-type: text/plain;charset=UTF-8`.

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

use crate::state::AppState;

async fn get_init() -> Response {
    let mut res = (StatusCode::OK, "Initialized").into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain;charset=UTF-8"),
    );
    res
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/api/init", get(get_init))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[tokio::test]
    async fn returns_plain_text() {
        let app = Router::<Arc<AppState>>::new()
            .merge(router())
            .with_state(crate::test_support::state());
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/init")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain;charset=UTF-8"
        );
        let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
        assert_eq!(&bytes[..], b"Initialized");
    }
}
