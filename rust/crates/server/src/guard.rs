//! The axum middleware that applies `auth_core::decide` to every request
//! (ADR-115), plus the peer-address and `X-Forwarded-For` handling that
//! `custom-server.js` did on the Node side.
//!
//! # Order matters and is enforced here
//!
//! The middleware runs **before** the router: `from_fn_with_state` on the whole
//! app. So no route is reachable without the guard having run first — the prompt's
//! "routes that are not done yet must not be exposed by accident" holds because
//! the router has no route for them *and* because everything that is routed has
//! already passed the guard.
//!
//! # Peer address
//!
//! In Node the wrapper read `req.socket.remoteAddress`. In axum the equivalent is
//! `ConnectInfo<SocketAddr>`, which `axum::serve` fills from the TCP accept. A
//! forwarded header is never used to *discover* the peer (that is the spoofing
//! vector); it only becomes the effective client IP when the socket peer is a
//! loopback proxy, exactly as `custom-server.js` does.

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::Json;

use auth_core::{decide, Decision, GuardInput, GuardSettings, PeerIdentity};

use crate::state::AppState;

/// Header names the wrapper strips from inbound requests and re-stamps. Keeping
/// the list explicit so a future header cannot be forgotten.
const STRIPPED_HEADERS: &[&str] = &[
    "x-5r-real-ip",
    "x-forwarded-for",
    "x-5r-via-proxy",
    "x-5r-peer-token",
];

/// Recompute the client IP the way `custom-server.js` does and drop attacker-
/// supplied forwarding headers.
fn stamp_peer(headers: &mut http::HeaderMap, peer: SocketAddr) {
    let socket_ip = peer.ip().to_string();
    let forwarded_for = headers
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let real_ip = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(String::from);
    let identity = PeerIdentity {
        socket_ip,
        forwarded_for,
        real_ip_header: real_ip,
    };
    let (ip, via_proxy) = identity.effective_ip();
    for h in STRIPPED_HEADERS {
        headers.remove(*h);
    }
    if let Ok(v) = ip.parse() {
        headers.insert("x-5r-real-ip", v);
    }
    if via_proxy {
        headers.insert("x-5r-via-proxy", "1".parse().unwrap());
    }
}

/// The guard middleware.
pub async fn guard_middleware(
    State(state): State<std::sync::Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    // ConnectInfo may be absent in tests that build the router without it; fall
    // back to a deliberately non-loopback sentinel so the guard fails closed.
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
        .unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)));

    stamp_peer(req.headers_mut(), peer);
    // Stamp the peer token after stripping: this is the proof downstream trusts.
    if let Ok(v) = state.peer_token.as_str().parse() {
        req.headers_mut().insert("x-5r-peer-token", v);
    }

    let pathname = req.uri().path().to_string();
    let headers = AppState::headers_of(req.headers());
    let cookies = AppState::cookies_of(req.headers());

    let settings = load_settings(&state);
    let cli_token = state.cli_token();

    let input = GuardInput {
        pathname: &pathname,
        headers: &headers,
        peer_ip: &peer.ip().to_string(),
        cookies: &cookies,
        peer_token: Some(state.peer_token.as_str()),
        cli_token: cli_token.as_deref(),
        settings: settings.as_ref(),
        jwt_key: Some(&state.jwt_key),
    };

    let api_key_valid = |key: &str| validate_api_key(&state, key);
    match decide(&input, &api_key_valid) {
        Decision::Next => next.run(req).await,
        Decision::Unauthorized { error } => {
            (StatusCode::UNAUTHORIZED, Json(crate::error_body(error))).into_response()
        }
        Decision::Forbidden { error } => {
            (StatusCode::FORBIDDEN, Json(crate::error_body(error))).into_response()
        }
        Decision::RedirectLogin => redirect("/login"),
        Decision::RedirectDashboard => redirect("/dashboard"),
    }
}

fn redirect(location: &str) -> Response {
    // `NextResponse.redirect()` defaults to 307 in the source's middleware
    // (`src/dashboardGuard.js`), so the browse-time method is preserved exactly
    // as Next does. 302 here would turn a POST retarget at `/login` into a GET.
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response()
}

fn load_settings(state: &AppState) -> Option<GuardSettings> {
    // The guard runs before the route; a read failure must not open the app, so
    // the caller treats `None` as "defaults" (requireLogin true).
    //
    // `dashboardGuard.loadSettings()` reads through `getSettings()`, which merges
    // `DEFAULT_SETTINGS` — `tunnelDashboardAccess` defaults to **true**. Parsing
    // the raw row instead would read a missing key as `false` and start
    // redirecting tunnel hosts the source lets through.
    let merged = db_repos::settings::get_settings(&state.db, None).ok()?;
    Some(GuardSettings::from_json(Some(&merged)))
}

fn validate_api_key(state: &AppState, key: &str) -> bool {
    let row = state
        .db
        .get(
            "SELECT isActive FROM apiKeys WHERE key = ?",
            &[serde_json::json!(key)],
        )
        .ok()
        .flatten();
    match row {
        Some(r) => r.get("isActive").and_then(|v| v.as_i64()) == Some(1),
        None => false,
    }
}

/// A body type alias for handlers.
pub type Resp = Response<Body>;

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> http::HeaderMap {
        let mut h = http::HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        h
    }

    #[test]
    fn spoofed_xff_is_stripped_for_a_lan_peer() {
        let mut h = headers(&[
            ("x-forwarded-for", "127.0.0.1"),
            ("x-5r-real-ip", "127.0.0.1"),
        ]);
        stamp_peer(&mut h, "192.168.1.20:5000".parse().unwrap());
        // The socket address wins over the forged forwarding header.
        assert_eq!(h.get("x-5r-real-ip").unwrap(), "192.168.1.20");
        assert!(h.get("x-forwarded-for").is_none());
        // `custom-server.js` flags `via-proxy` whenever forwarding headers were
        // *present*, proxy hop or not — that flag is what makes `isLocalRequest`
        // false, so a spoofed X-Forwarded-For cannot buy local-only access.
        assert_eq!(h.get("x-5r-via-proxy").unwrap(), "1");
    }

    #[test]
    fn loopback_proxy_forwarding_keeps_the_real_client_and_flags_proxy() {
        let mut h = headers(&[("x-forwarded-for", "8.8.8.8, 10.0.0.1")]);
        stamp_peer(&mut h, "127.0.0.1:5000".parse().unwrap());
        assert_eq!(h.get("x-5r-real-ip").unwrap(), "8.8.8.8");
        assert_eq!(h.get("x-5r-via-proxy").unwrap(), "1");
        assert!(h.get("x-forwarded-for").is_none());
    }

    #[test]
    fn a_client_supplied_peer_token_is_dropped() {
        let mut h = headers(&[("x-5r-peer-token", "guessed")]);
        stamp_peer(&mut h, "127.0.0.1:5000".parse().unwrap());
        assert!(h.get("x-5r-peer-token").is_none());
    }
}
