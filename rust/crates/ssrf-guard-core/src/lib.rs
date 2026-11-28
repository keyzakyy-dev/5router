//! Port of `src/shared/utils/ssrfGuard.js` (ADR-122).
//!
//! Three layers, each closing a distinct bypass class:
//!
//! 1. [`assert_public_url`] — synchronous literal-IP/hostname checks. Cheap, and
//!    rejects obviously-bad input at request-build time.
//! 2. [`assert_public_url_resolved`] — adds DNS so a hostname that merely
//!    *resolves* to a private/loopback/metadata address (nip.io/sslip.io
//!    wildcard DNS, or an attacker's domain pointed at 127.0.0.1) is rejected too.
//! 3. [`fetch_public`] — fetch with manual redirect handling so a validated public
//!    URL cannot 30x its way to an internal target: every hop is re-validated.
//!
//! # Why the IPv6 checks parse into groups
//!
//! The source's own history records this as a *correctness* bug, not a missing
//! check: an earlier version pattern-matched the text `::ffff:a.b.c.d`, while
//! WHATWG URL parsing normalizes the same address to `::ffff:7f00:1`. Textual
//! matching can therefore be bypassed by writing the address a different way.
//! Parsing to eight 16-bit groups and reasoning about the numeric value — as the
//! source does now — makes every representation behave identically. That rule is
//! preserved here verbatim.
//!
//! # Trailing dots
//!
//! `"localhost."` is the same host as `"localhost"` (a trailing dot marks an
//! FQDN), so [`normalize_host`] strips trailing dots before every comparison. This
//! was a real bypass in the source before it was fixed, and the normalization is
//! kept.
//!
//! # What is not here
//!
//! `fetch_public` needs an HTTP client; it lives in the server/executor layer and
//! uses [`assert_public_url_resolved_async`] for each hop. This crate is the
//! validation logic and stays free of I/O except the injected resolver.

pub mod ip;
pub mod url_check;

pub use ip::{
    ipv4_to_int, is_blocked_ipv4, is_blocked_ipv4_int, is_blocked_ipv6_groups, parse_ipv6_to_groups,
};
pub use url_check::{
    assert_public_url, assert_public_url_resolved_with, is_blocked_host, normalize_host, BlockedUrl,
};

use std::future::Future;
use std::pin::Pin;

/// A DNS resolver, injected so the sync validation stays testable without
/// network access. `None` behaves as the source's `catch` branch: a resolution
/// failure is not an SSRF signal by itself.
pub trait DnsLookup {
    fn lookup(&self, host: &str) -> Vec<String>;
}

/// A lookup that resolves nothing (tests, and the "resolution failed" path).
pub struct NoDns;

impl DnsLookup for NoDns {
    fn lookup(&self, _host: &str) -> Vec<String> {
        Vec::new()
    }
}

/// The same rule as [`assert_public_url_resolved_with`], but over an async
/// lookup. The server uses this for each redirect hop of `fetchPublic`.
pub async fn assert_public_url_resolved_async<F, Fut>(
    url: &str,
    lookup: F,
) -> Result<(), BlockedUrl>
where
    F: FnOnce(String) -> Fut,
    Fut: Future<Output = Vec<String>>,
{
    // Layer 1 runs first and is synchronous; if it already decides, the lookup
    // is not even attempted (the source's early return).
    if url_check::literal_check_blocks(url)? {
        return Ok(());
    }
    let host = url_check::hostname_of(url)?;
    let addresses = lookup(host.clone()).await;
    if ip::any_blocked(&addresses) {
        return Err(BlockedUrl::ResolvesToInternal);
    }
    Ok(())
}

/// A future-yielding alias used by callers that box their resolver.
pub type BoxLookupFuture<'a> = Pin<Box<dyn Future<Output = Vec<String>> + Send + 'a>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_ranges_match_the_source_table() {
        // 0.0.0.0/8, 10/8, 100.64/10, 127/8, 169.254/16, 172.16/12, 192.168/16
        for blocked in [
            "0.0.0.1",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.5.5",
            "192.168.1.1",
        ] {
            assert!(is_blocked_ipv4(blocked), "{blocked} must be blocked");
        }
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "11.0.0.1",
            "172.32.0.1",
            "192.169.0.1",
        ] {
            assert!(!is_blocked_ipv4(public), "{public} must be allowed");
        }
    }

    #[test]
    fn ipv6_textual_forms_agree() {
        // The two spellings of the same IPv4-mapped loopback must both block.
        for s in [
            "::ffff:127.0.0.1",
            "::ffff:7f00:1",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
        ] {
            assert!(
                is_blocked_ipv6_groups(parse_ipv6_to_groups(s).unwrap()),
                "{s}"
            );
        }
        assert!(!is_blocked_ipv6_groups(
            parse_ipv6_to_groups("2606:4700::1111").unwrap()
        ));
    }

    #[test]
    fn trailing_dot_is_not_a_bypass() {
        assert!(assert_public_url("http://localhost./x").is_err());
        assert!(assert_public_url("http://127.0.0.1./x").is_err());
    }

    #[test]
    fn literal_hosts_are_rejected_synchronously() {
        for bad in [
            "http://localhost:20128/api",
            "http://127.0.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/",
            "http://foo.internal/",
            "http://x.local/",
        ] {
            assert!(assert_public_url(bad).is_err(), "{bad} must be blocked");
        }
        for good in ["https://api.openai.com/v1", "https://1.1.1.1/x"] {
            assert!(assert_public_url(good).is_ok(), "{good} must pass");
        }
    }

    #[test]
    fn a_resolving_private_host_is_rejected() {
        struct Fixed(Vec<&'static str>);
        impl DnsLookup for Fixed {
            fn lookup(&self, _host: &str) -> Vec<String> {
                self.0.iter().map(|s| s.to_string()).collect()
            }
        }
        let bad = Fixed(vec!["127.0.0.1"]);
        assert!(assert_public_url_resolved_with("https://evil.example/x", &bad).is_err());
        let good = Fixed(vec!["93.184.216.34"]);
        assert!(assert_public_url_resolved_with("https://evil.example/x", &good).is_ok());
        // Resolution failure is not an SSRF signal.
        assert!(assert_public_url_resolved_with("https://evil.example/x", &NoDns).is_ok());
    }
}
