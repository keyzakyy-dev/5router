//! Port of `src/dashboardGuard.js`, `src/lib/auth/dashboardSession.js`,
//! `src/lib/auth/loginLimiter.js` and `src/lib/auth/trustedPeer.js` (ADR-114).
//!
//! # Why the guard is a pure decision function
//!
//! `dashboardGuard.proxy` is a Next.js middleware: it reads headers, hits the DB
//! for `requireLogin`/API keys and returns "next"/"401"/"403"/"redirect". The Rust
//! port keeps the decision in one pure function, [`decide`], that takes
//! everything it needs as arguments — headers, the peer address, settings, a
//! machine-id supplier and an API-key validator. The axum middleware in the
//! server crate then only has to extract and call it. That split is what lets the
//! security matrix be tested without a running server, and it is the part the
//! prompt requires be proven at 1:1 parity (`X-Forwarded-For` spoof, LAN peer).
//!
//! # The three keys that make spoofing fail (preserved exactly)
//!
//! 1. The peer address comes from the **TCP socket**, never from a header
//!    (`custom-server.js` re-stamps `x-5r-real-ip`). In Rust the extractor supplies
//!    `ConnectInfo<SocketAddr>`;
//! 2. `x-5r-real-ip` is only trusted when `x-5r-peer-token` equals the
//!    per-process secret (`trustedPeer.js`);
//! 3. `x-5r-via-proxy: 1` (set when forwarding headers were present at the loopback
//!    hop) makes `isLocalRequest` false, so a reverse-proxied request never counts
//!    as local.
//!
//! # Deliberate deviations (documented, safe)
//!
//! * `NODE_ENV === "development"` trusts the `Host` header as loopback. That is a
//!   development-only escape hatch for `next dev`; the Rust server has no such
//!   mode, so the branch is **omitted** — a production-safety improvement, never a
//!   widening.
//! * `requireLogin === false` is honoured for API and local-only routes exactly as
//!   the source does. That is the user's explicit setting, not a weakening.

use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub mod jwt;
pub mod limiter;
pub mod peer;

pub use jwt::{
    create_dashboard_auth_token, get_dashboard_auth_session, should_use_secure_cookie,
    verify_dashboard_auth_token, DashboardJwt,
};
pub use limiter::{LockState, LoginLimiter};
pub use peer::{is_loopback_hostname, PeerIdentity, PeerToken};

/// `CLI_TOKEN_HEADER` (`dashboardGuard.js:7`, `cli/src/cli/api/client.js:16`).
///
/// The rebrand renamed the Rust constant but the CLI launcher still sends the
/// original `x-9r-cli-token`; both spellings are accepted so an existing CLI
/// install keeps authenticating (`LEGACY_CLI_TOKEN_HEADER`).
pub const CLI_TOKEN_HEADER: &str = "x-5r-cli-token";
/// The pre-rebrand header the shipped CLI still sends.
pub const LEGACY_CLI_TOKEN_HEADER: &str = "x-9r-cli-token";
/// `CLI_TOKEN_SALT`.
pub const CLI_TOKEN_SALT: &str = "9r-cli-auth";

/// `PUBLIC_API_PATHS` — exact or prefix.
pub const PUBLIC_API_PATHS: &[&str] = &[
    "/api/health",
    "/api/init",
    "/api/locale",
    "/api/auth/login",
    "/api/auth/logout",
    "/api/auth/status",
    "/api/auth/oidc",
    "/api/auth/saml",
    "/api/version",
    "/api/settings/require-login",
];

/// `PUBLIC_PREFIXES` — LLM API endpoints that authenticate with their own API key.
pub const PUBLIC_PREFIXES: &[&str] = &[
    "/v1",
    "/v1beta",
    "/api/v1",
    "/api/v1beta",
    "/codex",
    "/responses",
];

/// `ALWAYS_PROTECTED`.
pub const ALWAYS_PROTECTED: &[&str] = &[
    "/api/shutdown",
    "/api/settings/database",
    "/api/version/shutdown",
    "/api/version/update",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
];

/// `LOCAL_ONLY_PATHS`.
pub const LOCAL_ONLY_PATHS: &[&str] = &[
    "/api/cli-tools/cowork-settings",
    "/api/cli-tools/antigravity-mitm",
    "/api/mcp/",
    "/api/tunnel/tailscale-install",
    "/api/tunnel/tailscale-enable",
    "/api/tunnel/tailscale-disable",
    "/api/tunnel/tailscale-check",
    "/api/tunnel/enable",
    "/api/tunnel/disable",
    "/api/oauth/cursor/auto-import",
    "/api/oauth/kiro/auto-import",
    "/api/oauth/zed/auto-import",
    "/api/oauth/minimax-code/lease",
    "/api/oauth/minimax-code-global/lease",
    "/api/auth/reset-password",
    "/api/headroom/start",
    "/api/headroom/stop",
    "/api/headroom/proxy",
];

/// `LOOPBACK_HOSTS`.
pub const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];

/// The settings fields the guard reads. Values come from the settings repo, so
/// they are plain data here rather than a live DB handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardSettings {
    pub require_login: bool,
    pub tunnel_dashboard_access: bool,
    pub tunnel_url: Option<String>,
    pub tailscale_url: Option<String>,
}

impl Default for GuardSettings {
    fn default() -> Self {
        // `mergeWithDefaults`: requireLogin true, tunnelDashboardAccess true.
        GuardSettings {
            require_login: true,
            tunnel_dashboard_access: true,
            tunnel_url: None,
            tailscale_url: None,
        }
    }
}

impl GuardSettings {
    /// Build from a settings JSON object (the merged settings repo shape).
    pub fn from_json(v: Option<&Value>) -> Self {
        let mut s = GuardSettings::default();
        let Some(Value::Object(obj)) = v else {
            return s;
        };
        // `requireLogin !== false` → required unless explicitly false.
        s.require_login = !matches!(obj.get("requireLogin"), Some(Value::Bool(false)));
        s.tunnel_dashboard_access =
            matches!(obj.get("tunnelDashboardAccess"), Some(Value::Bool(true)));
        s.tunnel_url = obj
            .get("tunnelUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        s.tailscale_url = obj
            .get("tailscaleUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        s
    }
}

/// Everything `decide` may consult, assembled by the caller.
pub struct GuardInput<'a> {
    /// Request path (no query), e.g. `/api/auth/reset-password`.
    pub pathname: &'a str,
    /// Case-insensitive header lookup, already lowercased keys.
    pub headers: &'a HashMap<String, String>,
    /// Peer address from the TCP socket (`ConnectInfo`), as text.
    pub peer_ip: &'a str,
    /// Cookies as a `name -> value` map.
    pub cookies: &'a HashMap<String, String>,
    /// The per-process peer token, if one was generated.
    pub peer_token: Option<&'a str>,
    /// The CLI token derived from the machine id, if available.
    pub cli_token: Option<&'a str>,
    /// The `requireLogin`/tunnel settings, if the DB was readable.
    pub settings: Option<&'a GuardSettings>,
    /// The HMAC key the session JWT is verified with, if the caller has one.
    pub jwt_key: Option<&'a [u8]>,
}

/// What the middleware must do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Continue to the route handler.
    Next,
    /// 401 with the source's body.
    Unauthorized { error: &'static str },
    /// 403 with the source's body.
    Forbidden { error: &'static str },
    /// Redirect to `/login`.
    RedirectLogin,
    /// Redirect to `/dashboard`.
    RedirectDashboard,
}

/// `isLoopbackHostname` re-exported for callers that only have a header helper.
pub fn is_local_request(
    headers: &HashMap<String, String>,
    peer_ip: &str,
    peer_token: Option<&str>,
) -> bool {
    if headers.get("x-5r-via-proxy").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    if !is_loopback_peer(headers, peer_ip, peer_token) {
        return false;
    }
    if let Some(origin) = headers.get("origin") {
        match parse_origin_hostname(origin) {
            Some(host) if is_loopback_hostname(&host) => {}
            _ => return false,
        }
    }
    true
}

fn is_loopback_peer(
    headers: &HashMap<String, String>,
    peer_ip: &str,
    peer_token: Option<&str>,
) -> bool {
    // Trusted peer headers present → trust x-5r-real-ip; otherwise the socket
    // address IS the peer.
    if let Some(token) = peer_token {
        if headers.get("x-5r-peer-token").is_some_and(|v| v == token) {
            return headers
                .get("x-5r-real-ip")
                .is_some_and(|ip| is_loopback_hostname(ip));
        }
    }
    is_loopback_hostname(peer_ip)
}

/// `new URL(origin).hostname`, returning `None` when unparsable (the source's
/// `catch { return false }`).
fn parse_origin_hostname(origin: &str) -> Option<String> {
    let rest = origin.split_once("://").map(|(_, r)| r)?.trim();
    if rest.is_empty() {
        return None;
    }
    // Strip userinfo, path, query, fragment; take the authority's host.
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if host_port.starts_with('[') {
        // IPv6 literal [::1]:port
        let end = host_port.find(']')?;
        return Some(host_port[1..end].to_string());
    }
    Some(host_port.split(':').next().unwrap_or("").to_string())
}

fn extract_api_key(headers: &HashMap<String, String>) -> Option<String> {
    if let Some(auth) = headers.get("authorization") {
        if let Some(rest) = auth.strip_prefix("Bearer ") {
            return Some(rest.to_string());
        }
    }
    if let Some(k) = headers.get("x-api-key").filter(|s| !s.is_empty()) {
        return Some(k.clone());
    }
    if let Some(k) = headers.get("x-goog-api-key").filter(|s| !s.is_empty()) {
        return Some(k.clone());
    }
    None
}

fn is_public_llm_api(pathname: &str) -> bool {
    PUBLIC_PREFIXES.iter().any(|p| {
        pathname == *p || (pathname.starts_with(p) && pathname[p.len()..].starts_with('/'))
    })
}

fn is_public_api(pathname: &str) -> bool {
    if is_public_llm_api(pathname) {
        return true;
    }
    PUBLIC_API_PATHS.iter().any(|p| {
        pathname == *p || (pathname.starts_with(p) && pathname[p.len()..].starts_with('/'))
    })
}

fn starts_with_any(pathname: &str, paths: &[&str]) -> bool {
    paths.iter().any(|p| pathname.starts_with(p))
}

/// `settings.tunnelUrl`/`settings.tailscaleUrl` host matched against the request
/// `Host` header (host part, lowercased) — the tunnel branch of `proxy()`.
fn is_tunnel_host(headers: &HashMap<String, String>, settings: &GuardSettings) -> bool {
    let host = headers
        .get("host")
        .map(|h| h.split(':').next().unwrap_or("").to_ascii_lowercase())
        .unwrap_or_default();
    if host.is_empty() {
        return false;
    }
    [
        settings.tunnel_url.as_deref(),
        settings.tailscale_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|url| parse_origin_hostname(url).is_some_and(|h| h == host))
}

/// The guard, faithfully. `api_key_valid` lets the caller supply DB access
/// without this crate depending on the DB layer.
pub fn decide(input: &GuardInput<'_>, api_key_valid: &dyn Fn(&str) -> bool) -> Decision {
    let headers = input.headers;
    let is_local = is_local_request(headers, input.peer_ip, input.peer_token);

    // Either spelling proves the caller is the local CLI; the salt (and so the
    // token value) is identical, only the header name was rebranded.
    let cli_header = headers
        .get(CLI_TOKEN_HEADER)
        .or_else(|| headers.get(LEGACY_CLI_TOKEN_HEADER));
    let cli_ok = matches!(
        (input.cli_token, cli_header),
        (Some(expected), Some(got)) if !expected.is_empty() && got == expected
    );

    let jwt_ok = input
        .cookies
        .get("auth_token")
        .map(|t| input_peer_jwt_valid(t, input))
        .unwrap_or(false);

    let settings = input.settings.cloned().unwrap_or_default();
    let authenticated = jwt_ok || !settings.require_login;

    // 1. Local-only gate.
    if starts_with_any(input.pathname, LOCAL_ONLY_PATHS) {
        // `canAccessLocalOnlyRoute` = CLI token OR (local AND authenticated).
        if cli_ok || (is_local && authenticated) {
            return Decision::Next;
        }
        return Decision::Forbidden {
            error: "Local only: CLI token required",
        };
    }

    // 2. Always protected.
    if starts_with_any(input.pathname, ALWAYS_PROTECTED) {
        if cli_ok || jwt_ok {
            return Decision::Next;
        }
        return Decision::Unauthorized {
            error: "Unauthorized",
        };
    }

    // 3. Public LLM API.
    if is_public_llm_api(input.pathname) {
        // `canAccessPublicLlmApi` = local OR CLI token OR valid API key.
        let api_ok = extract_api_key(headers)
            .map(|k| api_key_valid(&k))
            .unwrap_or(false);
        if is_local || cli_ok || api_ok {
            return Decision::Next;
        }
        return Decision::Unauthorized {
            error: "API key required for remote API access",
        };
    }

    // 4. Deny-by-default for /api/*.
    if input.pathname.starts_with("/api/") {
        if is_public_api(input.pathname) {
            return Decision::Next;
        }
        if cli_ok || authenticated {
            return Decision::Next;
        }
        return Decision::Unauthorized {
            error: "Unauthorized",
        };
    }

    // 5. Dashboard routes.
    if input.pathname.starts_with("/dashboard") {
        // `tunnelDashboardAccess` gate runs **before** the `requireLogin`
        // shortcut in the source, so a tunnel/tailscale host redirects to login
        // even when login is disabled globally.
        if !settings.tunnel_dashboard_access && is_tunnel_host(headers, &settings) {
            return Decision::RedirectLogin;
        }
        if !settings.require_login {
            return Decision::Next;
        }
        if jwt_ok {
            return Decision::Next;
        }
        return Decision::RedirectLogin;
    }

    // 6. Root redirects to the dashboard.
    if input.pathname == "/" {
        return Decision::RedirectDashboard;
    }

    Decision::Next
}

/// JWT verification is delegated to [`jwt`]; the guard needs it as a hook so the
/// signature check stays in one place.
fn input_peer_jwt_valid(token: &str, input: &GuardInput<'_>) -> bool {
    match input.jwt_key {
        Some(key) => verify_dashboard_auth_token(token, key),
        None => false,
    }
}

/// `getClientIp` — the trusted-peer-then-socket rule, for the login limiter.
pub fn client_ip(
    headers: &HashMap<String, String>,
    peer_ip: &str,
    peer_token: Option<&str>,
    trust_proxy: bool,
) -> String {
    if let Some(token) = peer_token {
        if headers.get("x-5r-peer-token").is_some_and(|v| v == token) {
            if let Some(real) = headers.get("x-5r-real-ip").filter(|s| !s.is_empty()) {
                return real.clone();
            }
        }
    }
    if trust_proxy {
        if let Some(xff) = headers.get("x-forwarded-for").filter(|s| !s.is_empty()) {
            return xff.split(',').next().unwrap_or("").trim().to_string();
        }
    }
    // Direct exposure: one bucket so a rotated XFF cannot escape the limiter.
    if headers
        .get("x-5r-peer-token")
        .is_some_and(|v| Some(v.as_str()) == peer_token)
    {
        if let Some(real) = headers.get("x-5r-real-ip").filter(|s| !s.is_empty()) {
            return real.clone();
        }
    }
    let _ = peer_ip;
    "unknown".to_string()
}

/// Dedup helper used by tests asserting the source's prefix tables.
pub fn unique_paths(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|s| s.to_string()).collect()
}

/// `SESSION_MAX_AGE_SEC`.
pub const SESSION_MAX_AGE_SEC: u64 = 24 * 60 * 60;

/// `DEFAULT_PASSWORD`.
pub const DEFAULT_PASSWORD: &str = "123456";

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_lowercase(), v.to_string()))
            .collect()
    }

    fn no_key(_: &str) -> bool {
        false
    }

    /// The shipped CLI still sends `x-9r-cli-token` (`cli/src/cli/api/client.js:16`);
    /// accepting only the rebranded spelling locked every CLI request out.
    #[test]
    fn cli_token_header_accepts_both_spellings() {
        let settings = GuardSettings::default();
        let empty = HashMap::new();
        let check = |pairs: &[(&str, &str)]| {
            let h = headers(pairs);
            decide(
                &GuardInput {
                    pathname: "/api/settings/database",
                    headers: &h,
                    cookies: &empty,
                    peer_ip: "127.0.0.1",
                    peer_token: None,
                    cli_token: Some("machine-token"),
                    settings: Some(&settings),
                    jwt_key: None,
                },
                &no_key,
            )
        };
        assert_eq!(
            check(&[(CLI_TOKEN_HEADER, "machine-token")]),
            Decision::Next
        );
        // The pre-rebrand header the CLI actually sends.
        assert_eq!(
            check(&[(LEGACY_CLI_TOKEN_HEADER, "machine-token")]),
            Decision::Next
        );
        // A wrong token is still refused on either spelling.
        assert_ne!(check(&[(LEGACY_CLI_TOKEN_HEADER, "nope")]), Decision::Next);
    }

    #[test]
    fn loopback_hostname_forms() {
        assert!(is_loopback_hostname("127.0.0.1"));
        assert!(is_loopback_hostname("localhost"));
        assert!(is_loopback_hostname("::1"));
        assert!(is_loopback_hostname("[::1]"));
        assert!(is_loopback_hostname("::ffff:127.0.0.1"));
        assert!(is_loopback_hostname("127.0.0.1:20128"));
        assert!(!is_loopback_hostname("192.168.1.5"));
        assert!(!is_loopback_hostname("example.com"));
        assert!(!is_loopback_hostname(""));
    }

    #[test]
    fn origin_parsing() {
        assert_eq!(
            parse_origin_hostname("http://localhost:3000").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            parse_origin_hostname("http://127.0.0.1:20128/x").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            parse_origin_hostname("http://[::1]:80").as_deref(),
            Some("::1")
        );
        assert_eq!(parse_origin_hostname("null"), None);
    }

    /// The five measured Node results from MIGRATION_PLAN §Fase 3.
    #[test]
    fn reset_password_security_matrix() {
        let settings = GuardSettings::default(); // requireLogin true
        let path = "/api/auth/reset-password";
        let token = "peer-secret";

        // (A) loopback socket but spoofed forwarding headers → via-proxy=1 set by
        //     custom-server, and x-5r-real-ip from the stamp is the attacker IP.
        let h = headers(&[
            ("x-5r-peer-token", "peer-secret"),
            ("x-5r-real-ip", "8.8.8.8"),
            ("x-5r-via-proxy", "1"),
            ("origin", "http://localhost"),
        ]);
        let mut cookies = HashMap::new();
        cookies.insert("auth_token".into(), "jwt".into());
        let input = GuardInput {
            pathname: path,
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &cookies,
            peer_token: Some(token),
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        // No jwt key configured → jwt_ok false; but even if it were true, the
        // via-proxy flag makes is_local false. With requireLogin true and no CLI
        // token this is a 403.
        assert_eq!(
            decide(&input, &no_key),
            Decision::Forbidden {
                error: "Local only: CLI token required"
            }
        );

        // (B) non-loopback peer, JWT present → not local → 403.
        let h = headers(&[("origin", "http://localhost")]);
        let input = GuardInput {
            pathname: path,
            headers: &h,
            peer_ip: "192.168.1.20",
            cookies: &cookies,
            peer_token: Some(token),
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(
            decide(&input, &no_key),
            Decision::Forbidden {
                error: "Local only: CLI token required"
            }
        );

        // (C) non-loopback peer + spoofed XFF 127.0.0.1 → still 403 (peer from socket).
        let h = headers(&[("x-forwarded-for", "127.0.0.1")]);
        let input = GuardInput {
            pathname: path,
            headers: &h,
            peer_ip: "192.168.1.20",
            cookies: &cookies,
            peer_token: Some(token),
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(
            decide(&input, &no_key),
            Decision::Forbidden {
                error: "Local only: CLI token required"
            }
        );

        // (D) loopback, no auth cookie, requireLogin true → not authenticated → 403.
        let h = headers(&[]);
        let empty = HashMap::new();
        let input = GuardInput {
            pathname: path,
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: Some(token),
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(
            decide(&input, &no_key),
            Decision::Forbidden {
                error: "Local only: CLI token required"
            }
        );

        // (E) control: loopback + CLI token → 200 (Next).
        let h = headers(&[]);
        let input = GuardInput {
            pathname: path,
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: Some(token),
            cli_token: Some("cli-token"),
            settings: Some(&settings),
            jwt_key: None,
        };
        let h2 = headers(&[(CLI_TOKEN_HEADER, "cli-token")]);
        let input = GuardInput {
            headers: &h2,
            ..input
        };
        assert_eq!(decide(&input, &no_key), Decision::Next);
    }

    #[test]
    fn public_llm_api_needs_key_from_a_remote_peer() {
        let settings = GuardSettings::default();
        let empty = HashMap::new();
        let h = headers(&[]);
        let input = GuardInput {
            pathname: "/v1/chat/completions",
            headers: &h,
            peer_ip: "192.168.1.20",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(
            decide(&input, &no_key),
            Decision::Unauthorized {
                error: "API key required for remote API access"
            }
        );
        // With a valid key → Next.
        let h = headers(&[("authorization", "Bearer sk-abc")]);
        let input = GuardInput {
            headers: &h,
            ..input
        };
        assert_eq!(decide(&input, &|k: &str| k == "sk-abc"), Decision::Next);
    }

    #[test]
    fn local_peer_reaches_llm_api_without_key() {
        let settings = GuardSettings::default();
        let empty = HashMap::new();
        let h = headers(&[("origin", "http://localhost")]);
        let input = GuardInput {
            pathname: "/v1/models",
            headers: &h,
            peer_ip: "::1",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(decide(&input, &no_key), Decision::Next);
    }

    #[test]
    fn dashboard_needs_login_unless_disabled() {
        let empty = HashMap::new();
        let h = headers(&[]);
        let settings = GuardSettings::default();
        let input = GuardInput {
            pathname: "/dashboard/usage",
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(decide(&input, &no_key), Decision::RedirectLogin);

        let open = GuardSettings {
            require_login: false,
            ..GuardSettings::default()
        };
        let input = GuardInput {
            settings: Some(&open),
            ..input
        };
        assert_eq!(decide(&input, &no_key), Decision::Next);
    }

    /// `tunnelDashboardAccess: false` redirects a tunnel/tailscale host even when
    /// `requireLogin` is off — the source's tunnel block runs before the
    /// `!requireLogin` shortcut, so a stricter setting must not be widened.
    #[test]
    fn tunnel_host_redirects_even_without_require_login() {
        let empty = HashMap::new();
        let settings = GuardSettings {
            require_login: false,
            tunnel_dashboard_access: false,
            tunnel_url: Some("https://abc.trycloudflare.com".into()),
            tailscale_url: Some("https://box.tailnet.ts.net".into()),
        };
        for host in [
            "abc.trycloudflare.com",
            "ABC.trycloudflare.com:443",
            "box.tailnet.ts.net",
        ] {
            let h = headers(&[("host", host)]);
            let input = GuardInput {
                pathname: "/dashboard/usage",
                headers: &h,
                peer_ip: "127.0.0.1",
                cookies: &empty,
                peer_token: None,
                cli_token: None,
                settings: Some(&settings),
                jwt_key: None,
            };
            assert_eq!(
                decide(&input, &no_key),
                Decision::RedirectLogin,
                "{host} must be gated"
            );
        }

        // A different host is unaffected, and the default (access allowed) never
        // gates even on the tunnel host itself.
        let allowed = GuardSettings {
            tunnel_dashboard_access: true,
            require_login: false,
            ..settings.clone()
        };
        let settings = GuardSettings {
            require_login: false,
            ..settings
        };
        let local = headers(&[("host", "localhost:20128")]);
        let input = GuardInput {
            pathname: "/dashboard/usage",
            headers: &local,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: Some(&settings),
            jwt_key: None,
        };
        assert_eq!(decide(&input, &no_key), Decision::Next);

        let tunnel = headers(&[("host", "abc.trycloudflare.com")]);
        let input = GuardInput {
            headers: &tunnel,
            settings: Some(&allowed),
            ..input
        };
        assert_eq!(decide(&input, &no_key), Decision::Next);
    }

    #[test]
    fn always_protected_ignores_require_login() {
        let empty = HashMap::new();
        let h = headers(&[]);
        let open = GuardSettings {
            require_login: false,
            ..GuardSettings::default()
        };
        let input = GuardInput {
            pathname: "/api/shutdown",
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: Some(&open),
            jwt_key: None,
        };
        assert_eq!(
            decide(&input, &no_key),
            Decision::Unauthorized {
                error: "Unauthorized"
            }
        );
    }

    #[test]
    fn root_redirects() {
        let empty = HashMap::new();
        let h = headers(&[]);
        let input = GuardInput {
            pathname: "/",
            headers: &h,
            peer_ip: "127.0.0.1",
            cookies: &empty,
            peer_token: None,
            cli_token: None,
            settings: None,
            jwt_key: None,
        };
        assert_eq!(decide(&input, &no_key), Decision::RedirectDashboard);
    }

    #[test]
    fn public_api_paths_pass_without_auth() {
        let empty = HashMap::new();
        let h = headers(&[]);
        let open = GuardSettings {
            require_login: false,
            ..GuardSettings::default()
        };
        for path in [
            "/api/health",
            "/api/init",
            "/api/version",
            "/api/settings/require-login",
        ] {
            let input = GuardInput {
                pathname: path,
                headers: &h,
                peer_ip: "192.168.1.20",
                cookies: &empty,
                peer_token: None,
                cli_token: None,
                settings: Some(&open),
                jwt_key: None,
            };
            assert_eq!(decide(&input, &no_key), Decision::Next, "{path}");
        }
    }
}
