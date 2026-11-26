//! Port of `open-sse/utils/debugLog.js` and `open-sse/utils/zstdCompat.js`.
//!
//! `debugLog` reads `NODE_ENV` once at import in JS; here the caller supplies
//! `enabled` at boot (ADR-008 rule 5, ADR-010 D-6) and the clock is injected so
//! the timestamp is testable.
//!
//! `zstdCompat` picks `ACCEPT_ENCODING` by probing `zlib.createZstdDecompress`.
//! Rust always links a zstd-capable client, so the value is a constant
//! (ADR-010 D-8).

/// `"gzip, deflate, br, zstd"` — Node >= 22.15 always, hence always here.
pub const ACCEPT_ENCODING: &str = "gzip, deflate, br, zstd";

pub struct DebugLog {
    enabled: bool,
}

impl DebugLog {
    /// `isDev` in JS (`NODE_ENV !== "production"`), decided by the caller.
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// `dbg(tag, msg)` — the caller supplies the timestamp string, formatted as
    /// JS `toLocaleTimeString("en-US", {hour12:false})` → `HH:MM:SS`.
    pub fn format(&self, timestamp: &str, tag: &str, msg: &str) -> Option<String> {
        if !self.enabled {
            return None;
        }
        Some(format!("[{timestamp}] \u{1F41B} [DBG:{tag}] {msg}"))
    }
}

/// Format a 24-hour `HH:MM:SS` (zero-padded, no AM/PM) from clock components.
pub fn format_timestamp(hour: u32, minute: u32, second: u32) -> String {
    format!("{hour:02}:{minute:02}:{second:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_returns_nothing() {
        let d = DebugLog::new(false);
        assert!(!d.is_enabled());
        assert_eq!(d.format("12:00:00", "t", "m"), None);
    }

    #[test]
    fn enabled_matches_js_shape() {
        let d = DebugLog::new(true);
        assert_eq!(
            d.format("09:05:09", "stream", "hello"),
            Some("[09:05:09] \u{1F41B} [DBG:stream] hello".to_string())
        );
    }

    #[test]
    fn timestamp_is_24h_zero_padded() {
        // Vectors: toLocaleTimeString("en-US", {hour12:false, hour:"2-digit", ...}).
        assert_eq!(format_timestamp(0, 5, 9), "00:05:09");
        assert_eq!(format_timestamp(9, 5, 9), "09:05:09");
        assert_eq!(format_timestamp(23, 59, 59), "23:59:59");
    }

    #[test]
    fn accept_encoding_constant() {
        assert_eq!(ACCEPT_ENCODING, "gzip, deflate, br, zstd");
    }
}
