//! Pure parts of `open-sse/utils/requestLogger.js` (ADR-010 D-9).
//!
//! Ported: `formatTimestamp`, `maskSensitiveHeaders`, `sessionFolderName`.
//!
//! **Deferred (Fase 6, with the write path):** `createRequestLogger`,
//! `createLogSession`, `writeJsonFile`, the append helpers and the legacy
//! `logError` — all filesystem I/O. Not represented here, deliberately.

use std::collections::BTreeMap;

/// `formatTimestamp(date)` → `YYYYMMDD_HHmmss_SSS` from **local** clock fields.
/// The caller supplies the local components (chrono `Local`), so this stays pure.
pub fn format_timestamp(
    year: i32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    millis: u32,
) -> String {
    format!("{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}_{millis:03}")
}

/// `maskSensitiveHeaders` — currently an identity function; masking is disabled
/// in the source, so this copies rather than redacts. Do not "improve" it while
/// the JS keeps full tokens.
pub fn mask_sensitive_headers(
    headers: Option<BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    headers.unwrap_or_default()
}

/// `{sourceFormat}_{targetFormat}_{safeModel}_{timestamp}`; `[/:]` → `-`, model
/// defaults to "unknown".
pub fn session_folder_name(
    source_format: &str,
    target_format: &str,
    model: Option<&str>,
    timestamp: &str,
) -> String {
    let model = model.filter(|m| !m.is_empty()).unwrap_or("unknown");
    let safe_model: String = model
        .chars()
        .map(|c| if c == '/' || c == ':' { '-' } else { c })
        .collect();
    format!("{source_format}_{target_format}_{safe_model}_{timestamp}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_shape() {
        assert_eq!(
            format_timestamp(2025, 12, 28, 14, 30, 45, 123),
            "20251228_143045_123"
        );
        assert_eq!(
            format_timestamp(2026, 1, 2, 0, 5, 9, 7),
            "20260102_000509_007"
        );
    }

    #[test]
    fn folder_names() {
        assert_eq!(
            session_folder_name("claude", "openai", Some("antigravity/gemini:2.5"), "TS"),
            "claude_openai_antigravity-gemini-2.5_TS"
        );
        assert_eq!(
            session_folder_name("openai", "codex", None, "TS"),
            "openai_codex_unknown_TS"
        );
        assert_eq!(
            session_folder_name("a", "b", Some(""), "TS"),
            "a_b_unknown_TS"
        );
    }

    #[test]
    fn masking_is_identity_today() {
        let mut h = BTreeMap::new();
        h.insert("authorization".to_string(), "Bearer secret".to_string());
        assert_eq!(mask_sensitive_headers(Some(h.clone())), h);
        assert!(mask_sensitive_headers(None).is_empty());
    }
}
