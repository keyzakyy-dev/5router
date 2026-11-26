//! Port of the pure helpers and post-fetch shaping in `usage/groq.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseGroqDurationMs(value)` | [`parse_groq_duration_ms`] |
//! | `resetAtFromDuration(value)` | [`reset_at_from_duration`] |
//! | `buildRateLimitQuota(...)` | [`build_rate_limit_quota`] |
//! | `getGroqUsage` shaping | [`groq_usage_envelope`] |
//!
//! **Not ported:** `proxyAwareFetch`, the models-list request and the body
//! drain. The envelope is handed the response status plus the rate-limit
//! headers, which is all it reads.
//!
//! # Fidelity
//!
//! - The duration scanner is `/(\d+(?:\.\d+)?)(ms|s|m|h)/g` with the unit
//!   alternation in **that order**, so `"2ms"` is two milliseconds, not two
//!   minutes. A greedy digit run cannot backtrack into a match (no unit starts
//!   with a digit or `.`), so [`scan_durations`] never gives digits back.
//! - `matched` is tracked separately from the sum: a value with no match is
//!   `None`, while `"0s"` is `Some(0.0)`.
//! - `Date.now()` is injected as `now_ms` (ADR-060); the source reads the clock
//!   inside `resetAtFromDuration`.
//! - `buildRateLimitQuota` checks header **presence** before `Number()`, because
//!   `Number(null)` is `0` — a missing header must not become "0 remaining".

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::{number_value, reset_at_value};

/// One `x-ratelimit-*` header set, as `Headers.get` would see it.
pub fn header_value<'a>(headers: &[(&str, &'a str)], key: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| *value)
}

/// `parseGroqDurationMs(value)` — total millis, or `None` when nothing parsed.
pub fn parse_groq_duration_ms(value: Option<&str>) -> Option<f64> {
    let text = value?;
    scan_durations(text).map(|(total, _)| total)
}

/// The `/(\d+(?:\.\d+)?)(ms|s|m|h)/g` scan, returning `(sum, matched)`.
fn scan_durations(text: &str) -> Option<(f64, bool)> {
    let bytes = text.as_bytes();
    let mut total = 0.0;
    let mut matched = false;
    let mut index = 0;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        let mut end = index;
        if end + 1 < bytes.len() && bytes[end] == b'.' && bytes[end + 1].is_ascii_digit() {
            end += 1;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
        }
        let (unit, unit_len) = if bytes[end..].starts_with(b"ms") {
            (1.0, 2)
        } else if bytes[end..].starts_with(b"s") {
            (1_000.0, 1)
        } else if bytes[end..].starts_with(b"m") {
            (60_000.0, 1)
        } else if bytes[end..].starts_with(b"h") {
            (3_600_000.0, 1)
        } else {
            // No unit at this start: JS resumes scanning one byte later.
            index = start + 1;
            continue;
        };
        total += text[start..end].parse::<f64>().unwrap_or(0.0) * unit;
        matched = true;
        index = end + unit_len;
    }
    matched.then_some((total, matched))
}

/// `resetAtFromDuration(value)` with `Date.now()` injected.
pub fn reset_at_from_duration(value: Option<&str>, now_ms: f64) -> Value {
    match parse_groq_duration_ms(value) {
        Some(ms) => reset_at_value(Some(&json!(now_ms + ms))),
        None => Value::Null,
    }
}

/// `buildRateLimitQuota(headers, limitKey, remainingKey, resetKey)`.
pub fn build_rate_limit_quota(
    headers: &[(&str, &str)],
    limit_key: &str,
    remaining_key: &str,
    reset_key: &str,
    now_ms: f64,
) -> Option<Value> {
    let limit_raw = header_value(headers, limit_key)?;
    let remaining_raw = header_value(headers, remaining_key)?;

    let limit = js_to_number(&Value::String(limit_raw.to_string()));
    let remaining = js_to_number(&Value::String(remaining_raw.to_string()));
    if !limit.is_finite() || !remaining.is_finite() {
        return None;
    }

    let mut out = Map::new();
    out.insert("used".into(), number_value((limit - remaining).max(0.0)));
    out.insert("total".into(), number_value(limit));
    out.insert(
        "resetAt".into(),
        reset_at_from_duration(header_value(headers, reset_key), now_ms),
    );
    out.insert("unlimited".into(), json!(false));
    Some(Value::Object(out))
}

/// Post-fetch shaping of `getGroqUsage`.
pub fn groq_usage_envelope(
    api_key: Option<&str>,
    ok: bool,
    status: i64,
    headers: &[(&str, &str)],
    text: Option<&str>,
    now_ms: f64,
) -> Value {
    const PLAN: &str = "Groq";

    if !api_key.is_some_and(|key| !crate::trim(key).is_empty()) {
        return json!({ "message": "Groq API key not available. Add a key to view usage." });
    }
    if status == 401 || status == 403 {
        return json!({ "plan": PLAN, "message": "Groq authentication failed. Check the API key." });
    }
    if !ok {
        let err_text = text.unwrap_or("");
        let suffix = if err_text.is_empty() {
            String::new()
        } else {
            format!(": {}", err_text.chars().take(120).collect::<String>())
        };
        return json!({
            "plan": PLAN,
            "message": format!("Groq usage API error ({status}){suffix}"),
        });
    }

    let requests = build_rate_limit_quota(
        headers,
        "x-ratelimit-limit-requests",
        "x-ratelimit-remaining-requests",
        "x-ratelimit-reset-requests",
        now_ms,
    );
    let tokens = build_rate_limit_quota(
        headers,
        "x-ratelimit-limit-tokens",
        "x-ratelimit-remaining-tokens",
        "x-ratelimit-reset-tokens",
        now_ms,
    );

    if requests.is_none() && tokens.is_none() {
        return json!({
            "plan": PLAN,
            "message": "Groq connected. No rate-limit data reported for this key yet.",
            "quotas": {},
        });
    }

    let mut quotas = Map::new();
    if let Some(requests) = requests {
        quotas.insert("Requests".into(), requests);
    }
    if let Some(tokens) = tokens {
        quotas.insert("Tokens".into(), tokens);
    }
    json!({ "plan": PLAN, "quotas": Value::Object(quotas) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: f64 = 1_700_000_000_000.0;

    #[test]
    fn duration_scanner_matches_the_regex() {
        assert_eq!(parse_groq_duration_ms(Some("7.66s")), Some(7_660.0));
        assert_eq!(parse_groq_duration_ms(Some("2m59.56s")), Some(179_560.0));
        assert_eq!(parse_groq_duration_ms(Some("1h")), Some(3_600_000.0));
        // Alternation order: `ms` wins over `m`.
        assert_eq!(parse_groq_duration_ms(Some("2ms")), Some(2.0));
        assert_eq!(parse_groq_duration_ms(Some("250ms")), Some(250.0));
        assert_eq!(parse_groq_duration_ms(Some("1h2m3s")), Some(3_723_000.0));
        assert_eq!(parse_groq_duration_ms(Some("0s")), Some(0.0));
        // No unit → no match at all, not a zero.
        assert_eq!(parse_groq_duration_ms(Some("12")), None);
        assert_eq!(parse_groq_duration_ms(Some("1.m")), None);
        assert_eq!(parse_groq_duration_ms(Some("abc")), None);
        assert_eq!(parse_groq_duration_ms(Some("")), None);
        assert_eq!(parse_groq_duration_ms(None), None);
        // Unparseable fragments are skipped, the rest still sums.
        assert_eq!(parse_groq_duration_ms(Some("n/a 3s")), Some(3_000.0));
    }

    #[test]
    fn reset_adds_the_duration_to_the_injected_clock() {
        assert_eq!(
            reset_at_from_duration(Some("2m"), NOW),
            json!("2023-11-14T22:15:20.000Z")
        );
        assert_eq!(reset_at_from_duration(Some("junk"), NOW), Value::Null);
        assert_eq!(reset_at_from_duration(None, NOW), Value::Null);
    }

    #[test]
    fn quota_needs_both_presence_and_a_finite_number() {
        assert!(build_rate_limit_quota(&[], "l", "r", "t", NOW).is_none());
        assert!(build_rate_limit_quota(&[("l", "10")], "l", "r", "t", NOW).is_none());
        // Present but unparseable.
        assert!(build_rate_limit_quota(&[("l", "x"), ("r", "1")], "l", "r", "t", NOW).is_none());

        let quota = build_rate_limit_quota(
            &[("l", "100"), ("r", "40"), ("t", "30s")],
            "l",
            "r",
            "t",
            NOW,
        )
        .unwrap();
        assert_eq!(quota["used"], json!(60));
        assert_eq!(quota["total"], json!(100));
        assert_eq!(quota["unlimited"], json!(false));
        assert_eq!(quota["resetAt"], json!("2023-11-14T22:13:50.000Z"));
        // An empty value is `Number("") === 0`, which is finite.
        let zero = build_rate_limit_quota(&[("l", ""), ("r", "")], "l", "r", "t", NOW).unwrap();
        assert_eq!(zero["total"], json!(0));
        // Over-use clamps `used` at 0.
        let over = build_rate_limit_quota(&[("l", "5"), ("r", "9")], "l", "r", "t", NOW).unwrap();
        assert_eq!(over["used"], json!(0));
        // Header lookup is case-insensitive, like `Headers.get`.
        assert!(build_rate_limit_quota(&[("L", "1"), ("R", "1")], "l", "r", "t", NOW).is_some());
    }

    #[test]
    fn envelope_branches() {
        assert_eq!(
            groq_usage_envelope(None, true, 200, &[], None, NOW)["message"],
            json!("Groq API key not available. Add a key to view usage.")
        );
        assert_eq!(
            groq_usage_envelope(Some("   "), true, 200, &[], None, NOW)["message"],
            json!("Groq API key not available. Add a key to view usage.")
        );
        assert_eq!(
            groq_usage_envelope(Some("k"), false, 403, &[], None, NOW)["message"],
            json!("Groq authentication failed. Check the API key.")
        );
        assert_eq!(
            groq_usage_envelope(Some("k"), false, 500, &[], Some("boom"), NOW)["message"],
            json!("Groq usage API error (500): boom")
        );
        // A successful call with no headers is a message plus an empty object.
        let idle = groq_usage_envelope(Some("k"), true, 200, &[], None, NOW);
        assert_eq!(idle["quotas"], json!({}));
        assert_eq!(
            idle["message"],
            json!("Groq connected. No rate-limit data reported for this key yet.")
        );

        let headers = [
            ("x-ratelimit-limit-requests", "1000"),
            ("x-ratelimit-remaining-requests", "999"),
            ("x-ratelimit-reset-requests", "1m"),
            ("x-ratelimit-limit-tokens", "8000"),
            ("x-ratelimit-remaining-tokens", "7999"),
        ];
        let out = groq_usage_envelope(Some("k"), true, 200, &headers, None, NOW);
        assert_eq!(out["plan"], json!("Groq"));
        assert_eq!(out["quotas"]["Requests"]["used"], json!(1));
        assert_eq!(out["quotas"]["Tokens"]["total"], json!(8000));
        assert_eq!(out["quotas"]["Tokens"]["resetAt"], Value::Null);
        // Only one bucket present → only that row.
        let one = groq_usage_envelope(
            Some("k"),
            true,
            200,
            &[
                ("x-ratelimit-limit-tokens", "10"),
                ("x-ratelimit-remaining-tokens", "0"),
            ],
            None,
            NOW,
        );
        assert!(one["quotas"].get("Requests").is_none());
        assert_eq!(one["quotas"]["Tokens"]["used"], json!(10));
    }
}
