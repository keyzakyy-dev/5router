//! `proxyAwareFetch(url, init, proxyOptions)` for the usage lane.
//!
//! The source routes every `open-sse/services/usage/*` request through
//! `proxyFetch.js`, which resolves a **per-connection** proxy from
//! `resolveConnectionProxyConfig(providerSpecificData)` and applies it to each
//! hop. The Rust lane used one shared client, so a connection bound to a proxy
//! pool left over the host's own address. This module restores the contract.
//!
//! | JS | Rust |
//! |---|---|
//! | `resolveConnectionProxyConfig(psd)` | `chat::accounts::resolve_connection_proxy_config` (already ported) |
//! | `resolveConnectionProxyUrl(url, opts)` | [`ProxyOptions::resolve_for`] |
//! | `shouldBypassByNoProxy(url, noProxy)` | [`should_bypass_by_no_proxy`] |
//! | `normalizeProxyUrl` | [`normalize_proxy_url`] |
//! | the `vercelRelayUrl` branch | [`ProxyOptions::relay_target`] |
//! | `strictProxy` fail-hard rules | [`ProxyOptions::client`] |
//!
//! # What is deliberately **not** mirrored
//!
//! `proxyFetch.js` also honours `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` and
//! `NO_PROXY` from the environment when no connection proxy is configured. That
//! is process-global, not per-connection, and `reqwest`'s default client already
//! reads those variables (`auto_sys_proxy`). Re-implementing it here would only
//! risk disagreeing with the client the rest of the server uses.
//!
//! # Strictness
//!
//! The usage route forces `strictProxy: false` before calling a handler
//! (`usage/[connectionId]/route.js`: "so quota/refresh fall back to direct on
//! failure"). The exported constructor keeps that as the default and
//! [`ProxyOptions::strict`] stays available for the executor lane, which does
//! honour it.

use serde_json::Value;

use crate::state::AppState;

/// The `proxyOptions` object every usage handler receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyOptions {
    pub enabled: bool,
    pub url: String,
    pub no_proxy: String,
    /// Vercel/Cloudflare/Deno/Netlify relay base URL, when the pool is a relay.
    pub relay_url: String,
    pub strict: bool,
}

impl Default for ProxyOptions {
    /// The source's "none" shape: nothing enabled, nothing strict.
    fn default() -> Self {
        ProxyOptions {
            enabled: false,
            url: String::new(),
            no_proxy: String::new(),
            relay_url: String::new(),
            strict: false,
        }
    }
}

impl ProxyOptions {
    /// Build from a resolved `resolveConnectionProxyConfig` object.
    ///
    /// `strict` is taken from the config only when `honour_strict` is set; the
    /// usage route passes `false`, exactly as the source's route does.
    pub fn from_config(config: &Value, honour_strict: bool) -> Self {
        let text = |key: &str| {
            config
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        ProxyOptions {
            enabled: config
                .get("connectionProxyEnabled")
                .and_then(Value::as_bool)
                == Some(true),
            url: text("connectionProxyUrl"),
            no_proxy: text("connectionNoProxy"),
            relay_url: text("vercelRelayUrl"),
            strict: honour_strict
                && config.get("strictProxy").and_then(Value::as_bool) == Some(true),
        }
    }

    /// The option object for `/api/usage/{id}`: resolve from the connection's
    /// `providerSpecificData`, then force `strictProxy: false` as the route does.
    pub fn for_usage_route(state: &AppState, provider_specific_data: Option<&Value>) -> Self {
        let psd = provider_specific_data
            .cloned()
            .unwrap_or_else(|| Value::Null);
        let config = crate::chat::accounts::resolve_connection_proxy_config(state, &psd);
        Self::from_config(&config, false)
    }

    /// The chat lane's options: `chatCore.handleChatCore` builds these from the
    /// connection and honours the pool's own `strictProxy`; the `proxyPoolId` it
    /// also passes is only read by `proxyIntended`.
    pub fn for_executor(state: &AppState, provider_specific_data: Option<&Value>) -> Self {
        let psd = provider_specific_data
            .cloned()
            .unwrap_or_else(|| Value::Null);
        let config = crate::chat::accounts::resolve_connection_proxy_config(state, &psd);
        Self::from_config(&config, true)
    }

    /// `resolveConnectionProxyUrl(targetUrl, proxyOptions)` — the proxy to use
    /// for **this** target, or `None` for a direct request.
    pub fn resolve_for(&self, target_url: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let raw = normalize_proxy_url(&self.url)?;
        if !self.no_proxy.is_empty() && should_bypass_by_no_proxy(target_url, &self.no_proxy) {
            return None;
        }
        Some(raw)
    }

    /// Whether a proxy was *intended* even if none resolved — the source's
    /// `proxyIntended` guard before the strict refusal.
    pub fn proxy_intended(&self) -> bool {
        self.enabled || !self.url.trim().is_empty()
    }

    /// `vercelRelayUrl` branch: the URL the request really goes to, plus the two
    /// relay headers. `None` when this connection uses no relay.
    pub fn relay_target(&self, target_url: &str) -> Option<(String, Vec<(String, String)>)> {
        let relay = normalize_string(&self.relay_url)?;
        let parsed = url_parts(target_url)?;
        let headers = vec![
            ("x-relay-target".to_string(), parsed.origin),
            ("x-relay-path".to_string(), parsed.path_with_query),
        ];
        Some((relay, headers))
    }

    /// [`ProxyOptions::client`] with redirects refused — Bedrock's `redirect:
    /// "error"` in the source. Following one would replay the body and the
    /// signed `x-amz-security-token` at whatever origin the redirect names.
    ///
    /// `Ok(None)` means a direct request is right and the caller may reuse its
    /// own no-redirect client; a proxy is always a fresh client.
    pub fn client_no_redirect(&self, target_url: &str) -> Result<Option<reqwest::Client>, String> {
        let Some(proxy_url) = self.resolve_for(target_url) else {
            if self.strict && self.proxy_intended() {
                return Err(
                    "[ProxyFetch] Proxy required but none resolved (strictProxy=true)".into(),
                );
            }
            return Ok(None);
        };
        let proxy = reqwest::Proxy::all(&proxy_url).map_err(|e| e.to_string());
        match proxy.and_then(|proxy| {
            reqwest::Client::builder()
                .proxy(proxy)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())
        }) {
            Ok(client) => Ok(Some(client)),
            Err(e) => {
                if self.strict {
                    return Err(format!(
                        "[ProxyFetch] Proxy required but failed (strictProxy=true): {e}"
                    ));
                }
                Ok(None)
            }
        }
    }

    /// A client for one request. `Ok(None)` means "use the shared client".
    ///
    /// Ports `proxyAwareFetch`'s three failure behaviours:
    /// * an unusable proxy fails hard under `strictProxy` (never leave direct);
    /// * otherwise it falls back to a direct request with a warning;
    /// * a configured-but-unresolved proxy under `strictProxy` refuses, because
    ///   reaching that point means the request would leak the host's address.
    pub fn client(&self, target_url: &str) -> Result<Option<reqwest::Client>, String> {
        let Some(proxy_url) = self.resolve_for(target_url) else {
            if self.strict && self.proxy_intended() {
                return Err(
                    "[ProxyFetch] Proxy required but none resolved (strictProxy=true)".into(),
                );
            }
            return Ok(None);
        };
        match build_proxy_client(&proxy_url) {
            Ok(client) => Ok(Some(client)),
            Err(e) => {
                if self.strict {
                    return Err(format!(
                        "[ProxyFetch] Proxy required but failed (strictProxy=true): {e}"
                    ));
                }
                // Fall back to a direct request, as the source does.
                Ok(None)
            }
        }
    }
}

/// The client a usage handler should use for one hop.
pub struct ConnectionHttp {
    pub client: reqwest::Client,
    /// Relay headers to merge in, when this connection is a relay pool.
    pub relay: Option<RelayTarget>,
    /// A `strictProxy` refusal to re-raise on every attempt instead of going
    /// direct (`proxyFetch.js` throws rather than leaking the host address).
    refusal: Option<String>,
}

pub struct RelayTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

impl ConnectionHttp {
    /// Resolve the transport for `url`, or the source's error message.
    pub fn for_url(
        state: &AppState,
        proxy: &ProxyOptions,
        url: &str,
    ) -> Result<ConnectionHttp, String> {
        if let Some((relay, headers)) = proxy.relay_target(url) {
            return Ok(ConnectionHttp {
                client: state.http.clone(),
                relay: Some(RelayTarget {
                    url: relay,
                    headers,
                }),
                refusal: None,
            });
        }
        let dedicated = proxy.client(url)?;
        Ok(ConnectionHttp {
            client: dedicated.unwrap_or_else(|| state.http.clone()),
            relay: None,
            refusal: None,
        })
    }

    /// The chat lane's transport for one connection: a relay pool rewrites every
    /// attempt, a plain pool swaps the client, and `strictProxy` refuses rather
    /// than leaking (`Err` propagates as `ExecuteError::Transport`).
    pub fn for_executor(state: &AppState, proxy: &ProxyOptions) -> ConnectionHttp {
        // A relay pool routes regardless of the target, so resolve against an
        // absent URL: the per-attempt headers are computed inside `for_url`.
        if let Some(relay) = normalize_string(&proxy.relay_url) {
            return ConnectionHttp {
                client: state.http.clone(),
                relay: Some(RelayTarget {
                    url: relay,
                    headers: Vec::new(),
                }),
                refusal: None,
            };
        }
        match proxy.client("") {
            Ok(Some(client)) => ConnectionHttp {
                client,
                relay: None,
                refusal: None,
            },
            Ok(None) => ConnectionHttp {
                client: state.http.clone(),
                relay: None,
                refusal: None,
            },
            // Keep the refusal: `for_url` re-raises it per attempt so the
            // executor reports a transport failure instead of going direct.
            Err(message) => ConnectionHttp {
                client: state.http.clone(),
                relay: None,
                refusal: Some(message),
            },
        }
    }
}

fn build_proxy_client(proxy_url: &str) -> Result<reqwest::Client, String> {
    let proxy = reqwest::Proxy::all(proxy_url).map_err(|e| e.to_string())?;
    reqwest::Client::builder()
        .proxy(proxy)
        .build()
        .map_err(|e| e.to_string())
}

/// `normalizeString(v)` — trimmed string or `None` when empty/absent.
fn normalize_string(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// `normalizeProxyUrl` — accept a bare `host:port` by prefixing `http://`.
pub fn normalize_proxy_url(raw: &str) -> Option<String> {
    let input = normalize_string(raw)?;
    if is_absolute_url(&input) {
        return Some(input);
    }
    Some(format!("http://{input}"))
}

/// `new URL(s)` succeeds.
///
/// WHATWG is looser than RFC 3986 here and the source depends on it:
/// `new URL("localhost:8080")` parses `localhost` as a **scheme**, so
/// `normalizeProxyUrl` leaves it alone and `reqwest` then fails on it. The rule
/// that matches: everything before the first `:` is a valid scheme token
/// (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`) and something follows it.
/// A bare `host:port` whose host starts with a digit (`127.0.0.1:7890`) is not
/// a scheme and does get the `http://` prefix, exactly as the oracle does.
fn is_absolute_url(value: &str) -> bool {
    let Some((scheme, _rest)) = value.split_once(':') else {
        return false;
    };
    scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `shouldBypassByNoProxy(targetUrl, noProxyValue)` — the source's matcher:
/// `*`, a leading-dot suffix, or a bare host (with any subdomain).
pub fn should_bypass_by_no_proxy(target_url: &str, no_proxy_value: &str) -> bool {
    if normalize_string(no_proxy_value).is_none() {
        return false;
    }
    let Some(hostname) = url_parts(target_url).map(|p| p.hostname) else {
        return false;
    };
    let hostname = hostname.to_lowercase();
    // `noProxy.split(",")` — an empty segment is dropped **after** trimming,
    // and a trailing comma therefore adds nothing.
    no_proxy_value
        .split(',')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .any(|pattern| {
            if pattern == "*" {
                return true;
            }
            if let Some(suffix) = pattern.strip_prefix('.') {
                return hostname.ends_with(&pattern) || hostname == suffix;
            }
            hostname == pattern || hostname.ends_with(&format!(".{pattern}"))
        })
}

/// The two `vercelRelayUrl` headers for one target, without needing a pool:
/// `(x-relay-target, x-relay-path)`. Crosscheck seam for the normalisation
/// `relay_target` applies.
pub fn relay_headers_for(target_url: &str) -> Option<(String, String)> {
    let parsed = url_parts(target_url)?;
    Some((parsed.origin, parsed.path_with_query))
}

struct UrlParts {
    origin: String,
    hostname: String,
    path_with_query: String,
}

/// The slice of `new URL(s)` the two helpers above read. Returns `None` for an
/// unparseable URL, which the source's `try/catch` treats the same way.
///
/// WHATWG normalisation is mirrored, because the relay headers carry these
/// exact strings: the scheme and host are lowercased, a default port (`443` for
/// `https`, `80` for `http`) is dropped from the origin, userinfo is removed,
/// and an empty `pathname` becomes `/`. JS reads `protocol//host` for
/// `x-relay-target` and `pathname + search` for `x-relay-path`.
fn url_parts(raw: &str) -> Option<UrlParts> {
    let (scheme, rest) = raw.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    // Drop userinfo (`user:pass@`) the way `URL.hostname` does.
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            (host, Some(port))
        }
        _ => (host_port, None),
    };
    if host.is_empty() {
        return None;
    }
    let hostname = host.to_ascii_lowercase();
    // `URL.host` never shows the scheme's default port; `URL.hostname` never
    // shows a port at all.
    let default_port = match scheme.as_str() {
        "https" => Some("443"),
        "http" => Some("80"),
        _ => None,
    };
    let host = match port {
        Some(port) if Some(port) != default_port => format!("{hostname}:{port}"),
        _ => hostname.clone(),
    };
    // `new URL("https://a.example").pathname` is `/`, and so is one whose only
    // suffix is a query.
    let path_and_query = path.split('#').next().unwrap_or("");
    let path_with_query = if path_and_query.starts_with('/') {
        path_and_query.to_string()
    } else {
        format!("/{path_and_query}")
    };
    Some(UrlParts {
        origin: format!("{scheme}://{host}"),
        hostname,
        path_with_query,
    })
}

/// The chat lane's transport: `chatCore.js` hands every executor the same
/// `proxyOptions` it built from the connection, so `execute_shaped_via` resolves
/// each attempt through this and never leaves over the host address when the
/// connection is bound to a pool or a relay.
impl executor_runtime::Transport for ConnectionHttp {
    fn for_url(&self, url: &str) -> Result<executor_runtime::AttemptTransport, String> {
        if let Some(message) = &self.refusal {
            return Err(message.clone());
        }
        match &self.relay {
            Some(relay) => {
                // The headers are `new URL(...)` of *this* attempt's target, so a
                // fallback URL gets its own pair rather than the first one's.
                let (origin, path) = match url_parts(url) {
                    Some(parsed) => (parsed.origin, parsed.path_with_query),
                    None => (String::new(), String::new()),
                };
                Ok(executor_runtime::AttemptTransport {
                    client: self.client.clone(),
                    url: relay.url.clone(),
                    extra_headers: vec![
                        ("x-relay-target".to_string(), origin),
                        ("x-relay-path".to_string(), path),
                    ],
                })
            }
            None => {
                // Tests pin the runtime host; production passes the URL
                // through unchanged. A relay ignores it, since the request
                // really goes to the relay origin.
                #[cfg(any(test, feature = "test-hooks"))]
                let url = &crate::test_hooks::chat_host_url(url).unwrap_or_else(|| url.to_string());
                #[cfg(not(any(test, feature = "test-hooks")))]
                let url = &url.to_string();
                Ok(executor_runtime::AttemptTransport {
                    client: self.client.clone(),
                    url: url.clone(),
                    extra_headers: Vec::new(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_proxy_matches_the_sources_three_shapes() {
        // `*` matches everything.
        assert!(should_bypass_by_no_proxy("https://a.example/x", "*"));
        // A leading dot is a suffix match.
        assert!(should_bypass_by_no_proxy("https://a.example/x", ".example"));
        assert!(should_bypass_by_no_proxy("https://example/x", ".example"));
        assert!(!should_bypass_by_no_proxy(
            "https://notexample/x",
            ".example"
        ));
        // A bare host also matches subdomains, but not a partial suffix.
        assert!(should_bypass_by_no_proxy("https://a.example/x", "example"));
        assert!(!should_bypass_by_no_proxy(
            "https://badexample/x",
            "example"
        ));
        // Case is folded both ways.
        assert!(should_bypass_by_no_proxy(
            "https://API.Example/x",
            "example"
        ));
        // An empty list never bypasses.
        assert!(!should_bypass_by_no_proxy("https://a.example/x", " , "));
        // An unparseable target is a miss, as the source's catch is.
        assert!(!should_bypass_by_no_proxy("not a url", "*"));
    }

    #[test]
    fn no_proxy_reads_only_the_hostname() {
        // A path that looks like a pattern must not match.
        assert!(!should_bypass_by_no_proxy(
            "https://a.example/example",
            "example.org"
        ));
        // userinfo is not part of the hostname.
        assert!(should_bypass_by_no_proxy(
            "https://user:pw@a.example:8443/x",
            "a.example"
        ));
    }

    #[test]
    fn a_bare_host_port_proxy_gains_a_scheme() {
        assert_eq!(
            normalize_proxy_url(" 127.0.0.1:7890 "),
            Some("http://127.0.0.1:7890".into())
        );
        assert_eq!(
            normalize_proxy_url("socks5://127.0.0.1:1080"),
            Some("socks5://127.0.0.1:1080".into())
        );
        assert_eq!(normalize_proxy_url("   "), None);
    }

    /// WHATWG parses `localhost:8080` as scheme `localhost`, so the source
    /// leaves it untouched — and `reqwest` then rejects it. Mirrored, not
    /// "fixed": a wrong proxy URL must fail the same way in both.
    #[test]
    fn whatwg_scheme_shapes_are_left_alone() {
        assert_eq!(
            normalize_proxy_url("localhost:8080"),
            Some("localhost:8080".into())
        );
        assert_eq!(normalize_proxy_url("p:1/path"), Some("p:1/path".into()));
        assert_eq!(normalize_proxy_url("p:"), Some("p:".into()));
        assert_eq!(normalize_proxy_url("http://p:1"), Some("http://p:1".into()));
        // Not a scheme: no colon, or the host starts with a digit.
        assert_eq!(normalize_proxy_url("p"), Some("http://p".into()));
        assert_eq!(normalize_proxy_url("p/q:1"), Some("http://p/q:1".into()));
    }

    #[test]
    fn a_disabled_connection_never_resolves_a_proxy() {
        let options = ProxyOptions {
            enabled: false,
            url: "http://p:1".into(),
            ..Default::default()
        };
        assert_eq!(options.resolve_for("https://vendor.example/x"), None);
        // ... and thus never trips the strict refusal.
        assert!(options
            .client("https://vendor.example/x")
            .unwrap()
            .is_none());
    }

    #[test]
    fn no_proxy_suppresses_the_connection_proxy() {
        let options = ProxyOptions {
            enabled: true,
            url: "http://p:1".into(),
            no_proxy: "vendor.example".into(),
            ..Default::default()
        };
        assert_eq!(options.resolve_for("https://vendor.example/x"), None);
        assert_eq!(
            options.resolve_for("https://api.other.example/x"),
            Some("http://p:1".into())
        );
    }

    #[test]
    fn the_usage_route_shape_forces_strict_off() {
        let config = json!({
            "connectionProxyEnabled": true,
            "connectionProxyUrl": "http://p:1",
            "connectionNoProxy": "",
            "vercelRelayUrl": "",
            "strictProxy": true,
        });
        // The route's own object: `strictProxy: false`, verbatim.
        let route = ProxyOptions::from_config(&config, false);
        assert!(!route.strict);
        assert!(route.enabled);
        // The executor lane keeps the pool's setting.
        assert!(ProxyOptions::from_config(&config, true).strict);
    }

    #[test]
    fn a_strict_connection_with_nothing_resolved_refuses() {
        let options = ProxyOptions {
            enabled: true,
            url: String::new(),
            strict: true,
            ..Default::default()
        };
        let err = options.client("https://vendor.example/x").unwrap_err();
        assert!(err.contains("none resolved"));
    }

    #[test]
    fn a_strict_connection_with_nothing_configured_still_works() {
        // The source gates on `proxyIntended`: strict alone is not a demand.
        let options = ProxyOptions {
            strict: true,
            ..Default::default()
        };
        assert!(options
            .client("https://vendor.example/x")
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_strict_connection_with_an_unusable_proxy_fails_hard() {
        let options = ProxyOptions {
            enabled: true,
            url: "not a url at all:/".into(),
            strict: true,
            ..Default::default()
        };
        let err = options.client("https://vendor.example/x").unwrap_err();
        assert!(err.contains("Proxy required but failed"));
    }

    #[test]
    fn a_non_strict_connection_falls_back_to_direct() {
        let options = ProxyOptions {
            enabled: true,
            url: "not a url at all:/".into(),
            strict: false,
            ..Default::default()
        };
        assert!(options
            .client("https://vendor.example/x")
            .unwrap()
            .is_none());
    }

    #[test]
    fn a_relay_target_rewrites_the_url_and_adds_the_two_headers() {
        let options = ProxyOptions {
            relay_url: "https://relay.example".into(),
            ..Default::default()
        };
        let (url, headers) = options
            .relay_target("https://vendor.example/v1/x?q=1")
            .expect("relay");
        assert_eq!(url, "https://relay.example");
        assert_eq!(
            headers,
            vec![
                (
                    "x-relay-target".to_string(),
                    "https://vendor.example".to_string()
                ),
                ("x-relay-path".to_string(), "/v1/x?q=1".to_string()),
            ]
        );
    }

    /// The header values are `new URL(...)` normalisations, not the raw string:
    /// pinned from `node -e 'new URL(...)'` on this machine.
    #[test]
    fn relay_headers_are_whatwg_normalized() {
        let options = ProxyOptions {
            relay_url: "https://relay.example".into(),
            ..Default::default()
        };
        let cases = [
            (
                "https://api.groq.com/openai/v1/models",
                "https://api.groq.com",
                "/openai/v1/models",
            ),
            ("https://a.example", "https://a.example", "/"),
            ("https://a.example?q=1", "https://a.example", "/?q=1"),
            (
                "https://api.groq.com:8443/x?y=1#f",
                "https://api.groq.com:8443",
                "/x?y=1",
            ),
            (
                "https://user:pw@a.example:8443/x",
                "https://a.example:8443",
                "/x",
            ),
            // Default ports are dropped; scheme and host are lowercased.
            ("https://a.example:443/x", "https://a.example", "/x"),
            ("http://a.example:80/x", "http://a.example", "/x"),
            ("https://A.Example/x", "https://a.example", "/x"),
            ("HTTPS://a.example/x", "https://a.example", "/x"),
        ];
        for (target, expected_origin, expected_path) in cases {
            let (_, headers) = options.relay_target(target).expect("relay");
            assert_eq!(headers[0].1, expected_origin, "origin for {target}");
            assert_eq!(headers[1].1, expected_path, "path for {target}");
        }
    }

    #[test]
    fn no_relay_configured_means_no_rewrite() {
        let options = ProxyOptions::default();
        assert!(options.relay_target("https://vendor.example/x").is_none());
    }
}
