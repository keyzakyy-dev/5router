//! Pure part of `open-sse/translator/concerns/image.js` (ADR-054).
//!
//! Ported: `encodeDataUri`, `parseDataUri`, `isPrivateIp`, `detectImageMime`.
//!
//! **Not ported:** `fetchImageAsBase64` and its helper `resolvePinnedIps`. They
//! need `node:dns` + `undici` and are the reason `prefetch.js` is blocked; the
//! four functions here are what the *translators* use, and they are pure.

use config_core::media::{ImageSignature, IMAGE_SIGNATURES};

/// `encodeDataUri(mimeType, base64)`.
pub fn encode_data_uri(mime_type: &str, base64: &str) -> String {
    format!("data:{mime_type};base64,{base64}")
}

/// `parseDataUri(url)` — the mime and payload, or `None` for a non-data-URI.
///
/// `^data:([^;]+);base64,([\s\S]+)$`: the mime must be non-empty and contain no
/// `;`, the payload must be at least one character, and `[\s\S]` makes the `$`
/// anchor accept embedded newlines (which base64 payloads carry).
pub fn parse_data_uri(url: Option<&str>) -> Option<(String, String)> {
    let url = url?;
    let rest = url.strip_prefix("data:")?;
    // `[^;]+` — at least one char, stopping at the first `;`.
    let mime_end = rest.find(';')?;
    if mime_end == 0 {
        return None;
    }
    let mime = &rest[..mime_end];
    let after = &rest[mime_end + 1..];
    let payload = after.strip_prefix("base64,")?;
    if payload.is_empty() {
        return None;
    }
    // JS `.` matches everything except line terminators, and `[\s\S]` matches
    // all; `+` is greedy and greedy-to-end is the same as "the whole remainder"
    // only because `$` is the end of input here.
    Some((mime.to_string(), payload.to_string()))
}

/// `isPrivateIp(ip)` — the SSRF predicate. Authentication-free and pure, but it
/// is the whole security value of the fetch path, so it is ported with its
/// quirks intact rather than "fixed".
pub fn is_private_ip(ip: &str) -> bool {
    // `if (!ip) return true` — an empty string counts as private.
    if ip.is_empty() {
        return true;
    }
    if ip == "::1" || ip.starts_with("fc") || ip.starts_with("fd") || ip.starts_with("fe80") {
        return true;
    }
    // IPv4-mapped IPv6 (`::ffff:a.b.c.d`) — take the tail after the last colon.
    let v4: &str = if ip.contains('.') {
        ip.rsplit(':').next().unwrap_or(ip)
    } else {
        ip
    };
    // `Number.parseInt(n, 10)` per dotted part; `Number.isNaN` on any part.
    let parts: Vec<Option<i64>> = v4.split('.').map(js_parse_int).collect();
    if parts.len() != 4 || parts.iter().any(Option::is_none) {
        // `ip.includes(":") ? false : true` — a non-IPv4 string that looks like
        // IPv6 is *not* private here (the source's explicit choice), while any
        // other malformed string is.
        return !ip.contains(':');
    }
    let a = parts[0].expect("checked");
    let b = parts[1].expect("checked");
    if a == 10 || a == 127 || a == 0 {
        return true;
    }
    if a == 172 && (16..=31).contains(&b) {
        return true;
    }
    if a == 192 && b == 168 {
        return true;
    }
    // Link-local plus the cloud metadata endpoint.
    if a == 169 && b == 254 {
        return true;
    }
    // CGNAT.
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    false
}

/// `Number.parseInt(s, 10)` for one dotted component: leading whitespace and
/// sign are accepted, parsing stops at the first non-digit, and an empty or
/// non-numeric prefix is `NaN`.
fn js_parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (sign, digits) = match t.as_bytes().first() {
        Some(b'-') => (-1i64, &t[1..]),
        Some(b'+') => (1i64, &t[1..]),
        _ => (1i64, t),
    };
    let end = digits
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(digits.len());
    if end == 0 {
        return None;
    }
    digits[..end].parse::<i64>().ok().map(|n| sign * n)
}

/// `detectImageMime(buf)` — the mime whose magic bytes match, else `None`.
pub fn detect_image_mime(buf: &[u8]) -> Option<&'static str> {
    for ImageSignature {
        sig,
        offset,
        mime,
        verify_webp,
    } in IMAGE_SIGNATURES.iter()
    {
        if buf.len() < offset + sig.len() {
            continue;
        }
        if &buf[*offset..*offset + sig.len()] != *sig {
            continue;
        }
        // WEBP: `RIFF....WEBP` — bytes 8..11 must spell `WEBP`.
        if *verify_webp && !(buf.len() >= 12 && buf[8..12] == [0x57, 0x45, 0x42, 0x50]) {
            continue;
        }
        return Some(mime);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured against the live module (ADR-008 rule 3).
    #[test]
    fn data_uris_round_trip() {
        let uri = encode_data_uri("image/png", "QUJD");
        assert_eq!(uri, "data:image/png;base64,QUJD");
        assert_eq!(
            parse_data_uri(Some(&uri)),
            Some(("image/png".to_string(), "QUJD".to_string()))
        );
    }

    #[test]
    fn parse_rejects_non_data_uris() {
        assert_eq!(parse_data_uri(None), None);
        assert_eq!(parse_data_uri(Some("https://x/y.png")), None);
        assert_eq!(parse_data_uri(Some("data:image/png,QUJD")), None);
        assert_eq!(parse_data_uri(Some("data:;base64,QUJD")), None);
        assert_eq!(parse_data_uri(Some("data:image/png;base64,")), None);
    }

    #[test]
    fn parse_keeps_newlines_inside_the_payload() {
        // `[\s\S]+` is why a wrapped base64 payload still parses.
        assert_eq!(
            parse_data_uri(Some("data:image/png;base64,AA\nBB")),
            Some(("image/png".to_string(), "AA\nBB".to_string()))
        );
    }

    #[test]
    fn parse_takes_the_first_semicolon_as_the_mime_end() {
        assert_eq!(
            parse_data_uri(Some("data:a/b;param;base64,xx")),
            None,
            "the second segment must be exactly `base64`"
        );
    }

    #[test]
    fn private_ipv4_ranges() {
        for ip in [
            "10.0.0.1",
            "127.0.0.1",
            "0.0.0.0",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.127.255.255",
        ] {
            assert!(is_private_ip(ip), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "172.15.0.1",
            "172.32.0.1",
            "100.63.0.1",
            "100.128.0.1",
            "1.1.1.1",
        ] {
            assert!(!is_private_ip(ip), "{ip}");
        }
    }

    #[test]
    fn ipv6_forms() {
        assert!(is_private_ip("::1"));
        assert!(is_private_ip("fc00::1"));
        assert!(is_private_ip("fd12::1"));
        assert!(is_private_ip("fe80::1"));
        // IPv4-mapped: the tail is what decides.
        assert!(is_private_ip("::ffff:127.0.0.1"));
        assert!(!is_private_ip("::ffff:8.8.8.8"));
        // A non-IPv4 string containing ':' is explicitly *not* private.
        assert!(!is_private_ip("2001:4860:4860::8888"));
    }

    #[test]
    fn a_malformed_address_is_private() {
        assert!(is_private_ip(""));
        assert!(is_private_ip("not-an-ip"));
        assert!(is_private_ip("1.2.3"));
        assert!(is_private_ip("1.2.3.a"));
    }

    #[test]
    fn parse_int_matches_js_loose_prefix_parsing() {
        // `parseInt(" 12abc", 10)` is 12.
        assert_eq!(js_parse_int(" 12abc"), Some(12));
        assert_eq!(js_parse_int("-5"), Some(-5));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int(""), None);
    }

    #[test]
    fn image_magic_bytes() {
        assert_eq!(
            detect_image_mime(&[0x89, 0x50, 0x4e, 0x47, 0x00]),
            Some("image/png")
        );
        assert_eq!(detect_image_mime(&[0xff, 0xd8, 0xff]), Some("image/jpeg"));
        assert_eq!(
            detect_image_mime(&[0x47, 0x49, 0x46, 0x38]),
            Some("image/gif")
        );
        assert_eq!(detect_image_mime(&[0x42, 0x4d, 0x00]), Some("image/bmp"));
        assert_eq!(detect_image_mime(b"not an image"), None);
        assert_eq!(detect_image_mime(&[]), None);
    }

    #[test]
    fn webp_needs_the_fourcc_at_byte_eight() {
        let mut ok = vec![0u8; 16];
        ok[..4].copy_from_slice(b"RIFF");
        ok[8..12].copy_from_slice(b"WEBP");
        assert_eq!(detect_image_mime(&ok), Some("image/webp"));

        let mut bad = ok.clone();
        bad[8..12].copy_from_slice(b"WAVE");
        assert_eq!(detect_image_mime(&bad), None);
        // Too short to carry the fourcc.
        assert_eq!(detect_image_mime(b"RIFF"), None);
    }
}
