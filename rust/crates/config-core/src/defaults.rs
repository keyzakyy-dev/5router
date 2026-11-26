//! Port of the constant parts of `open-sse/config/runtimeConfig.js`.
//! Env-reading helpers take the raw value instead of reading the process env.

/// JS `parseInt(raw,10)` on a trimmed string, keeping the default when the
/// result is NaN or not > 0.
pub fn env_ms(raw: Option<&str>, def: i64) -> i64 {
    let raw = match raw {
        None | Some("") => return def,
        Some(v) => v.trim_start(),
    };
    let bytes = raw.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let digits_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digits_start {
        return def;
    }
    // `parseInt` keeps every digit; only `Number.isFinite` gates the result, so
    // a value past `i64` is still a positive, finite number in JS and must not
    // fall back. `saturating` kept the sign and magnitude; the JS value is exact
    // up to 2^53 and this keeps the same branch decision.
    match raw[..i].parse::<i64>() {
        Ok(n) if n > 0 => n,
        Ok(_) => def,
        // Overflow: still a positive finite JS number.
        Err(_) => {
            let negative = raw.starts_with('-');
            if negative {
                def
            } else {
                // `parseInt` yields a positive finite number; saturate.
                let digits = &raw[..i];
                digits
                    .parse::<u128>()
                    .map(|n| n.min(i64::MAX as u128) as i64)
                    .unwrap_or(i64::MAX)
            }
        }
    }
}

/// `envUrl`: the trimmed value when non-empty, else the default.
pub fn env_url(raw: Option<&str>, def: &str) -> String {
    match raw.map(str::trim) {
        Some(v) if !v.is_empty() => v.to_string(),
        _ => def.to_string(),
    }
}

pub const DEFAULT_INPUT_URL_SEARXNG: &str = "http://localhost:8888/search";
pub const STREAM_STALL_TIMEOUT_MS_DEFAULT: i64 = 360 * 1000;
pub const STREAM_FIRST_CHUNK_TIMEOUT_MS_DEFAULT: i64 = 200 * 1000;
pub const EMPTY_PEEK_DEADLINE_MS_DEFAULT: i64 = 45 * 1000;
pub const FETCH_CONNECT_TIMEOUT_MS_DEFAULT: i64 = 60 * 1000;
pub const DEFAULT_KEEPALIVE_TIMEOUT_MS: i64 = 4 * 1000;
pub const FRESH_RETRY_KEEPALIVE_TIMEOUT_MS: i64 = 1;
pub const GEMINI_NATIVE_TTS_FETCH_TIMEOUT_MS_DEFAULT: i64 = 45 * 1000;

pub const DEFAULT_MAX_TOKENS: i64 = 64000;
pub const DEFAULT_MIN_TOKENS: i64 = 32000;
pub const TOKEN_SAVER_HEADER: &str = "x-9router-token-saver";

pub const CACHE_TTL_USER_INFO_SEC: i64 = 300;
pub const CACHE_TTL_MODEL_ALIAS_SEC: i64 = 3600;

pub const MEMORY_SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;
pub const MEMORY_SESSION_CLEANUP_INTERVAL_MS: i64 = 30 * 60 * 1000;
pub const MEMORY_DNS_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
pub const MEMORY_PROXY_DISPATCHERS_MAX_SIZE: usize = 20;

pub const RETRY_CONFIG_MAX_ATTEMPTS: u32 = 2;
pub const RETRY_CONFIG_DELAY_MS: i64 = 2000;

pub const STALE_SOCKET_ERROR_CODES: [&str; 4] = [
    "UND_ERR_SOCKET",
    "ECONNRESET",
    "EPIPE",
    "UND_ERR_HEADERS_TIMEOUT",
];

pub const NON_STALE_SOCKET_ERROR_CODES: [&str; 7] = [
    "ENOTFOUND",
    "EAI_AGAIN",
    "ECONNREFUSED",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "UND_ERR_CONNECT_TIMEOUT",
    "UND_ERR_INVALID_ARG",
];

pub const STALE_SOCKET_ERROR_SUBSTRINGS: [&str; 2] = ["other side closed", "socket hang up"];

pub const SKIP_PATTERNS: [&str; 1] =
    ["Please write a 5-10 word title for the following conversation:"];

/// `isFreshSocketReplayEnabled`: only these four strings disable it.
pub fn is_fresh_socket_replay_enabled(raw: Option<&str>) -> bool {
    let v = raw.unwrap_or("").trim().to_lowercase();
    !matches!(v.as_str(), "off" | "0" | "false" | "no")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryEntry {
    pub attempts: u32,
    pub delay_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedRetry {
    pub attempts: u32,
    pub delay_ms: i64,
}

/// `resolveRetryEntry` for the `{ attempts, delayMs }` object form.
pub fn resolve_retry_entry_object(attempts: Option<u32>, delay_ms: Option<i64>) -> ResolvedRetry {
    ResolvedRetry {
        attempts: attempts.unwrap_or(0),
        delay_ms: delay_ms.unwrap_or(RETRY_CONFIG_DELAY_MS),
    }
}

/// `DEFAULT_RETRY_CONFIG` per status code.
pub fn default_retry_for(status: u16) -> Option<RetryEntry> {
    Some(match status {
        429 => RetryEntry {
            attempts: 0,
            delay_ms: 0,
        },
        502 => RetryEntry {
            attempts: 3,
            delay_ms: 3000,
        },
        503 => RetryEntry {
            attempts: 3,
            delay_ms: 2000,
        },
        504 => RetryEntry {
            attempts: 2,
            delay_ms: 3000,
        },
        _ => return None,
    })
}

// --- `HTTP_STATUS` ---------------------------------------------------------

/// `HTTP_STATUS` — the status codes the source names, in object order.
pub const HTTP_STATUS: [(&str, u16); 12] = [
    ("BAD_REQUEST", 400),
    ("UNAUTHORIZED", 401),
    ("PAYMENT_REQUIRED", 402),
    ("FORBIDDEN", 403),
    ("NOT_FOUND", 404),
    ("NOT_ACCEPTABLE", 406),
    ("REQUEST_TIMEOUT", 408),
    ("RATE_LIMITED", 429),
    ("SERVER_ERROR", 500),
    ("BAD_GATEWAY", 502),
    ("SERVICE_UNAVAILABLE", 503),
    ("GATEWAY_TIMEOUT", 504),
];

pub const HTTP_BAD_REQUEST: u16 = 400;
pub const HTTP_UNAUTHORIZED: u16 = 401;
pub const HTTP_PAYMENT_REQUIRED: u16 = 402;
pub const HTTP_FORBIDDEN: u16 = 403;
pub const HTTP_NOT_FOUND: u16 = 404;
pub const HTTP_NOT_ACCEPTABLE: u16 = 406;
pub const HTTP_REQUEST_TIMEOUT: u16 = 408;
pub const HTTP_RATE_LIMITED: u16 = 429;
pub const HTTP_SERVER_ERROR: u16 = 500;
pub const HTTP_BAD_GATEWAY: u16 = 502;
pub const HTTP_SERVICE_UNAVAILABLE: u16 = 503;
pub const HTTP_GATEWAY_TIMEOUT: u16 = 504;

// --- keep-alive ------------------------------------------------------------

/// `resolveKeepAliveTimeouts()` — both fields carry the same value, and the max
/// is clamped too so an upstream `Keep-Alive` header cannot extend it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepAliveTimeouts {
    pub keep_alive_timeout: i64,
    pub keep_alive_max_timeout: i64,
}

pub fn resolve_keep_alive_timeouts(raw_env: Option<&str>) -> KeepAliveTimeouts {
    let timeout = env_ms(raw_env, DEFAULT_KEEPALIVE_TIMEOUT_MS);
    KeepAliveTimeouts {
        keep_alive_timeout: timeout,
        keep_alive_max_timeout: timeout,
    }
}

// --- `resolveRetryEntry` ---------------------------------------------------

/// `resolveRetryEntry(entry)` for **every** input shape the source accepts.
///
/// The source performs **no coercion**: `{attempts: "3"}` keeps the string and
/// `5` / `-3` stay numbers. A typed return would silently change values a caller
/// might read back, so both fields are `Value` and follow the source verbatim:
///
/// - `None` (JS `null`/`undefined`) -> `{0, RETRY_CONFIG.delayMs}`
/// - `typeof entry === "number"` (including `0`, negatives, `NaN`) -> the number
///   itself as `attempts`, `RETRY_CONFIG.delayMs` as delay
/// - otherwise -> `entry.attempts || 0` and
///   `entry.delayMs != null ? entry.delayMs : RETRY_CONFIG.delayMs`
///
/// `||` and `!= null` are the JS operators, not Rust's: `0`, `""`, `false` and
/// `null` are all falsy for `attempts`, while only `null`/`undefined` fall back
/// for `delayMs`.
pub fn resolve_retry_entry(entry: Option<&serde_json::Value>) -> serde_json::Value {
    use serde_json::{json, Value};
    let Some(entry) = entry.filter(|value| !value.is_null()) else {
        return json!({ "attempts": 0, "delayMs": RETRY_CONFIG_DELAY_MS });
    };
    if entry.is_number() {
        return json!({ "attempts": entry, "delayMs": RETRY_CONFIG_DELAY_MS });
    }
    // Every other shape reads as an object; primitive property reads are
    // `undefined`, so `||` and `!= null` fall back the same way `{}` does.
    let attempts = match entry.get("attempts") {
        Some(value) if js_truthy(value) => value.clone(),
        _ => json!(0),
    };
    let delay_ms = match entry.get("delayMs") {
        None | Some(Value::Null) => json!(RETRY_CONFIG_DELAY_MS),
        Some(value) => value.clone(),
    };
    json!({ "attempts": attempts, "delayMs": delay_ms })
}

/// `Boolean(value)`.
fn js_truthy(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod runtime_config_remainder_tests {
    use super::*;

    #[test]
    fn http_status_matches_the_source_codes() {
        assert_eq!(HTTP_STATUS.len(), 12);
        assert_eq!(HTTP_RATE_LIMITED, 429);
        assert_eq!(HTTP_GATEWAY_TIMEOUT, 504);
        assert_eq!(
            HTTP_STATUS[0],
            ("BAD_REQUEST", 400),
            "object order is preserved"
        );
    }

    #[test]
    fn keep_alive_timeouts_share_one_value() {
        let timeouts = resolve_keep_alive_timeouts(None);
        assert_eq!(timeouts.keep_alive_timeout, DEFAULT_KEEPALIVE_TIMEOUT_MS);
        assert_eq!(timeouts.keep_alive_max_timeout, timeouts.keep_alive_timeout);

        let overridden = resolve_keep_alive_timeouts(Some("15000"));
        assert_eq!(overridden.keep_alive_timeout, 15000);
        assert_eq!(overridden.keep_alive_max_timeout, 15000);

        // A non-positive or unparsable override keeps the default.
        assert_eq!(
            resolve_keep_alive_timeouts(Some("0")).keep_alive_timeout,
            DEFAULT_KEEPALIVE_TIMEOUT_MS
        );
        assert_eq!(
            resolve_keep_alive_timeouts(Some("abc")).keep_alive_timeout,
            DEFAULT_KEEPALIVE_TIMEOUT_MS
        );
    }

    #[test]
    fn retry_entry_falls_back_for_null_and_absent() {
        let absent = resolve_retry_entry(None);
        assert_eq!(absent["attempts"], serde_json::json!(0));
        assert_eq!(absent["delayMs"], serde_json::json!(RETRY_CONFIG_DELAY_MS));

        let null = resolve_retry_entry(Some(&serde_json::Value::Null));
        assert_eq!(null["attempts"], serde_json::json!(0));
    }

    #[test]
    fn retry_entry_keeps_a_bare_number_verbatim() {
        // `typeof entry === "number"` — no clamping, no coercion.
        let five = resolve_retry_entry(Some(&serde_json::json!(5)));
        assert_eq!(five["attempts"], serde_json::json!(5));
        assert_eq!(five["delayMs"], serde_json::json!(RETRY_CONFIG_DELAY_MS));

        let negative = resolve_retry_entry(Some(&serde_json::json!(-3)));
        assert_eq!(
            negative["attempts"],
            serde_json::json!(-3),
            "negative survives"
        );

        let zero = resolve_retry_entry(Some(&serde_json::json!(0)));
        assert_eq!(zero["attempts"], serde_json::json!(0));
    }

    #[test]
    fn retry_entry_never_coerces_object_fields() {
        // `{attempts: "3"}` keeps the string; a typed field would have lost it.
        let string_attempts = resolve_retry_entry(Some(&serde_json::json!({"attempts": "3"})));
        assert_eq!(string_attempts["attempts"], serde_json::json!("3"));

        let array_attempts = resolve_retry_entry(Some(&serde_json::json!({"attempts": [1]})));
        assert_eq!(array_attempts["attempts"], serde_json::json!([1]));
    }

    #[test]
    fn retry_entry_applies_js_truthiness_and_null_checks() {
        // `attempts || 0`: falsy values collapse to 0.
        for falsy in [
            serde_json::json!(null),
            serde_json::json!(0),
            serde_json::json!(""),
            serde_json::json!(false),
        ] {
            let result = resolve_retry_entry(Some(&serde_json::json!({"attempts": falsy})));
            assert_eq!(result["attempts"], serde_json::json!(0), "{falsy}");
        }
        // `delayMs != null`: only null/absent fall back, so `0` is kept.
        let zero_delay = resolve_retry_entry(Some(&serde_json::json!({"delayMs": 0})));
        assert_eq!(zero_delay["delayMs"], serde_json::json!(0));
        let null_delay = resolve_retry_entry(Some(&serde_json::json!({"delayMs": null})));
        assert_eq!(
            null_delay["delayMs"],
            serde_json::json!(RETRY_CONFIG_DELAY_MS)
        );
    }

    #[test]
    fn an_oversized_env_value_does_not_fall_back() {
        // `parseInt` keeps every digit and the result stays finite and positive,
        // so it must not take the default branch. The stored `i64` saturates.
        assert_eq!(
            env_ms(Some("999999999999999999999"), DEFAULT_KEEPALIVE_TIMEOUT_MS),
            i64::MAX
        );
        // A negative overflow is not > 0 in JS either.
        assert_eq!(
            env_ms(Some("-999999999999999999999"), DEFAULT_KEEPALIVE_TIMEOUT_MS),
            DEFAULT_KEEPALIVE_TIMEOUT_MS
        );
    }
}
