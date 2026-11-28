//! Port of `src/lib/auth/trustedPeer.js` plus the loopback-host helpers from
//! `src/dashboardGuard.js` (ADR-114).
//!
//! `custom-server.js` generates a 24-byte random hex token per process, stamps it
//! on every request as `x-5r-peer-token`, and overwrites `x-5r-real-ip` from the
//! TCP socket (trusting a loopback proxy's `X-Real-IP`/`X-Forwarded-For` first).
//! Downstream, `dashboardGuard` only believes `x-5r-real-ip` when that token
//! matches. The token is *not* a secret from the user (it travels on every
//! request); it proves the header was stamped by the wrapper rather than supplied
//! by the client, because a bare `next start` never loads the wrapper and cannot
//! produce it.
//!
//! # Why the token is per-process random and never persisted
//!
//! Persisting it would let any client that once saw one request replay it later
//! or across restarts. A fresh value per boot bounds that to the lifetime of the
//! process, and it is only ever compared for equality — never logged, never sent
//! to a provider, never stored in the DB.

use rand::RngCore;

/// The per-process peer token (`FIVEROUTER_PEER_TOKEN`, else the upstream
/// `NINEROUTER_PEER_TOKEN`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerToken(String);

impl PeerToken {
    /// `crypto.randomBytes(24).toString("hex")` — 48 lowercase hex characters.
    pub fn generate() -> Self {
        let mut bytes = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut bytes);
        PeerToken(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    /// Adopt an existing value (e.g. inherited from the environment).
    pub fn from_env_value(value: impl Into<String>) -> Self {
        PeerToken(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Whether a request carries the trusted-peer proof (`hasTrustedPeerHeaders`).
pub fn has_trusted_peer(
    headers: &std::collections::HashMap<String, String>,
    token: Option<&PeerToken>,
) -> bool {
    let Some(token) = token else {
        return false;
    };
    if token.is_empty() {
        return false;
    }
    headers
        .get("x-5r-peer-token")
        .is_some_and(|v| v == token.as_str())
}

/// `isLoopbackHostname(h)` — accepts a Host header, URL hostname or raw socket
/// address, IPv4, IPv6 and the dual-stack `::ffff:` form.
pub fn is_loopback_hostname(h: &str) -> bool {
    let mut name = h.trim().to_lowercase();
    if name.is_empty() {
        return false;
    }
    if let Some(rest) = name.strip_prefix('[') {
        match rest.find(']') {
            Some(end) => name = rest[..end].to_string(),
            None => return false,
        }
    } else if let Some(first) = name.find(':') {
        // Split on the first colon only when there is exactly one — an IPv6
        // literal has several and must not be truncated.
        if name.rfind(':') == Some(first) {
            name.truncate(first);
        }
    }
    if let Some(rest) = name.strip_prefix("::ffff:") {
        name = rest.to_string();
    }
    matches!(name.as_str(), "localhost" | "127.0.0.1" | "::1")
}

/// The peer identity as extracted from the socket and headers, before the guard
/// decides anything. Keeping it explicit is what makes the spoofing tests exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerIdentity {
    /// The TCP peer (`ConnectInfo<SocketAddr>`), e.g. `127.0.0.1` or `0.0.0.0`.
    pub socket_ip: String,
    /// `x-forwarded-for` as received (may be attacker-controlled).
    pub forwarded_for: Option<String>,
    /// `x-real-ip` as received.
    pub real_ip_header: Option<String>,
}

impl PeerIdentity {
    /// The effective client IP the wrapper would stamp, and whether forwarding
    /// headers were present.
    ///
    /// Mirrors `custom-server.js`: a loopback TCP peer is treated as a local
    /// reverse proxy, so the first `X-Real-IP`/`X-Forwarded-For` value wins;
    /// every other peer keeps its socket address no matter what headers say.
    pub fn effective_ip(&self) -> (String, bool) {
        let via_proxy = self.forwarded_for.is_some() || self.real_ip_header.is_some();
        let is_loopback_proxy = is_loopback_hostname(&self.socket_ip);
        let proxy_ip = self
            .real_ip_header
            .clone()
            .or_else(|| {
                self.forwarded_for
                    .as_deref()
                    .map(|xff| xff.split(',').next().unwrap_or("").trim().to_string())
            })
            .filter(|s| !s.is_empty());
        let ip = match (&proxy_ip, is_loopback_proxy) {
            (Some(p), true) => p.clone(),
            _ => self.socket_ip.clone(),
        };
        (ip, via_proxy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn token_is_48_hex_chars() {
        let t = PeerToken::generate();
        assert_eq!(t.as_str().len(), 48);
        assert!(t.as_str().chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t, PeerToken::generate());
    }

    #[test]
    fn trusted_only_when_token_matches() {
        let token = PeerToken::from_env_value("abc");
        let mut h = HashMap::new();
        h.insert("x-5r-peer-token".to_string(), "abc".to_string());
        assert!(has_trusted_peer(&h, Some(&token)));
        h.insert("x-5r-peer-token".to_string(), "nope".to_string());
        assert!(!has_trusted_peer(&h, Some(&token)));
        assert!(!has_trusted_peer(&h, None));
    }

    #[test]
    fn forwarded_headers_only_trusted_from_a_loopback_socket() {
        let loopback_proxy = PeerIdentity {
            socket_ip: "127.0.0.1".into(),
            forwarded_for: Some("8.8.8.8, 10.0.0.1".into()),
            real_ip_header: None,
        };
        assert_eq!(loopback_proxy.effective_ip(), ("8.8.8.8".to_string(), true));

        let direct = PeerIdentity {
            socket_ip: "192.168.1.20".into(),
            forwarded_for: Some("127.0.0.1".into()),
            real_ip_header: None,
        };
        // The spoof is ignored: the socket address wins.
        assert_eq!(direct.effective_ip(), ("192.168.1.20".to_string(), true));

        let clean = PeerIdentity {
            socket_ip: "192.168.1.20".into(),
            forwarded_for: None,
            real_ip_header: None,
        };
        assert_eq!(clean.effective_ip(), ("192.168.1.20".to_string(), false));
    }

    #[test]
    fn real_ip_header_beats_forwarded_for() {
        let p = PeerIdentity {
            socket_ip: "127.0.0.1".into(),
            forwarded_for: Some("1.1.1.1".into()),
            real_ip_header: Some("2.2.2.2".into()),
        };
        assert_eq!(p.effective_ip().0, "2.2.2.2");
    }

    #[test]
    fn ipv6_forms() {
        assert!(is_loopback_hostname("::1"));
        assert!(is_loopback_hostname("[::1]:20128"));
        assert!(is_loopback_hostname("::ffff:127.0.0.1"));
        assert!(!is_loopback_hostname("::ffff:7f00:1")); // hex dual-stack form is not normalized
        assert!(!is_loopback_hostname("fe80::1"));
    }
}
