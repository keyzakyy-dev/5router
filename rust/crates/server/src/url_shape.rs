//! Two 308 redirects the Node front door performs **before** routing, ported
//! from Next's own helpers (ADR-166).
//!
//! # Why this sits in front of the auth guard
//!
//! Measured against `next start`: `POST /dashboard/` with no session answers
//! `308 /dashboard`, not `307 /login` — the redirect happens before middleware.
//! The same holds here, and it is safe for one reason:
//!
//! * the repeated-slash branch rewrites **only the path** and re-attaches the
//!   query byte for byte, so an API key or session in `?…` never moves;
//! * the destination is the request's own path with one `/` removed, so no new
//!   information reaches the caller.
//!
//! # What is deliberately **not** ported
//!
//! Next also resolves `.`/`..`/`%2e` before the guard, which makes
//! `/api/health/../auth/reset-password` hit the LOCAL_ONLY route and
//! `/api/auth/x/../../health` fall through as public. Doing that here would mean
//! the guard sees a different path than the router — a class of auth bypass.
//! Rust therefore keeps the raw path for the guard and the router (both match
//! Next on those inputs as a result: they 404 rather than silently retarget), and
//! only the slash rules below run early. `.`-segments without a trailing slash
//! keep Next's answer too, because the guard and the SPA table both reject the
//! raw path.

use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use std::sync::Arc;

use crate::state::AppState;

/// Redirects `path+` to `path` and collapses repeated slashes, in Next's own
/// order: repeated slashes are handled first (`normalizeRepeatedSlashes`), and
/// the trailing-slash rule only sees what survives that.
///
/// `Refresh: 0;url=…` and a body equal to the destination are what
/// `router-server.js` writes for a `PermanentRedirect`.
pub async fn normalize(State(_state): State<Arc<AppState>>, req: Request, next: Next) -> Response {
    let uri = req.uri().clone();
    if let Some(location) = redirect_target(&uri) {
        return permanent_redirect(&location);
    }
    next.run(req).await
}

/// The destination for this request, or `None` when it needs no redirect.
///
/// `raw` here is the request target as axum received it (path + query).
fn redirect_target(uri: &Uri) -> Option<String> {
    let raw = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or_else(|| uri.path());
    let path = uri.path();

    // Next's repeated-slash branch fires on `\` or `//` in the path, and
    // `normalizeRepeatedSlashes` also flips backslashes.
    if path.contains("//") || path.contains('\\') {
        let cleaned = url_shape_core::normalize_repeated_slashes(raw);
        // A path that normalises to itself would loop; Next cannot hit that
        // because the branch only runs when the regex matched.
        return (cleaned != raw).then_some(cleaned);
    }

    // `source: '/:path+/'` → `destination: '/:path+'`.
    if url_shape_core::has_trailing_slash(path) {
        let destination = url_shape_core::strip_one_trailing_slash(path);
        return Some(match uri.query() {
            Some(q) => format!("{destination}?{q}"),
            None => destination,
        });
    }

    None
}

/// `308 Permanent Redirect` with the headers `router-server.js` sets.
fn permanent_redirect(location: &str) -> Response {
    let Ok(value) = HeaderValue::from_str(location) else {
        // A destination that cannot be a header value is a client-supplied
        // path; refusing it is safer than echoing it.
        return StatusCode::BAD_REQUEST.into_response();
    };
    let refresh = HeaderValue::from_str(&format!("0;url={location}"));
    let mut res = (StatusCode::PERMANENT_REDIRECT, location.to_string()).into_response();
    res.headers_mut().insert(header::LOCATION, value);
    if let Ok(refresh) = refresh {
        res.headers_mut().insert(header::REFRESH, refresh);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use axum::Router;
    use tower::ServiceExt;

    fn app() -> Router {
        Router::<Arc<AppState>>::new()
            .route("/health", axum::routing::get(|| async { "ok" }))
            .fallback(|| async { "fallback" })
            .layer(axum::middleware::from_fn_with_state(
                crate::test_support::state(),
                normalize,
            ))
            .with_state(crate::test_support::state())
    }

    /// Sends a raw target so axum sees the bytes the client sent (`//` and `\`
    /// included). `Uri` does not accept every spelling, so those go through the
    /// path directly.
    async fn send(
        method: &str,
        target: &str,
    ) -> (StatusCode, Option<String>, Option<String>, String) {
        let res = app()
            .oneshot(
                HttpRequest::builder()
                    .method(method)
                    .uri(target)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        let loc = res
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let refresh = res
            .headers()
            .get(header::REFRESH)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .map(|b| String::from_utf8_lossy(&b).to_string())
            .unwrap_or_default();
        (status, loc, refresh, body)
    }

    #[tokio::test]
    async fn trailing_slash_is_a_308_with_location_refresh_and_body() {
        let (status, loc, refresh, body) = send("GET", "/health/").await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(loc.as_deref(), Some("/health"));
        assert_eq!(refresh.as_deref(), Some("0;url=/health"));
        assert_eq!(body, "/health");
    }

    #[tokio::test]
    async fn the_query_is_preserved_verbatim() {
        let (status, loc, _, _) = send("GET", "/health/?q=1&r=2").await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(loc.as_deref(), Some("/health?q=1&r=2"));
        // Next re-encodes the query through `stringifyQuery`, which can only
        // change the *spelling* of a value (`a+b` → `a%20b`), never its decoded
        // text. Keeping the bytes as sent is the deliberate divergence recorded
        // in ADR-166: same parameters, same values, no re-encoding to get wrong.
        let (_, loc, _, _) = send("GET", "/health/?q=a+b&r=%2F").await;
        assert_eq!(loc.as_deref(), Some("/health?q=a+b&r=%2F"));
    }

    #[tokio::test]
    async fn every_method_gets_the_same_308() {
        for method in ["GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
            let (status, loc, _, _) = send(method, "/health/").await;
            assert_eq!(status, StatusCode::PERMANENT_REDIRECT, "{method}");
            assert_eq!(loc.as_deref(), Some("/health"), "{method}");
        }
    }

    #[tokio::test]
    async fn repeated_slashes_collapse() {
        let (status, loc, _, _) = send("GET", "/health//").await;
        assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(loc.as_deref(), Some("/health/"));
    }

    #[tokio::test]
    async fn a_clean_path_passes_through() {
        let (status, loc, _, body) = send("GET", "/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(loc, None);
        assert_eq!(body, "ok");
    }

    /// The security property: dot segments are **not** resolved here, so the
    /// guard and router keep seeing the raw path (Next resolves them, Rust does
    /// not — documented in ADR-166).
    #[tokio::test]
    async fn dot_segments_are_not_rewritten() {
        let (status, loc, _, _) = send("GET", "/health/../fallback").await;
        assert_eq!(status, StatusCode::OK, "must reach the router unchanged");
        assert_eq!(loc, None);
    }
}
