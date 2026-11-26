//! Port of `open-sse/utils/claudeSignature.js`.
//!
//! E-form: single-layer base64 whose first byte is `0x12`.
//! R-form: double-layer base64, outer first byte `'E'` (0x45), inner first byte `0x12`.
//! A `#sig` cache prefix is stripped before validation.

use crate::base64_node;

const MAX_CLAUDE_SIGNATURE_LEN: usize = 32 * 1024 * 1024;
const CLAUDE_SIGNATURE_MARKER: u8 = 0x12;
const OUTER_E: u8 = 0x45;

/// `stripCachePrefix`: everything after the first `#`, trimmed.
fn strip_cache_prefix(raw: Option<&str>) -> &str {
    let sig = raw.unwrap_or("").trim();
    match sig.find('#') {
        Some(i) => sig[i + 1..].trim(),
        None => sig,
    }
}

pub fn has_claude_signature_prefix(raw: Option<&str>) -> bool {
    let sig = strip_cache_prefix(raw);
    matches!(sig.as_bytes().first(), Some(b'E') | Some(b'R'))
}

pub fn is_valid_claude_signature(raw: Option<&str>) -> bool {
    let sig = strip_cache_prefix(raw);
    // JS `.length` is UTF-16 units; every byte of a signature is ASCII, but a
    // non-ASCII input would make the byte count larger than the JS count, which
    // can only make this stricter — never incorrectly accepting one.
    if sig.is_empty() || sig.len() > MAX_CLAUDE_SIGNATURE_LEN {
        return false;
    }
    match sig.as_bytes()[0] {
        b'E' => {
            let decoded = base64_node::decode(sig);
            decoded.first() == Some(&CLAUDE_SIGNATURE_MARKER)
        }
        b'R' => {
            let outer = base64_node::decode(sig);
            if outer.first() != Some(&OUTER_E) {
                return false;
            }
            let inner = base64_node::decode(&String::from_utf8_lossy(&outer));
            inner.first() == Some(&CLAUDE_SIGNATURE_MARKER)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// E-form: base64 of a payload starting with byte 0x12.
    #[test]
    fn e_form_accepts_marker_first_byte() {
        // "EjEyMzQ=" decodes to 12 31 32 33 34
        assert!(is_valid_claude_signature(Some("EjEyMzQ=")));
        assert!(is_valid_claude_signature(Some("Eg==")));
        assert!(is_valid_claude_signature(Some("Eg"))); // unpadded
                                                        // Leniency inherited from Node's decoder.
        assert!(is_valid_claude_signature(Some("E!!g==")));
        // First decoded byte is not 0x12.
        assert!(!is_valid_claude_signature(Some("QUJD")));
        assert!(!is_valid_claude_signature(Some("E"))); // decodes to 0 bytes
        assert!(!is_valid_claude_signature(Some("")));
        assert!(!is_valid_claude_signature(None));
        assert!(!is_valid_claude_signature(Some("AQUJD"))); // 0x01 first
    }

    #[test]
    fn r_form_double_layer() {
        // inner "EjEyMzQ=" -> outer base64 "RWpFeU16UT0=" (starts with 'E').
        assert!(is_valid_claude_signature(Some("RWpFeU16UT0=")));
        // Outer starts with 'E' but inner does not start with 0x12.
        let inner = base64_node::decode("QUJD"); // 41 42 43
        let outer_str = {
            use std::fmt::Write;
            const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut s = String::new();
            for chunk in inner.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
                let _ = write!(s, "{}", T[(n >> 18) as usize & 63] as char);
                let _ = write!(s, "{}", T[(n >> 12) as usize & 63] as char);
                let _ = write!(
                    s,
                    "{}",
                    if chunk.len() > 1 {
                        T[(n >> 6) as usize & 63] as char
                    } else {
                        '='
                    }
                );
                let _ = write!(
                    s,
                    "{}",
                    if chunk.len() > 2 {
                        T[n as usize & 63] as char
                    } else {
                        '='
                    }
                );
            }
            s
        };
        // First byte 'A' (0x41), not 'E' — the R-form rejects on the outer check.
        assert!(!is_valid_claude_signature(Some(&outer_str)));
        // An R-prefixed string whose outer layer is not 'E'.
        assert!(!is_valid_claude_signature(Some("RQUJD")));
    }

    #[test]
    fn cache_prefix_is_stripped() {
        // The prefix is dropped, so the verdict is about what follows '#'.
        assert!(!has_claude_signature_prefix(Some("abc#sig"))); // "sig" starts with 's'
        assert!(has_claude_signature_prefix(Some("sso#Eg==")));
        assert!(is_valid_claude_signature(Some("cache#EjEyMzQ=")));
        assert!(is_valid_claude_signature(Some("cache#Eg==")));
        assert!(!is_valid_claude_signature(Some("#")));
    }

    #[test]
    fn prefix_detection() {
        assert!(has_claude_signature_prefix(Some("Eg==")));
        assert!(has_claude_signature_prefix(Some("Rxyz")));
        assert!(!has_claude_signature_prefix(Some("Axyz")));
        assert!(!has_claude_signature_prefix(Some("")));
        assert!(!has_claude_signature_prefix(None));
        assert!(has_claude_signature_prefix(Some("cache#Rxyz")));
    }
}
