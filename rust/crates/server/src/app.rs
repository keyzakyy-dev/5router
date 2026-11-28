//! Assembles the runnable router: state, the guard middleware and every ported
//! route (ADR-115).
//!
//! The guard is applied with `from_fn_with_state` on the **whole** app, so a
//! route added to [`router`] is automatically behind it. A future route that must
//! be public is public only by being on the guard's allow-list, not by escaping
//! the middleware.

use std::sync::Arc;

use axum::Router;

use crate::guard::guard_middleware;
use crate::routes;
use crate::state::AppState;

/// Build the app. `serve` adds `ConnectInfo` so the guard can read the socket
/// peer; tests call this directly and inject a peer through the request.
pub fn router(state: Arc<AppState>) -> Router {
    routes::public_router(state.clone())
        // The SPA is the fallback, so only a request the guard allowed and no
        // API route claimed reaches it (Track B, B4). With no built frontend
        // (`SPA_DIR` unset and `web/dist` absent) every page request 404s and
        // the API is unaffected.
        .fallback(crate::spa::serve)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            guard_middleware,
        ))
        // Added **last**, so it is the outermost layer: slash normalisation runs
        // before the guard, the order Next uses (`router-server.js` redirects
        // before middleware). Only slash rules run here; dot segments stay raw —
        // see `url_shape` and ADR-166.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::url_shape::normalize,
        ))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn app() -> Router {
        router(crate::test_support::state())
    }

    /// The auth guard runs **before** the SPA route table, so an unknown
    /// `toolId` answers 307 for a logged-out request, never 404. This is the
    /// order `src/dashboardGuard.js` enforces (middleware precedes render), and
    /// the two gaps in `web/BOOT_DATA_DESIGN.md` §5a cannot leak each other.
    #[tokio::test]
    async fn auth_redirect_precedes_the_tool_id_404() {
        let state = crate::test_support::state_with_spa(crate::test_support::spa_fixture());
        let res = router(state)
            .oneshot(
                Request::builder()
                    .uri("/dashboard/cli-tools/nope")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(res.headers().get("location").unwrap(), "/login");
    }

    /// The slash redirect runs **before** the guard, exactly as measured on the
    /// Next front door: `POST /dashboard/` with no session is `308 /dashboard`,
    /// not `307 /login`. The destination is the caller's own path, so this
    /// reveals nothing; it is locked here so a future reorder cannot silently
    /// swap the two answers.
    #[tokio::test]
    async fn slash_redirect_precedes_the_auth_redirect() {
        let state = crate::test_support::state_with_spa(crate::test_support::spa_fixture());
        let router = router(state);
        for method in ["GET", "POST"] {
            let res = router
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/dashboard/")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT, "{method}");
            assert_eq!(
                res.headers().get("location").unwrap(),
                "/dashboard",
                "{method}"
            );
        }
        // Without the slash the guard still wins: this is the same request.
        let res = router
            .oneshot(
                Request::builder()
                    .uri("/dashboard")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(res.headers().get("location").unwrap(), "/login");
    }

    /// The redirect never carries credentials into a new place: the query is
    /// re-attached byte for byte, so an API key in the URL stays in the URL it
    /// was already sent to.
    #[tokio::test]
    async fn slash_redirect_preserves_the_query() {
        let res = app()
            .oneshot(
                Request::builder()
                    .uri("/dashboard/?key=sk-secret")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            res.headers().get("location").unwrap(),
            "/dashboard?key=sk-secret"
        );
    }

    /// The auth decision still sees the **raw** path: a dot segment that would
    /// reach a LOCAL_ONLY route after normalisation is not normalised here, so
    /// the local-only gate is never bypassed by spelling.
    #[tokio::test]
    async fn dot_segments_cannot_retarget_a_local_only_route() {
        for uri in [
            "/api/health/../auth/reset-password",
            "/api/health/%2e%2e/auth/reset-password",
        ] {
            let res = app()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_ne!(res.status(), StatusCode::OK, "{uri} must not be served");
        }
    }

    /// A LAN peer hitting a local-only route is refused even with a spoofed XFF.
    #[tokio::test]
    async fn lan_peer_cannot_reach_local_only_route() {
        let res = app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/reset-password")
                    .header("x-forwarded-for", "127.0.0.1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        // No ConnectInfo in a `oneshot` call → the guard's fallback peer is
        // 0.0.0.0, which is not loopback; the via-proxy flag from the spoofed
        // header reinforces it.
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    /// The public health route is reachable with no auth from any peer.
    #[tokio::test]
    async fn health_is_public() {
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
    }

    /// A dashboard route redirects to /login rather than 200 when logged out.
    /// `NextResponse.redirect()` is 307 in the source middleware, not 302.
    #[tokio::test]
    async fn dashboard_redirects_to_login() {
        let res = app()
            .oneshot(
                Request::builder()
                    .uri("/dashboard/usage")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(res.headers().get("location").unwrap(), "/login");
    }

    /// An unported `/api/*` route is refused by the guard (deny-by-default)
    /// before routing runs — nothing is proxied and nothing leaks. A non-/api
    /// path with no handler falls through to axum's 404.
    #[tokio::test]
    async fn unported_route_is_not_reachable() {
        let router = app();
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/not/ported")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        let res = router
            .oneshot(
                Request::builder()
                    .uri("/no/such/page")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}
