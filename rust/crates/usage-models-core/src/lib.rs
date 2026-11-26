//! Port of the pure halves of three modules:
//!
//! | JS | Rust |
//! |---|---|
//! | `usage/shared.js` `parseResetTime` | [`parse_reset_time`] |
//! | `usage/shared.js` `toFiniteNumber` | [`to_finite_number`] |
//! | `usage/shared.js` `normalizeCloudCodeProjectId` | [`normalize_cloud_code_project_id`] |
//! | `usage/kiro.js` `parseKiroQuotaData` | [`parse_kiro_quota_data`] |
//! | `tokenRefresh/providers.js` `classifyOAuthRefreshError` | [`classify_oauth_refresh_error`] |
//! | `tokenRefresh/providers.js` `buildRefreshBody` | [`build_refresh_body`] |
//! | `tokenRefresh/providers.js` `resolveRefreshUrl` | [`resolve_refresh_url`] |
//!
//! **Not ported:** every `refresh*Token` function and `getKiroUsage` — they are
//! `fetch` + timers + `dedupRefresh` and belong to Fase 4. The refresh *bodies*
//! and *URLs* they would send are pure and live here.
//!
//! # JS coercion reproduced
//!
//! - `parseResetTime` coerces with `new Date(value)`: a number is a Unix
//!   timestamp, a **numeric string** is matched by `/^\d+$/` (so `" 1700000000 "`
//!   is not numeric and goes through the date parser, which rejects it), and any
//!   unparseable input makes `toISOString()` **throw** — the source's `catch`
//!   turns that into `null`. A value `Date` cannot stringify is `null`.
//! - `toFiniteNumber` keeps a string number as a *number*; `"0x10"` is 16 and
//!   `"1e3"` is 1000, because it uses `Number`, not `parseFloat`.
//! - `parseKiroQuotaData` uses `||` and `?.`: `null`/`undefined` data throw
//!   (`TypeError`), a non-object that is not nullish reads as empty, and a
//!   non-string `resourceType` becomes `"unknown"`. `used`/`total` keep their
//!   original value, so `"10"` stays a string and `total - used` coerces.

use serde_json::{json, Map, Value};

use js_date_core::{days_from_civil, iso_from_days, iso_from_millis};
use js_number_core::{js_number_to_string, js_to_number};

// ---------------------------------------------------------------------------
// usage/shared.js
// ---------------------------------------------------------------------------

/// `parseResetTime(resetValue)`.
///
/// `None` is the source's `null`, including every case where `toISOString()`
/// throws (the `catch` returns `null`).
pub fn parse_reset_time(reset_value: Option<&Value>) -> Option<String> {
    // `if (!resetValue) return null;` — 0, "", null, false and NaN are all
    // rejected before any date logic runs.
    let value = reset_value.filter(|value| js_truthy(value))?;
    match value {
        Value::Number(number) => {
            let n = number.as_f64()?;
            iso_from_unix(n)
        }
        Value::String(text) => {
            // `/^\d+$/` then `Number(...)`; a padded or non-numeric string is
            // handed to the date parser instead.
            if text.bytes().all(|b| b.is_ascii_digit()) {
                return iso_from_unix(js_to_number(value));
            }
            iso_from_date_string(text)
        }
        // The source's last line is `return null`: a Date-object test and two
        // typeof checks cover every other input, so booleans, objects and
        // arrays never reach a constructor.
        Value::Bool(_) | Value::Array(_) | Value::Object(_) | Value::Null => None,
    }
}

/// A Unix timestamp in **ms or s**: below `1e12` is seconds.
fn iso_from_unix(value: f64) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let millis = if value < 1e12 { value * 1000.0 } else { value };
    if !millis.is_finite() {
        return None;
    }
    iso_from_millis(millis.trunc())
}

/// `new Date(str).toISOString()` for the formats the source actually receives:
/// an ISO 8601 date (`YYYY-MM-DD`) or date-time, optionally with a `Z`/offset.
/// Anything else is `None` (the source throws).
fn iso_from_date_string(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();

    let year = parse_digits(bytes, 0, 4)?;
    if bytes.get(4) != Some(&b'-') {
        return None;
    }
    let month = parse_digits(bytes, 5, 2)?;
    if bytes.get(7) != Some(&b'-') {
        return None;
    }
    let day = parse_digits(bytes, 8, 2)?;
    // V8 rejects an out-of-range month or a day outside `1..=31` (the ISO
    // grammar fails) but **rolls over** a valid-range day that the month does
    // not have: `new Date("2026-02-29")` is 2026-03-01. `days_from_civil`
    // normalises the overflow, so only the syntactic range is checked here.
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    // A bare date is UTC midnight.
    if bytes.len() == 10 {
        return iso_from_days(days_from_civil(year, month, day));
    }
    let sep = bytes.get(10)?;
    if *sep != b'T' && *sep != b't' && *sep != b' ' {
        return None;
    }
    let hour = parse_digits(bytes, 11, 2)?;
    if bytes.get(13) != Some(&b':') {
        return None;
    }
    let minute = parse_digits(bytes, 14, 2)?;
    let mut cursor = 16;
    let mut second = 0;
    let mut millis = 0;
    if bytes.get(cursor) == Some(&b':') {
        second = parse_digits(bytes, cursor + 1, 2)?;
        cursor += 3;
        if bytes.get(cursor) == Some(&b'.') {
            let start = cursor + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end == start {
                return None;
            }
            let digits = &trimmed[start..end];
            let mut frac = String::from(digits);
            frac.truncate(3);
            while frac.len() < 3 {
                frac.push('0');
            }
            millis = frac.parse().ok()?;
            cursor = end;
        }
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    // Offset: `Z` is UTC; `±HH:MM` is honoured; a trailing absence is local
    // time in JS, which this pure port cannot resolve, so only UTC forms are
    // accepted.
    let rest = &trimmed[cursor..];
    let offset_minutes = match rest {
        "Z" | "z" => 0,
        // No offset is local time in JS, which this pure port cannot resolve;
        // it is treated as UTC, matching the bare-date path.
        "" => 0,
        _ => {
            let sign = match rest.as_bytes().first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return None,
            };
            let (hh, mm) = parse_offset(&rest[1..])?;
            sign * (hh * 60 + mm)
        }
    };

    let utc_millis = days_from_civil(year, month, day) * 86_400_000
        + hour * 3_600_000
        + minute * 60_000
        + second * 1000
        + millis
        - offset_minutes * 60_000;
    iso_from_millis(utc_millis as f64)
}

fn parse_offset(text: &str) -> Option<(i64, i64)> {
    let bytes = text.as_bytes();
    let hh = parse_digits(bytes, 0, 2)?;
    if bytes.get(2) == Some(&b':') {
        let mm = parse_digits(bytes, 3, 2)?;
        return Some((hh, mm));
    }
    if bytes.len() == 4 {
        let mm = parse_digits(bytes, 2, 2)?;
        return Some((hh, mm));
    }
    None
}

fn parse_digits(bytes: &[u8], start: usize, len: usize) -> Option<i64> {
    let slice = bytes.get(start..start + len)?;
    let mut value = 0i64;
    for byte in slice {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    Some(value)
}

/// `toFiniteNumber(value, fallback = 0)`.
///
/// A finite number passes through; a non-empty **string** is `Number`-ed and
/// passes when finite; everything else is the fallback.
pub fn to_finite_number(value: Option<&Value>, fallback: f64) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(fallback),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let parsed = js_to_number(value.unwrap());
            if parsed.is_finite() {
                parsed
            } else {
                fallback
            }
        }
        _ => fallback,
    }
}

/// `normalizeCloudCodeProjectId(project)`.
pub fn normalize_cloud_code_project_id(project: Option<&Value>) -> Option<String> {
    match project? {
        Value::String(s) => {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Object(map) => match map.get("id") {
            Some(Value::String(id)) => {
                let trimmed = id.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }
            _ => None,
        },
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// usage/kiro.js
// ---------------------------------------------------------------------------

/// `parseKiroQuotaData(data)`.
///
/// Returns `None` where the source throws a `TypeError`: `data` is `null`,
/// `undefined`, or a non-object whose `usageBreakdownList` read fails. A
/// non-object primitive that *is* readable (number, string, bool) has no list
/// and no subscription, so it yields `{plan: "Kiro", quotas: {}}`.
pub fn parse_kiro_quota_data(data: Option<&Value>) -> Option<Value> {
    let data = data?;
    let object = match data {
        Value::Object(map) => Some(map),
        Value::Array(_) => None,
        // `(5).usageBreakdownList` is `undefined`; `"x".usageBreakdownList` too.
        Value::Null => return None,
        _ => None,
    };

    // `data.usageBreakdownList || []` then `.forEach(...)`: a truthy non-array
    // has no `forEach` and the source throws a `TypeError`.
    let usage_list: Vec<&Value> = match object
        .and_then(|map| map.get("usageBreakdownList"))
        .filter(|value| js_truthy(value))
    {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(_) => return None,
        None => Vec::new(),
    };

    let reset_source = object
        .and_then(|map| map.get("nextDateReset"))
        .filter(|value| js_truthy(value))
        .or_else(|| object.and_then(|map| map.get("resetDate")));
    let reset_at = parse_reset_time(reset_source);

    let mut quotas = Map::new();
    for breakdown in usage_list {
        // `breakdown.resourceType` on a nullish element throws a `TypeError`
        // (there is no `?.` on `breakdown` itself); any other primitive reads
        // every field as `undefined`.
        if breakdown.is_null() {
            return None;
        }
        let Value::Object(entry) = breakdown else {
            continue;
        };
        let resource_type = entry
            .get("resourceType")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| "unknown".to_string());

        let used = js_or_zero(entry.get("currentUsageWithPrecision"));
        let total = js_or_zero(entry.get("usageLimitWithPrecision"));
        quotas.insert(
            resource_type.clone(),
            quota_entry(&used, &total, reset_at.clone()),
        );

        // `if (breakdown.freeTrialInfo)` — any truthy value enters the branch;
        // a non-object then reads every sub-field as `undefined`.
        if let Some(free) = entry.get("freeTrialInfo").filter(|v| js_truthy(v)) {
            let free_used = js_or_zero(free.get("currentUsageWithPrecision"));
            let free_total = js_or_zero(free.get("usageLimitWithPrecision"));
            let expiry = free
                .get("freeTrialExpiry")
                .filter(|v| js_truthy(v))
                .cloned()
                .or_else(|| reset_at.clone().map(Value::String));
            quotas.insert(
                format!("{resource_type}_freetrial"),
                quota_entry(&free_used, &free_total, parse_reset_time(expiry.as_ref())),
            );
        }
    }

    let plan = object
        .and_then(|map| map.get("subscriptionInfo"))
        .and_then(|info| info.get("subscriptionTitle"))
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!("Kiro"));

    let mut out = Map::new();
    out.insert("plan".into(), plan);
    out.insert("quotas".into(), Value::Object(quotas));
    Some(Value::Object(out))
}

/// `value || 0` — the original value, not a coerced number.
fn js_or_zero(value: Option<&Value>) -> Value {
    match value {
        Some(value) if js_truthy(value) => value.clone(),
        _ => json!(0),
    }
}

/// `{ used, total, remaining: total - used, resetAt, unlimited: false }`.
fn quota_entry(used: &Value, total: &Value, reset_at: Option<String>) -> Value {
    // `total - used` runs ToNumber on both; a `NaN` (a non-numeric string on
    // either side) serialises as `null` in JSON.
    let difference = js_to_number(total) - js_to_number(used);
    let remaining = if difference.is_finite() {
        number_value(difference)
    } else {
        Value::Null
    };
    let mut out = Map::new();
    out.insert("used".into(), used.clone());
    out.insert("total".into(), total.clone());
    out.insert("remaining".into(), remaining);
    out.insert(
        "resetAt".into(),
        reset_at.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// An f64 as a JSON number, integral values as integers.
fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

// ---------------------------------------------------------------------------
// tokenRefresh/providers.js
// ---------------------------------------------------------------------------

/// `classifyOAuthRefreshError(errorText = "", status = 0)`.
///
/// JSON is parsed when possible; `code` falls through
/// `error.code || error || error_code`, `description` through
/// `error_description || message || errorText`. A marker is permanent when the
/// lowercased `"<code> <description>"` contains it.
pub fn classify_oauth_refresh_error(error_text: &str, status: i64) -> Value {
    let parsed: Option<Value> = if error_text.is_empty() {
        None
    } else {
        serde_json::from_str(error_text).ok()
    };

    let code = parsed
        .as_ref()
        .and_then(|p| p.get("error"))
        .and_then(|error| {
            error
                .get("code")
                .filter(|v| js_truthy(v))
                .or(Some(error).filter(|v| js_truthy(v)))
        })
        // `parsed?.error?.code || parsed?.error || parsed?.error_code || ""`
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|p| p.get("error_code"))
                .filter(|v| js_truthy(v))
        })
        .cloned()
        .unwrap_or_else(|| json!(""));

    let description = parsed
        .as_ref()
        .and_then(|p| p.get("error_description"))
        .filter(|v| js_truthy(v))
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|p| p.get("message"))
                .filter(|v| js_truthy(v))
        })
        .cloned()
        .unwrap_or_else(|| {
            if error_text.is_empty() {
                json!("")
            } else {
                json!(error_text)
            }
        });

    // Template literal `\`${code} ${description}\`` uses JS `String()`.
    let combined = format!("{} {}", js_string(&code), js_string(&description)).to_lowercase();
    let permanent = [
        "refresh_token_expired",
        "refresh_token_reused",
        "refresh_token_invalidated",
        "invalid_grant",
    ]
    .iter()
    .any(|marker| combined.contains(marker));

    let mut out = Map::new();
    out.insert("status".into(), json!(status));
    out.insert("code".into(), code);
    out.insert("description".into(), description);
    out.insert("permanent".into(), json!(permanent));
    Value::Object(out)
}

/// `String(value)` — JS `toString`, used only for the `\`${code} ${desc}\``
/// template literal.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// The `config` fields `buildRefreshBody` reads.
#[derive(Default)]
pub struct RefreshConfig<'a> {
    pub client_id: Option<&'a Value>,
    pub client_secret: Option<&'a Value>,
}

impl<'a> RefreshConfig<'a> {
    pub fn from_value(config: Option<&'a Value>) -> Self {
        Self {
            client_id: config.and_then(|c| c.get("clientId")),
            client_secret: config.and_then(|c| c.get("clientSecret")),
        }
    }
}

/// The profile fields `buildRefreshBody` and `resolveRefreshUrl` read.
#[derive(Default)]
pub struct RefreshProfile<'a> {
    pub body_format: Option<&'a str>,
    /// `None` is the source's `undefined` (include the secret).
    pub include_client_secret: Option<&'a Value>,
    pub url: Option<String>,
}

/// `buildRefreshBody(profile, config, refreshToken)` → `(format, body)`.
///
/// `format` is `"form"` unless `profile.bodyFormat === "json"` (case-sensitive).
/// The form body is `URLSearchParams`-encoded, so a missing `clientId` is the
/// literal string `"undefined"`, exactly as the source emits it.
pub fn build_refresh_body(
    profile: &RefreshProfile<'_>,
    config: &RefreshConfig<'_>,
    refresh_token: Option<&Value>,
) -> (String, String) {
    let is_json = profile.body_format == Some("json");
    let include_secret = match profile.include_client_secret {
        None => true,
        Some(Value::Bool(b)) => *b,
        // A function profile is the caller's decision; `RefreshProfile` has no
        // function slot, so a non-bool value means "include".
        Some(_) => true,
    };

    // `URLSearchParams(payload)` stringifies an absent key as "undefined";
    // `JSON.stringify` drops it instead, hence the two flags.
    let client_id_defined = config.client_id.is_some();
    let refresh_token_defined = refresh_token.is_some();
    let client_id = config
        .client_id
        .map(js_string)
        .unwrap_or_else(|| "undefined".to_string());
    let refresh_token = refresh_token
        .map(js_string)
        .unwrap_or_else(|| "undefined".to_string());

    let mut pairs: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".to_string()),
        ("refresh_token", refresh_token.clone()),
        ("client_id", client_id.clone()),
    ];
    if include_secret {
        if let Some(secret) = config.client_secret.filter(|v| js_truthy(v)) {
            pairs.push(("client_secret", js_string(secret)));
        }
    }

    if is_json {
        // `JSON.stringify({...})` keeps insertion order and **drops** an
        // `undefined` client_id / refresh_token instead of writing "undefined"
        // (the form path stringifies them). `client_secret` is only present when
        // it was included, which `pairs` already encodes.
        let mut map = Map::new();
        map.insert("grant_type".into(), json!("refresh_token"));
        if refresh_token_defined {
            map.insert("refresh_token".into(), json!(refresh_token));
        }
        if client_id_defined {
            map.insert("client_id".into(), json!(client_id));
        }
        if let Some(secret) = pairs.iter().find(|(k, _)| *k == "client_secret") {
            map.insert("client_secret".into(), json!(secret.1));
        }
        let body = serde_json::to_string(&Value::Object(map)).unwrap_or_default();
        ("json".to_string(), body)
    } else {
        let body = pairs
            .iter()
            .map(|(key, value)| format!("{}={}", key, form_encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        ("form".to_string(), body)
    }
}

/// `URLSearchParams` form encoding.
fn form_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(*byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `resolveRefreshUrl(provider, config, profile)`.
///
/// The profile's `url()` wins; otherwise `config.refreshUrl`, then
/// `PROVIDER_OAUTH[provider].tokenUrl`. `None` is the source's `null`.
pub fn resolve_refresh_url(
    profile_url: Option<&str>,
    config: Option<&Value>,
    oauth_token_url: Option<&str>,
) -> Option<String> {
    profile_url
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            config
                .and_then(|c| c.get("refreshUrl"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| oauth_token_url.map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reset(value: Value) -> Option<String> {
        parse_reset_time(Some(&value))
    }

    #[test]
    fn falsy_reset_values_are_null() {
        assert_eq!(parse_reset_time(None), None);
        assert_eq!(reset(json!(null)), None);
        assert_eq!(reset(json!(0)), None);
        // `""` is falsy, so the date parser never runs.
        assert_eq!(reset(json!("")), None);
    }

    #[test]
    fn numeric_reset_values_are_unix_timestamps() {
        // `"0"` is a truthy string matching /^\d+$/ -> epoch.
        assert_eq!(reset(json!("0")), Some("1970-01-01T00:00:00.000Z".into()));
        assert_eq!(
            reset(json!(1700000000)),
            Some("2023-11-14T22:13:20.000Z".into())
        );
        assert_eq!(
            reset(json!(1700000000000i64)),
            Some("2023-11-14T22:13:20.000Z".into())
        );
        assert_eq!(
            reset(json!("1700000000")),
            Some("2023-11-14T22:13:20.000Z".into())
        );
        // Padded digits fail /^\d+$/ and the date parser rejects them.
        assert_eq!(reset(json!(" 1700000000 ")), None);
        assert_eq!(reset(json!("12abc")), None);
        assert_eq!(reset(json!("abc")), None);
        assert_eq!(reset(json!("  ")), None);
    }

    #[test]
    fn date_strings_are_iso_parsed() {
        assert_eq!(
            reset(json!("2026-01-15T10:00:00Z")),
            Some("2026-01-15T10:00:00.000Z".into())
        );
        assert_eq!(
            reset(json!("2026-01-15")),
            Some("2026-01-15T00:00:00.000Z".into())
        );
        assert_eq!(
            reset(json!("2026-01-15T10:00:00.5Z")),
            Some("2026-01-15T10:00:00.500Z".into())
        );
        assert_eq!(
            reset(json!("2026-01-15T10:00:00+02:00")),
            Some("2026-01-15T08:00:00.000Z".into())
        );
        assert_eq!(reset(json!("not a date")), None);
        assert_eq!(reset(json!("2026-13-01")), None);
    }

    #[test]
    fn the_seconds_milliseconds_switchover_is_1e12() {
        assert_eq!(
            reset(json!(1_000_000_000_000i64)),
            Some("2001-09-09T01:46:40.000Z".into())
        );
        // Below 1e12 it is treated as seconds, so ×1000 lands in the year 033658.
        assert_eq!(
            reset(json!(999_999_999_999i64)),
            Some("+033658-09-27T01:46:39.000Z".into())
        );
        assert_eq!(reset(json!(-1)), Some("1969-12-31T23:59:59.000Z".into()));
    }

    #[test]
    fn non_primitives_never_reach_a_date_constructor() {
        // `if (!resetValue) return null` runs first: `false` and `[]` are gone.
        assert_eq!(reset(json!(true)), None);
        assert_eq!(reset(json!(false)), None);
        assert_eq!(reset(json!([])), None);
        assert_eq!(reset(json!([1])), None);
        assert_eq!(reset(json!({})), None);
        assert_eq!(reset(json!(f64::NAN)), None);
        assert_eq!(reset(json!(f64::INFINITY)), None);
    }

    #[test]
    fn to_finite_number_matches_fs_number() {
        let f = |v: Value| to_finite_number(Some(&v), 0.0);
        assert_eq!(f(json!(5)), 5.0);
        assert_eq!(f(json!(5.5)), 5.5);
        assert_eq!(f(json!("5")), 5.0);
        assert_eq!(f(json!(" 5 ")), 5.0);
        assert_eq!(f(json!("")), 0.0);
        assert_eq!(f(json!("  ")), 0.0);
        assert_eq!(f(json!("abc")), 0.0);
        assert_eq!(f(json!(null)), 0.0);
        assert_eq!(f(json!(true)), 0.0);
        assert_eq!(f(json!([])), 0.0);
        assert_eq!(f(json!({})), 0.0);
        assert_eq!(f(json!(f64::NAN)), 0.0);
        assert_eq!(f(json!(f64::INFINITY)), 0.0);
        assert_eq!(f(json!("0x10")), 16.0);
        assert_eq!(f(json!("1e3")), 1000.0);
        assert_eq!(to_finite_number(Some(&json!("x")), 7.0), 7.0);
        assert_eq!(to_finite_number(Some(&json!(f64::NAN)), 7.0), 7.0);
        assert_eq!(to_finite_number(None, 7.0), 7.0);
    }

    #[test]
    fn project_ids_trim_and_require_a_string_id() {
        let n = |v: Value| normalize_cloud_code_project_id(Some(&v));
        assert_eq!(n(json!("abc")), Some("abc".into()));
        assert_eq!(n(json!("  abc  ")), Some("abc".into()));
        assert_eq!(n(json!("   ")), None);
        assert_eq!(n(json!(5)), None);
        assert_eq!(n(json!({})), None);
        assert_eq!(n(json!({"id": "p"})), Some("p".into()));
        assert_eq!(n(json!({"id": " p "})), Some("p".into()));
        assert_eq!(n(json!({"id": ""})), None);
        assert_eq!(n(json!({"id": 5})), None);
        assert_eq!(normalize_cloud_code_project_id(None), None);
    }

    #[test]
    fn classifying_a_refresh_error_marks_permanent_codes() {
        let c = |text: &str, status: i64| {
            let value = classify_oauth_refresh_error(text, status);
            (
                value["status"].clone(),
                value["code"].clone(),
                value["description"].clone(),
                value["permanent"].clone(),
            )
        };
        assert_eq!(c("", 0), (json!(0), json!(""), json!(""), json!(false)));
        assert_eq!(
            c("not json", 401),
            (json!(401), json!(""), json!("not json"), json!(false))
        );
        assert_eq!(
            c("{\"error\":\"invalid_grant\"}", 400),
            (
                json!(400),
                json!("invalid_grant"),
                json!("{\"error\":\"invalid_grant\"}"),
                json!(true)
            )
        );
        assert_eq!(
            c("{\"error\":{\"code\":\"refresh_token_expired\"}}", 400).3,
            json!(true)
        );
        assert_eq!(
            c("{\"error_description\":\"Refresh Token Expired\"}", 400).3,
            json!(false),
            "description alone is not lowercased-marker-matched unless it contains one"
        );
        assert_eq!(
            c("{\"error_code\":\"invalid_grant\"}", 400).1,
            json!("invalid_grant")
        );
        assert_eq!(c("{\"message\":\"invalid_grant\"}", 400).1, json!(""));
        assert_eq!(c("{\"error\":\"other\"}", 400).3, json!(false));
        assert_eq!(c("null", 200).1, json!(""));
        assert_eq!(c("null", 200).2, json!("null"));
        assert_eq!(c("{\"error\":0}", 400).1, json!(""));
        assert_eq!(c("{\"error\":{\"code\":5}}", 400).1, json!(5));
    }

    #[test]
    fn refresh_body_is_form_unless_the_profile_says_json() {
        let cfg = RefreshConfig {
            client_id: Some(&json!("c")),
            client_secret: Some(&json!("s")),
        };
        let profile = RefreshProfile::default();
        assert_eq!(
            build_refresh_body(&profile, &cfg, Some(&json!("rt"))),
            (
                "form".to_string(),
                "grant_type=refresh_token&refresh_token=rt&client_id=c&client_secret=s".to_string()
            )
        );

        let json_profile = RefreshProfile {
            body_format: Some("json"),
            ..Default::default()
        };
        assert_eq!(
            build_refresh_body(&json_profile, &cfg, Some(&json!("rt"))),
            (
                "json".to_string(),
                "{\"grant_type\":\"refresh_token\",\"refresh_token\":\"rt\",\"client_id\":\"c\",\"client_secret\":\"s\"}"
                    .to_string()
            )
        );

        let no_secret = RefreshProfile {
            include_client_secret: Some(&json!(false)),
            ..Default::default()
        };
        assert!(build_refresh_body(&no_secret, &cfg, Some(&json!("rt")))
            .1
            .find("client_secret")
            .is_none());

        // A missing clientId is the literal "undefined", as URLSearchParams emits.
        assert_eq!(
            build_refresh_body(&profile, &RefreshConfig::default(), Some(&json!("rt"))).1,
            "grant_type=refresh_token&refresh_token=rt&client_id=undefined"
        );
    }

    #[test]
    fn refresh_url_prefers_the_profile_then_config_then_oauth() {
        assert_eq!(
            resolve_refresh_url(
                Some("https://p"),
                Some(&json!({"refreshUrl": "https://c"})),
                Some("https://o")
            ),
            Some("https://p".into())
        );
        assert_eq!(
            resolve_refresh_url(
                None,
                Some(&json!({"refreshUrl": "https://c"})),
                Some("https://o")
            ),
            Some("https://c".into())
        );
        assert_eq!(
            resolve_refresh_url(None, Some(&json!({})), Some("https://o")),
            Some("https://o".into())
        );
        assert_eq!(resolve_refresh_url(None, None, None), None);
    }

    #[test]
    fn quota_data_rejects_nullish_and_reads_the_breakdown() {
        assert!(parse_kiro_quota_data(None).is_none());
        assert!(parse_kiro_quota_data(Some(&json!(null))).is_none());
        // A primitive is readable and reads as empty.
        assert_eq!(
            parse_kiro_quota_data(Some(&json!(5))).unwrap(),
            json!({"plan": "Kiro", "quotas": {}})
        );
        assert_eq!(
            parse_kiro_quota_data(Some(&json!({}))).unwrap(),
            json!({"plan": "Kiro", "quotas": {}})
        );
    }

    #[test]
    fn quota_entries_carry_used_total_and_reset() {
        let data = json!({
            "subscriptionInfo": {"subscriptionTitle": "Pro"},
            "nextDateReset": 1700000000,
            "usageBreakdownList": [
                {"resourceType": "AGENTIC_REQUEST", "currentUsageWithPrecision": 10,
                 "usageLimitWithPrecision": 100}
            ]
        });
        assert_eq!(
            parse_kiro_quota_data(Some(&data)).unwrap(),
            json!({
                "plan": "Pro",
                "quotas": {
                    "agentic_request": {
                        "used": 10, "total": 100, "remaining": 90,
                        "resetAt": "2023-11-14T22:13:20.000Z", "unlimited": false
                    }
                }
            })
        );
    }

    #[test]
    fn a_free_trial_becomes_its_own_quota() {
        let data = json!({
            "resetDate": "2026-01-15T10:00:00Z",
            "usageBreakdownList": [{
                "resourceType": "AGENTIC_REQUEST",
                "currentUsageWithPrecision": 5,
                "usageLimitWithPrecision": 50,
                "freeTrialInfo": {
                    "currentUsageWithPrecision": 1,
                    "usageLimitWithPrecision": 10,
                    "freeTrialExpiry": 1800000000
                }
            }]
        });
        let out = parse_kiro_quota_data(Some(&data)).unwrap();
        assert_eq!(
            out["quotas"]["agentic_request_freetrial"]["resetAt"],
            json!("2027-01-15T08:00:00.000Z")
        );
        assert_eq!(out["quotas"]["agentic_request"]["remaining"], json!(45));
    }

    #[test]
    fn non_string_resource_types_become_unknown_and_values_are_kept() {
        let data = json!({
            "usageBreakdownList": [
                {"resourceType": null, "currentUsageWithPrecision": null, "usageLimitWithPrecision": null},
                {"resourceType": "  Mixed  ", "currentUsageWithPrecision": "10", "usageLimitWithPrecision": "100"}
            ]
        });
        let out = parse_kiro_quota_data(Some(&data)).unwrap();
        // Merged: the second entry overwrites the first's "unknown" bucket.
        assert_eq!(out["quotas"]["unknown"]["used"], json!(0));
        // The resource type is lowercased but NOT trimmed, and the values stay
        // as the strings the source kept.
        assert_eq!(out["quotas"]["  mixed  "]["used"], json!("10"));
        assert_eq!(out["quotas"]["  mixed  "]["total"], json!("100"));
        assert_eq!(out["quotas"]["  mixed  "]["remaining"], json!(90));
    }

    #[test]
    fn a_null_breakdown_entry_throws_but_other_primitives_are_skipped() {
        // `breakdown.resourceType` on `null` throws; this is the source's
        // `TypeError`, reported as `None`.
        assert!(
            parse_kiro_quota_data(Some(&json!({"usageBreakdownList": [null, 5, "x"]}))).is_none()
        );
        assert_eq!(
            parse_kiro_quota_data(Some(&json!({"usageBreakdownList": [5, "x"]}))).unwrap(),
            json!({"plan": "Kiro", "quotas": {}})
        );
    }

    #[test]
    fn a_truthy_non_array_breakdown_list_throws() {
        assert!(
            parse_kiro_quota_data(Some(&json!({"usageBreakdownList": "not a list"}))).is_none()
        );
    }

    #[test]
    fn an_impossible_calendar_day_rolls_over() {
        // V8 accepts a day in 1..=31 and rolls the overflow into the next month.
        assert_eq!(
            reset(json!("2026-02-29")),
            Some("2026-03-01T00:00:00.000Z".into())
        );
        assert_eq!(reset(json!("2026-01-32")), None);
    }

    #[test]
    fn the_default_reset_is_null() {
        let data = json!({"usageBreakdownList": [{"resourceType": "B", "freeTrialInfo": {}}]});
        let out = parse_kiro_quota_data(Some(&data)).unwrap();
        assert_eq!(out["quotas"]["b"]["resetAt"], json!(null));
        assert_eq!(out["quotas"]["b_freetrial"]["resetAt"], json!(null));
    }

    #[test]
    fn an_empty_resource_type_falls_back_to_unknown() {
        let data = json!({"usageBreakdownList": [{"resourceType": ""}]});
        assert_eq!(
            parse_kiro_quota_data(Some(&data)).unwrap()["quotas"]["unknown"]["used"],
            json!(0)
        );
    }
}
