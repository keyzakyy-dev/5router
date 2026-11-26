//! Port of the pure parts of `open-sse/utils/error.js`.
//!
//! Ported: `buildErrorBody`, `unavailableResponse` (clock injected),
//! `formatProviderError`.
//!
//! **Not ported here, deliberately** (see ADR-012):
//! * `errorResponse` — builds a `Response` with headers.
//! * `createErrorResult` — its result must carry `.response`; every caller gates
//!   on `if (result.success) return result.response`, so returning the struct
//!   without a response would be a fake port.
//! * `writeStreamError` — needs a stream writer.
//! * `parseUpstreamError` — needs `response.text()` and an executor.

use config_core::error_rules::{default_error_message, error_type};
use serde_json::{json, Map, Value};

/// `buildErrorBody(statusCode, message)`.
///
/// Key order is `message`, `type`, `code` inside `error`; `serde_json` preserves
/// insertion order here because the map is built explicitly.
pub fn build_error_body(status_code: u16, message: Option<&str>) -> Value {
    let (ty, code) = match error_type(status_code) {
        Some((t, c)) => (t.to_string(), c.to_string()),
        None if status_code >= 500 => ("server_error".into(), "internal_server_error".into()),
        None => ("invalid_request_error".into(), String::new()),
    };
    // `message || DEFAULT_ERROR_MESSAGES[s] || "An error occurred"` — an empty
    // string is falsy in JS and therefore falls through to the default.
    let msg = match message {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => default_error_message(status_code)
            .map(str::to_string)
            .unwrap_or_else(|| "An error occurred".to_string()),
    };
    let mut error = Map::new();
    error.insert("message".into(), Value::String(msg));
    error.insert("type".into(), Value::String(ty));
    error.insert("code".into(), Value::String(code));
    json!({ "error": Value::Object(error) })
}

/// `unavailableResponse(statusCode, message, retryAfter, retryAfterHuman, extraHeaders)`.
///
/// The source calls `Date.now()`; here the caller passes `now_ms` so the result
/// is deterministic. `retryAfter` is an ISO-8601 timestamp.
///
/// `headers` is the source's insertion order (`extraHeaders`, `Content-Type`,
/// then the deliberately lower-cased `retry-after`), **not** what a client
/// receives: `Response` lowercases names and sorts them, and with `retry-after`
/// deliberately lower-cased against a capitalised `Content-Type` the sort
/// position of an extra header can differ. A Rust HTTP layer must reproduce
/// `Response`'s normalisation (lowercase + sort + merge duplicates) itself; see
/// ADR-012. The crosscheck compares the served form.
pub struct UnavailableResponse {
    pub status: u16,
    pub body: Value,
    pub headers: Vec<(String, String)>,
}

/// Parse an ISO-8601 instant to epoch milliseconds. Accepts the shape
/// `Date.prototype.toISOString` produces, which is what every caller passes
/// (`credentials.retryAfter`).
pub fn parse_iso8601_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    // YYYY-MM-DDTHH:MM:SS[.fff]Z
    if b.len() < 20 {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> { s.get(r)?.parse::<i64>().ok() };
    if b[4] != b'-'
        || b[7] != b'-'
        || (b[10] != b'T' && b[10] != b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (year, month, day) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hour, minute, second) = (num(11..13)?, num(14..16)?, num(17..19)?);
    let mut idx = 19;
    let mut millis = 0i64;
    if b.get(idx) == Some(&b'.') {
        let start = idx + 1;
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        // JS keeps up to 3 fractional digits.
        let frac = &s[start..end.min(start + 3)];
        let padded = format!("{frac:0<3}");
        millis = padded.parse().ok()?;
        idx = end;
    }
    // Only Zulu is accepted; offsets are rejected rather than guessed.
    if b.get(idx) != Some(&b'Z') {
        return None;
    }
    // Days since 1970-01-01 (proleptic Gregorian), as in milliseconds.
    let days = js_date_core::days_from_civil(year, month, day);
    Some(((days * 86400 + hour * 3600 + minute * 60 + second) * 1000) + millis)
}

pub fn unavailable_response(
    status_code: u16,
    message: &str,
    retry_after: &str,
    retry_after_human: &str,
    extra_headers: &[(&str, String)],
    now_ms: i64,
) -> Result<UnavailableResponse, String> {
    let target = parse_iso8601_ms(retry_after)
        .ok_or_else(|| format!("unparseable retryAfter {retry_after:?}"))?;
    // Math.max(Math.ceil((target - now) / 1000), 1)
    let diff = target - now_ms;
    let retry_after_sec = {
        // JS Math.ceil on a float; integer ceiling for positive values.
        let ceil = if diff >= 0 {
            (diff + 999) / 1000
        } else {
            -((-diff) / 1000)
        };
        ceil.max(1)
    };
    let msg = format!("{message} ({retry_after_human})");
    let mut headers: Vec<(String, String)> = extra_headers
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect();
    headers.push(("Content-Type".into(), "application/json".into()));
    headers.push(("retry-after".into(), retry_after_sec.to_string()));
    Ok(UnavailableResponse {
        status: status_code,
        body: json!({ "error": { "message": msg } }),
        headers,
    })
}

/// The parts of a JS `Error` that `formatProviderError` reads.
#[derive(Debug, Default, Clone)]
pub struct JsError {
    pub message: Option<String>,
    pub code: Option<String>,
    pub cause_code: Option<String>,
    pub cause_message: Option<String>,
}

impl JsError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            ..Default::default()
        }
    }
}

/// `formatProviderError(error, provider, model, statusCode)`.
///
/// `statusCode` is the raw `statusCode` argument: anything falsy (`undefined`,
/// `0`) falls back to `error.code`, then `"FETCH_FAILED"`. The JS never reads
/// `provider`/`model`, so neither is a parameter here.
pub fn format_provider_error(error: &JsError, status_code: Option<&str>) -> String {
    let code = match status_code {
        Some(s) if !s.is_empty() && s != "0" => s.to_string(),
        _ => error
            .code
            .clone()
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "FETCH_FAILED".to_string()),
    };
    // `error.message || "Unknown error"`; a non-Error value has no `.message`.
    let message = error
        .message
        .clone()
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "Unknown error".to_string());
    // `[causeCode, causeMsg].filter(Boolean).join(": ")` — empty parts drop out.
    let parts: Vec<&str> = [error.cause_code.as_deref(), error.cause_message.as_deref()]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect();
    let cause = if parts.is_empty() {
        String::new()
    } else {
        format!(" (cause: {})", parts.join(": "))
    };
    format!("[{code}]: {message}{cause}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_body_known_statuses() {
        assert_eq!(
            serde_json::to_string(&build_error_body(400, None)).unwrap(),
            r#"{"error":{"message":"Bad request","type":"invalid_request_error","code":"bad_request"}}"#
        );
        assert_eq!(
            serde_json::to_string(&build_error_body(429, None)).unwrap(),
            r#"{"error":{"message":"Rate limit exceeded","type":"rate_limit_error","code":"rate_limit_exceeded"}}"#
        );
        assert_eq!(
            serde_json::to_string(&build_error_body(504, None)).unwrap(),
            r#"{"error":{"message":"Gateway timeout","type":"server_error","code":"gateway_timeout"}}"#
        );
    }

    #[test]
    fn error_body_unknown_statuses() {
        // 418 is below 500: invalid_request_error with an empty code.
        assert_eq!(
            serde_json::to_string(&build_error_body(418, None)).unwrap(),
            r#"{"error":{"message":"An error occurred","type":"invalid_request_error","code":""}}"#
        );
        // 599 is >= 500.
        assert_eq!(
            serde_json::to_string(&build_error_body(599, None)).unwrap(),
            r#"{"error":{"message":"An error occurred","type":"server_error","code":"internal_server_error"}}"#
        );
    }

    #[test]
    fn empty_message_falls_through() {
        assert_eq!(
            build_error_body(400, Some(""))["error"]["message"],
            Value::String("Bad request".into())
        );
        assert_eq!(
            build_error_body(400, Some("custom"))["error"]["message"],
            Value::String("custom".into())
        );
        // Order is message, type, code.
        let text = serde_json::to_string(&build_error_body(400, Some("custom"))).unwrap();
        assert!(
            text.starts_with(r#"{"error":{"message":"custom","type":"#),
            "{text}"
        );
    }

    #[test]
    fn unavailable_rounds_up_and_clamps() {
        // 30_000 ms ahead -> 30s
        let now = parse_iso8601_ms("2025-01-01T00:00:00.000Z").unwrap();
        let r = unavailable_response(
            429,
            "All accounts limited",
            "2025-01-01T00:00:30.000Z",
            "reset after 30s",
            &[],
            now,
        )
        .unwrap();
        assert_eq!(r.status, 429);
        assert_eq!(
            serde_json::to_string(&r.body).unwrap(),
            r#"{"error":{"message":"All accounts limited (reset after 30s)"}}"#
        );
        assert_eq!(r.headers[1], ("retry-after".to_string(), "30".to_string()));
        assert_eq!(
            r.headers[0],
            ("Content-Type".to_string(), "application/json".to_string())
        );

        // In the past clamps to 1.
        let past =
            unavailable_response(503, "x", "2024-12-31T23:59:00.000Z", "soon", &[], now).unwrap();
        assert_eq!(past.headers[1].1, "1");

        // 1500 ms -> ceil to 2.
        let r2 = unavailable_response(429, "y", "2025-01-01T00:00:01.500Z", "h", &[], now).unwrap();
        assert_eq!(r2.headers[1].1, "2");
    }

    #[test]
    fn unavailable_keeps_extra_headers_first() {
        let now = parse_iso8601_ms("2025-01-01T00:00:00.000Z").unwrap();
        let r = unavailable_response(
            429,
            "y",
            "2025-01-01T00:00:01.500Z",
            "h",
            &[("x-extra", "1".to_string())],
            now,
        )
        .unwrap();
        assert_eq!(
            r.headers,
            vec![
                ("x-extra".to_string(), "1".to_string()),
                ("Content-Type".to_string(), "application/json".to_string()),
                ("retry-after".to_string(), "2".to_string()),
            ]
        );
    }

    #[test]
    fn provider_error_shapes() {
        assert_eq!(
            format_provider_error(&JsError::new("boom"), Some("502")),
            "[502]: boom"
        );
        let mut e = JsError::new("x");
        e.code = Some("ECONNRESET".into());
        assert_eq!(format_provider_error(&e, None), "[ECONNRESET]: x");
        assert_eq!(
            format_provider_error(&JsError::new("x"), None),
            "[FETCH_FAILED]: x"
        );
        // A falsy-but-present status falls back to the error code.
        assert_eq!(format_provider_error(&e, Some("")), "[ECONNRESET]: x");
    }

    #[test]
    fn provider_error_cause_forms() {
        let mk = |code: Option<&str>, msg: Option<&str>| {
            let mut e = JsError::new("fetch failed");
            e.cause_code = code.map(String::from);
            e.cause_message = msg.map(String::from);
            e
        };
        assert_eq!(
            format_provider_error(&mk(Some("UND_ERR_SOCKET"), None), Some("500")),
            "[500]: fetch failed (cause: UND_ERR_SOCKET)"
        );
        assert_eq!(
            format_provider_error(&mk(None, Some("socket hang up")), None),
            "[FETCH_FAILED]: fetch failed (cause: socket hang up)"
        );
        assert_eq!(
            format_provider_error(&mk(Some("ECONNRESET"), Some("reset by peer")), None),
            "[FETCH_FAILED]: fetch failed (cause: ECONNRESET: reset by peer)"
        );
        assert_eq!(
            format_provider_error(&mk(None, None), None),
            "[FETCH_FAILED]: fetch failed"
        );
        assert_eq!(
            format_provider_error(&mk(Some(""), Some("")), None),
            "[FETCH_FAILED]: fetch failed"
        );
    }

    #[test]
    fn missing_message_is_unknown_error() {
        let e = JsError {
            message: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(
            format_provider_error(&e, None),
            "[FETCH_FAILED]: Unknown error"
        );
        assert_eq!(
            format_provider_error(&JsError::default(), None),
            "[FETCH_FAILED]: Unknown error"
        );
    }

    #[test]
    fn iso_parsing_accepts_toisoformat() {
        assert_eq!(parse_iso8601_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_iso8601_ms("2025-01-01T00:00:00.000Z"),
            Some(1_735_689_600_000)
        );
        assert_eq!(parse_iso8601_ms("nope"), None);
        assert_eq!(parse_iso8601_ms("2025-01-01T00:00:00+01:00"), None);
    }
}
