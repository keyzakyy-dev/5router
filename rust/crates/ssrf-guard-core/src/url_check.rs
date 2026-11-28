//! URL parsing and hostname blocklist checks.

use crate::{ip, DnsLookup};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedUrl {
    InvalidUrl,
    InternalHost,
    ResolvesToInternal,
}

impl std::fmt::Display for BlockedUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => "Invalid URL",
            Self::InternalHost => "Blocked URL: internal host",
            Self::ResolvesToInternal => "Blocked URL: hostname resolves to an internal host",
        })
    }
}
impl std::error::Error for BlockedUrl {}

pub const BLOCKED_HOSTNAMES: &[&str] = &["localhost", "ip6-localhost", "ip6-loopback"];
pub const BLOCKED_SUFFIXES: &[&str] = &[".internal", ".local", ".localhost"];

pub fn normalize_host(hostname: &str) -> String {
    hostname
        .to_ascii_lowercase()
        .trim_end_matches('.')
        .to_string()
}

pub fn is_blocked_host(host: &str) -> bool {
    let host = normalize_host(host);
    BLOCKED_HOSTNAMES.contains(&host.as_str())
        || BLOCKED_SUFFIXES.iter().any(|s| host.ends_with(s))
        || ip::is_blocked_ipv4(&host)
        || (host.contains(':')
            && ip::parse_ipv6_to_groups(host.trim_matches(&['[', ']'][..]))
                .is_some_and(ip::is_blocked_ipv6_groups))
}

/// Minimal WHATWG-shaped absolute URL host extractor. URLs reaching the SSRF
/// boundary are absolute HTTP(S) URLs; reject malformed/no-authority forms.
pub fn hostname_of(raw: &str) -> Result<String, BlockedUrl> {
    let (_, rest) = raw.split_once("://").ok_or(BlockedUrl::InvalidUrl)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(BlockedUrl::InvalidUrl);
    }
    let authority = authority
        .rsplit_once('@')
        .map(|(_, x)| x)
        .unwrap_or(authority);
    if authority.starts_with('[') {
        let end = authority.find(']').ok_or(BlockedUrl::InvalidUrl)?;
        return Ok(normalize_host(&authority[1..end]));
    }
    Ok(normalize_host(
        authority
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(authority),
    ))
}

pub fn literal_check_blocks(raw: &str) -> Result<bool, BlockedUrl> {
    let host = hostname_of(raw)?;
    if is_blocked_host(&host) {
        return Err(BlockedUrl::InternalHost);
    }
    Ok(false)
}

pub fn assert_public_url(raw: &str) -> Result<(), BlockedUrl> {
    literal_check_blocks(raw).map(|_| ())
}

pub fn assert_public_url_resolved_with(raw: &str, dns: &dyn DnsLookup) -> Result<(), BlockedUrl> {
    literal_check_blocks(raw)?;
    let host = hostname_of(raw)?;
    if ip::ipv4_to_int(&host).is_some() || host.contains(':') {
        return Ok(());
    }
    if ip::any_blocked(&dns.lookup(&host)) {
        return Err(BlockedUrl::ResolvesToInternal);
    }
    Ok(())
}
