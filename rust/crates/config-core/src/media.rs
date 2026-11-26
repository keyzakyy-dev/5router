//! Port of `open-sse/config/mediaConfig.js`.

pub const MAX_IMAGE_BYTES: i64 = 10 * 1024 * 1024;
pub const FETCH_TIMEOUT_MS: i64 = 10000;

/// One magic-byte matcher. `offset` is usually 0; `verify_webp` marks the RIFF
/// container, which also has to carry the `WEBP` fourcc at byte 8 before it is
/// accepted as `image/webp`.
pub struct ImageSignature {
    pub sig: &'static [u8],
    pub offset: usize,
    pub mime: &'static str,
    pub verify_webp: bool,
}

pub const IMAGE_SIGNATURES: [ImageSignature; 5] = [
    ImageSignature {
        sig: &[0x89, 0x50, 0x4e, 0x47],
        offset: 0,
        mime: "image/png",
        verify_webp: false,
    },
    ImageSignature {
        sig: &[0xff, 0xd8, 0xff],
        offset: 0,
        mime: "image/jpeg",
        verify_webp: false,
    },
    ImageSignature {
        sig: &[0x47, 0x49, 0x46, 0x38],
        offset: 0,
        mime: "image/gif",
        verify_webp: false,
    },
    ImageSignature {
        sig: &[0x52, 0x49, 0x46, 0x46],
        offset: 0,
        mime: "image/webp",
        verify_webp: true,
    },
    ImageSignature {
        sig: &[0x42, 0x4d],
        offset: 0,
        mime: "image/bmp",
        verify_webp: false,
    },
];

/// Hosts and addresses that must never be fetched (SSRF guard for loopback and
/// cloud metadata endpoints). Declared as a sorted slice rather than a `Set`:
/// the only consumer is a membership test.
pub const BLOCKED_HOSTS: [&str; 6] = [
    "0.0.0.0",
    "127.0.0.1",
    "::1",
    "169.254.169.254",
    "localhost",
    "metadata.google.internal",
];

pub fn is_blocked_host(host: &str) -> bool {
    // JS `Set.has` is exact/case-sensitive; the caller lowercases the hostname.
    BLOCKED_HOSTS.contains(&host)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits() {
        assert_eq!(MAX_IMAGE_BYTES, 10_485_760);
        assert_eq!(FETCH_TIMEOUT_MS, 10_000);
    }

    #[test]
    fn signatures_are_ordered_and_exact() {
        assert_eq!(IMAGE_SIGNATURES.len(), 5);
        assert_eq!(IMAGE_SIGNATURES[0].sig, &[0x89, 0x50, 0x4e, 0x47]);
        assert_eq!(IMAGE_SIGNATURES[1].sig, &[0xff, 0xd8, 0xff]);
        assert_eq!(IMAGE_SIGNATURES[3].mime, "image/webp");
        assert!(IMAGE_SIGNATURES[3].verify_webp);
        assert!(!IMAGE_SIGNATURES[4].verify_webp);
        assert_eq!(IMAGE_SIGNATURES[4].sig, &[0x42, 0x4d]);
    }

    #[test]
    fn blocked_hosts() {
        assert!(is_blocked_host("localhost"));
        assert!(is_blocked_host("169.254.169.254"));
        assert!(is_blocked_host("metadata.google.internal"));
        assert!(!is_blocked_host("LOCALHOST"));
        assert!(!is_blocked_host("example.com"));
    }
}
