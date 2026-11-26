//! Transport-independent half of `fetchImageAsBase64`
//! (`open-sse/translator/concerns/image.js`) — ADR-055.
//!
//! # Why this shape
//!
//! The function is a *sequence* of security checks around one network call:
//!
//! 1. scheme gate (`http://` / `https://` only),
//! 2. URL parse,
//! 3. hostname resolve, every record must be public ([`is_private_ip`]),
//! 4. connect pinned to the first validated address (TOCTOU fix),
//! 5. `redirect: "manual"` — a public URL must not redirect to a private one,
//! 6. stream read with a hard byte cap,
//! 7. magic-byte verification, base64 encoding.
//!
//! Steps 1, 2, 3, 6 and 7 are pure. Step 4 and 5 are properties of *how* the
//! request is issued, so they cannot be expressed as a pure function — but they
//! can be expressed as a **contract on the transport**, which is what
//! [`fetch_image_as_base64`] takes. A caller that supplies a transport which
//! follows redirects internally would silently weaken the guard, so the trait
//! documents the requirement and [`FetchRequest`] carries the pinned address and
//! `follow_redirects: false` explicitly rather than leaving them implicit.
//!
//! This is deliberately **not** a full port: no DNS resolver and no HTTP client
//! live here. `reqwest`/`tokio` are not workspace dependencies yet (ADR-055), and
//! adding them for one call site would put an async runtime in a pure crate.

use serde_json::Value;

use crate::concerns::image::{detect_image_mime, is_private_ip};

/// `MAX_IMAGE_BYTES` default when the caller passes no `maxBytes`.
pub const MAX_IMAGE_BYTES: i64 = config_core::media::MAX_IMAGE_BYTES;
/// `FETCH_TIMEOUT_MS` default when the caller passes no `timeoutMs`.
pub const FETCH_TIMEOUT_MS: i64 = config_core::media::FETCH_TIMEOUT_MS;

/// What the transport must do for a request to be safe. Built only by
/// [`plan_fetch`], so a transport can never be asked for an unpinned or
/// redirect-following fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRequest {
    pub url: String,
    /// The address the connection must be pinned to. `None` only when the
    /// hostname parsed but resolution was skipped — see [`plan_fetch`], which
    /// never produces that.
    pub pinned: Option<PinnedAddress>,
    /// Always `false`: `redirect: "manual"`. A redirect is a failure, not a
    /// hop to follow.
    pub follow_redirects: bool,
    pub timeout_ms: i64,
    pub max_bytes: i64,
}

/// One resolved record, as `dns.lookup(hostname, { all: true })` returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedAddress {
    pub address: String,
    /// `4` or `6` — the JS `family` field, passed through to the lookup shim.
    pub family: u8,
}

/// Why a fetch was refused before any network call. Every variant maps to the
/// source's `return null`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchRejection {
    /// Falsy or non-`http(s)` URL.
    Scheme,
    /// `new URL(...)` threw.
    Unparseable,
    /// The host is on the blocked list.
    BlockedHost,
    /// Resolution failed, returned nothing, or produced a private address.
    PrivateOrUnresolved,
}

/// The outcome of the pre-flight checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchPlan {
    Go(FetchRequest),
    Refuse(FetchRejection),
}

/// `new URL(s)` for these inputs: absolute `http`/`https` only.
///
/// Returns `(scheme, hostname)` with the hostname lowercased, which is what the
/// source's `url.hostname` yields (WHATWG URL lowercases hosts).
pub fn parse_http_url(url: &str) -> Option<(String, String)> {
    let after_scheme = url
        .strip_prefix("http://")
        .map(|r| ("http", r))
        .or_else(|| url.strip_prefix("https://").map(|r| ("https", r)))?;
    let (scheme, rest) = after_scheme;

    // Stop at the first `/`, `?` or `#` — everything after is path/query.
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return None;
    }
    // Userinfo is stripped by the URL parser; `hostname` never includes it.
    let host_port = match authority.rfind('@') {
        Some(i) => &authority[i + 1..],
        None => authority,
    };
    // IPv6 literals are bracketed; the trailing `:port` applies to them too.
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        let end = stripped.find(']')?;
        &host_port[..end + 2]
    } else {
        match host_port.rfind(':') {
            Some(i)
                if !host_port[i + 1..].is_empty()
                    && host_port[i + 1..].bytes().all(|b| b.is_ascii_digit()) =>
            {
                &host_port[..i]
            }
            _ => host_port,
        }
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme.to_string(), host.to_lowercase()))
}

/// The pure pre-flight of `fetchImageAsBase64`, up to (and including) the
/// decision to pin.
///
/// `resolved` is the transport's answer to `dns.lookup(hostname, {all:true})`:
/// `None` means the lookup threw or the host is blocked, `Some(vec![])` means it
/// returned no records. Both refuse, exactly like the source.
pub fn plan_fetch(
    image_url: Option<&str>,
    resolved: Option<&[PinnedAddress]>,
    timeout_ms: Option<i64>,
    max_bytes: Option<i64>,
) -> FetchPlan {
    // `if (!imageUrl || (!startsWith("http://") && !startsWith("https://")))`
    let Some(image_url) =
        image_url.filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    else {
        return FetchPlan::Refuse(FetchRejection::Scheme);
    };
    let Some((_scheme, hostname)) = parse_http_url(image_url) else {
        return FetchPlan::Refuse(FetchRejection::Unparseable);
    };
    if hostname.is_empty() {
        return FetchPlan::Refuse(FetchRejection::Unparseable);
    }
    // `BLOCKED_HOSTS.has(hostname.toLowerCase())` — checked before resolving.
    if config_core::media::is_blocked_host(&hostname) {
        return FetchPlan::Refuse(FetchRejection::BlockedHost);
    }
    let Some(records) = resolved else {
        return FetchPlan::Refuse(FetchRejection::PrivateOrUnresolved);
    };
    // `!records.length || records.some(r => isPrivateIp(r.address))` — one bad
    // record poisons the whole host (defeats multi-A tricks).
    if records.is_empty() || records.iter().any(|r| is_private_ip(&r.address)) {
        return FetchPlan::Refuse(FetchRejection::PrivateOrUnresolved);
    }

    FetchPlan::Go(FetchRequest {
        url: image_url.to_string(),
        pinned: records.first().cloned(),
        follow_redirects: false,
        timeout_ms: timeout_ms
            .or(Some(FETCH_TIMEOUT_MS))
            .unwrap_or(FETCH_TIMEOUT_MS)
            .max(0),
        max_bytes: max_bytes.unwrap_or(MAX_IMAGE_BYTES).max(0),
    })
}

/// The transport a [`FetchRequest`] is handed to.
///
/// Implementations **must** connect to `request.pinned` (or fail), must not
/// follow redirects, and must stream. A non-2xx response, an empty body, a
/// transport error or the timeout all surface as `None`.
pub trait ImageTransport {
    fn fetch(&self, request: &FetchRequest) -> Option<Vec<u8>>;
}

/// Why a completed fetch produced no image. Every variant is `null` in the
/// source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFailure {
    Refused(FetchRejection),
    Transport,
    /// The byte cap was exceeded. The source also cancels the reader here.
    TooLarge,
    /// No known image signature — a disguised payload.
    NotAnImage,
}

/// `fetchImageAsBase64` — pre-flight, transport, then the byte checks.
///
/// Returns the data URI and mime on success. The `{url, mimeType}` shape of the
/// source is kept as a struct so callers cannot swap the two strings.
///
/// Note the cap check order, copied from the source: bytes are accumulated
/// first and the cap is tested **after** adding a chunk, so a body exactly equal
/// to `max_bytes` is accepted and `max_bytes + 1` is rejected.
pub fn fetch_image_as_base64<T: ImageTransport>(
    transport: &T,
    image_url: Option<&str>,
    resolved: Option<&[PinnedAddress]>,
    timeout_ms: Option<i64>,
    max_bytes: Option<i64>,
) -> Result<FetchedImage, FetchFailure> {
    let plan = plan_fetch(image_url, resolved, timeout_ms, max_bytes);
    let request = match plan {
        FetchPlan::Go(request) => request,
        FetchPlan::Refuse(reason) => return Err(FetchFailure::Refused(reason)),
    };

    let bytes = transport.fetch(&request).ok_or(FetchFailure::Transport)?;

    // The transport streams with the cap; a transport that ignored it is still
    // checked here so the contract holds for any implementation.
    if bytes.len() as i64 > request.max_bytes {
        return Err(FetchFailure::TooLarge);
    }
    let Some(mime_type) = detect_image_mime(&bytes) else {
        return Err(FetchFailure::NotAnImage);
    };
    Ok(FetchedImage {
        url: format!("data:{mime_type};base64,{}", base64_encode(&bytes)),
        mime_type: mime_type.to_string(),
    })
}

/// The `{ url, mimeType }` the source returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedImage {
    pub url: String,
    pub mime_type: String,
}

/// `buf.toString("base64")` — standard alphabet, `=` padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Read a `maxBytes`/`timeoutMs` option the way the source destructures it:
/// `Number` coercion is absent, so only a JSON number counts.
pub fn option_i64(options: Option<&Value>, key: &str) -> Option<i64> {
    options?.get(key)?.as_i64()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn public_records() -> [PinnedAddress; 1] {
        [PinnedAddress {
            address: "93.184.216.34".to_string(),
            family: 4,
        }]
    }

    struct Fixed(Vec<u8>);
    impl ImageTransport for Fixed {
        fn fetch(&self, _r: &FetchRequest) -> Option<Vec<u8>> {
            Some(self.0.clone())
        }
    }
    struct Failing;
    impl ImageTransport for Failing {
        fn fetch(&self, _r: &FetchRequest) -> Option<Vec<u8>> {
            None
        }
    }

    const PNG: [u8; 5] = [0x89, 0x50, 0x4e, 0x47, 0x00];

    #[test]
    fn the_scheme_gate_rejects_everything_else() {
        for url in [
            None,
            Some(""),
            Some("ftp://x/y"),
            Some("file:///etc/passwd"),
            Some("//x/y"),
        ] {
            assert_eq!(
                plan_fetch(url, Some(&public_records()), None, None),
                FetchPlan::Refuse(FetchRejection::Scheme),
                "{url:?}"
            );
        }
    }

    #[test]
    fn blocked_hosts_are_refused_before_resolution() {
        // `resolved` is `None` here, yet the reason must be the host, not the
        // lookup: the source tests the host first.
        assert_eq!(
            plan_fetch(Some("http://localhost/a.png"), None, None, None),
            FetchPlan::Refuse(FetchRejection::BlockedHost)
        );
        assert_eq!(
            plan_fetch(Some("https://169.254.169.254/x"), None, None, None),
            FetchPlan::Refuse(FetchRejection::BlockedHost)
        );
    }

    #[test]
    fn one_private_record_poisons_the_host() {
        let mixed = [
            PinnedAddress {
                address: "93.184.216.34".to_string(),
                family: 4,
            },
            PinnedAddress {
                address: "10.0.0.1".to_string(),
                family: 4,
            },
        ];
        assert_eq!(
            plan_fetch(Some("http://example.com/a.png"), Some(&mixed), None, None),
            FetchPlan::Refuse(FetchRejection::PrivateOrUnresolved)
        );
    }

    #[test]
    fn an_empty_resolution_is_refused() {
        assert_eq!(
            plan_fetch(Some("http://example.com/a.png"), Some(&[]), None, None),
            FetchPlan::Refuse(FetchRejection::PrivateOrUnresolved)
        );
    }

    #[test]
    fn the_request_pins_the_first_record_and_never_follows_redirects() {
        let two = [
            PinnedAddress {
                address: "93.184.216.34".to_string(),
                family: 4,
            },
            PinnedAddress {
                address: "2606:2800:220:1::1".to_string(),
                family: 6,
            },
        ];
        let FetchPlan::Go(request) =
            plan_fetch(Some("https://example.com/a.png"), Some(&two), None, None)
        else {
            panic!("expected a plan");
        };
        assert_eq!(request.pinned, Some(two[0].clone()));
        assert!(!request.follow_redirects);
        assert_eq!(request.timeout_ms, FETCH_TIMEOUT_MS);
        assert_eq!(request.max_bytes, MAX_IMAGE_BYTES);
    }

    #[test]
    fn url_parsing_matches_the_whatwg_host() {
        assert_eq!(
            parse_http_url("https://Example.COM:8443/a?b#c"),
            Some(("https".to_string(), "example.com".to_string()))
        );
        assert_eq!(
            parse_http_url("http://user:pw@host.example/x"),
            Some(("http".to_string(), "host.example".to_string()))
        );
        assert_eq!(
            parse_http_url("http://[2606:2800::1]:443/x"),
            Some(("http".to_string(), "[2606:2800::1]".to_string()))
        );
        assert_eq!(parse_http_url("http:///nohost"), None);
        assert_eq!(parse_http_url("http://"), None);
    }

    #[test]
    fn a_redirect_is_a_transport_failure_not_a_hop() {
        // The transport refuses non-2xx; `fetch_image_as_base64` renders that as
        // `Transport`, and nothing retries the target URL.
        assert_eq!(
            fetch_image_as_base64(
                &Failing,
                Some("https://e.com/a"),
                Some(&public_records()),
                None,
                None
            ),
            Err(FetchFailure::Transport)
        );
    }

    #[test]
    fn a_matching_image_is_encoded() {
        let got = fetch_image_as_base64(
            &Fixed(PNG.to_vec()),
            Some("https://e.com/a"),
            Some(&public_records()),
            None,
            None,
        );
        assert_eq!(
            got,
            Ok(FetchedImage {
                url: format!("data:image/png;base64,{}", base64_encode(&PNG)),
                mime_type: "image/png".to_string(),
            })
        );
    }

    #[test]
    fn a_disguised_payload_is_rejected() {
        assert_eq!(
            fetch_image_as_base64(
                &Fixed(b"<html>".to_vec()),
                Some("https://e.com/a"),
                Some(&public_records()),
                None,
                None
            ),
            Err(FetchFailure::NotAnImage)
        );
    }

    #[test]
    fn the_cap_is_inclusive() {
        // Exactly `max_bytes` passes; one more is refused.
        let exact = fetch_image_as_base64(
            &Fixed(PNG.to_vec()),
            Some("https://e.com/a"),
            Some(&public_records()),
            None,
            Some(PNG.len() as i64),
        );
        assert!(exact.is_ok());
        assert_eq!(
            fetch_image_as_base64(
                &Fixed(PNG.to_vec()),
                Some("https://e.com/a"),
                Some(&public_records()),
                None,
                Some(PNG.len() as i64 - 1)
            ),
            Err(FetchFailure::TooLarge)
        );
    }

    #[test]
    fn base64_matches_node() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(&PNG), "iVBORwA=");
    }

    #[test]
    fn options_are_read_only_as_numbers() {
        assert_eq!(
            option_i64(Some(&serde_json::json!({"maxBytes": 5})), "maxBytes"),
            Some(5)
        );
        assert_eq!(
            option_i64(Some(&serde_json::json!({"maxBytes": "5"})), "maxBytes"),
            None
        );
        assert_eq!(option_i64(None, "maxBytes"), None);
    }
}
