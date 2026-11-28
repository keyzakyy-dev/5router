//! Port of the pure shaping helpers in `open-sse/services/usage/codex.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `toIsoDate(value)` | [`to_iso_date`] |
//! | `errorMessage(value, fallback)` | [`error_message`] |
//! | `getCodexAccountId(psd)` | [`get_codex_account_id`] |
//! | `getCodexRateLimitBody(snapshot)` | [`get_codex_rate_limit_body`] |
//! | `formatCodexWindow(window)` | [`format_codex_window`] |
//! | `appendCodexQuotaWindows(quotas, prefix, snapshot)` | [`append_codex_quota_windows`] |
//! | `getCodexReviewRateLimit(data)` | [`get_codex_review_rate_limit`] |
//! | `getCodexSparkRateLimit(data)` | [`get_codex_spark_rate_limit`] |
//!
//! **Not ported:** `getCodexUsage`, `getCodexRateLimitResetCredits`,
//! `consumeCodexRateLimitResetCredit` — `proxyAwareFetch` and response streams.
//!
//! # Fidelity
//!
//! - `toIsoDate` scales a **number** below `1e12` from seconds, but hands a
//!   string straight to `new Date`. `new Date(null)` is epoch 0 while `null`
//!   itself returns `null` first, and a `true` becomes 1 ms.
//! - `errorMessage` prefers `value.message` when it is a string, then
//!   `JSON.stringify`, so a non-string `message` is serialised with it.
//! - Both rate-limit finders throw a `TypeError` on `null` data (no optional
//!   chaining on `data`), reported as `None` here; a `null` *snapshot* in
//!   `getCodexRateLimitBody` is the ordinary `null`.
//! - `appendCodexQuotaWindows` reports whether it added anything and writes the
//!   `session` / `weekly` keys (prefixed when `prefix` is non-empty).

use serde_json::{json, Map, Value};

use js_number_core::js_number_to_string;

use crate::reset_at_value;

/// `toIsoDate(value)`.
pub fn to_iso_date(value: Option<&Value>) -> Option<String> {
    let value = value.filter(|v| js_truthy(v))?;
    let millis = match value {
        Value::Number(n) => {
            let x = n.as_f64()?;
            if x < 1e12 {
                x * 1000.0
            } else {
                x
            }
        }
        // `new Date(true)` is 1 ms; `false` never reaches here (falsy).
        Value::Bool(_) => 1.0,
        // `new Date(string)` in UTC terms — `parseResetTime`'s parser.
        Value::String(_) | Value::Array(_) | Value::Object(_) => {
            return crate::js_date_value_to_millis(value).and_then(js_date_core::iso_from_millis)
        }
        Value::Null => return None,
    };
    js_date_core::iso_from_millis(millis)
}

/// `errorMessage(value, fallback)`.
pub fn error_message(value: Option<&Value>, fallback: &str) -> String {
    let Some(value) = value else {
        return fallback.to_string();
    };
    if !js_truthy(value) {
        return fallback.to_string();
    }
    match value {
        Value::String(s) => s.clone(),
        Value::Object(map) => match map.get("message") {
            Some(Value::String(message)) => message.clone(),
            _ => js_number_core::js_json_stringify(value),
        },
        _ => js_number_core::js_json_stringify(value),
    }
}

/// `getCodexAccountId(providerSpecificData)`.
pub fn get_codex_account_id(provider_specific_data: Option<&Value>) -> Option<String> {
    let psd = provider_specific_data?;
    for key in ["workspaceId", "accountId", "chatgptAccountId"] {
        if let Some(Value::String(id)) = psd.get(key) {
            if !id.is_empty() {
                return Some(id.clone());
            }
        }
    }
    None
}

/// `getCodexRateLimitBody(snapshot)`.
///
/// A non-object or an array is `None`; a `snapshot.rate_limit` object wins over
/// the snapshot itself.
pub fn get_codex_rate_limit_body(snapshot: Option<&Value>) -> Option<Value> {
    let snapshot = snapshot?;
    if !snapshot.is_object() || snapshot.is_array() {
        return None;
    }
    match snapshot.get("rate_limit") {
        Some(limit) if limit.is_object() => Some(limit.clone()),
        _ => Some(snapshot.clone()),
    }
}

/// `formatCodexWindow(window)` — the 0–100 percentage bar.
pub fn format_codex_window(window: Option<&Value>) -> Value {
    let raw = window.and_then(|w| w.get("used_percent").or_else(|| w.get("percent_used")));
    // `toFiniteNumber(x, 0)` — a non-numeric string and `NaN` both become 0
    // (not `Number`'s `NaN`), then `Math.max(0, Math.min(100, x))` clamps.
    let used = usage_models_core::to_finite_number(raw, 0.0);
    let used = used.clamp(0.0, 100.0);

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(100));
    out.insert("remaining".into(), number_value((100.0 - used).max(0.0)));
    out.insert(
        "resetAt".into(),
        reset_at_value(
            window
                .and_then(|w| {
                    w.get("reset_at")
                        .or_else(|| w.get("resets_at"))
                        .or_else(|| w.get("resetAt"))
                })
                .filter(|v| !v.is_null()),
        ),
    );
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `appendCodexQuotaWindows(quotas, prefix, snapshot)`.
///
/// Returns whether any window was written; the caller merges `quotas` into its
/// map. Insertion order is `session` then `weekly`.
pub fn append_codex_quota_windows(
    quotas: &mut Map<String, Value>,
    prefix: &str,
    snapshot: Option<&Value>,
) -> bool {
    let Some(rate_limit) = get_codex_rate_limit_body(snapshot) else {
        return false;
    };
    let pick = |a: &str, b: &str| -> Option<Value> {
        rate_limit
            .get(a)
            .filter(|v| js_truthy(v))
            .or_else(|| rate_limit.get(b).filter(|v| js_truthy(v)))
            .or_else(|| snapshot.and_then(|s| s.get(a)).filter(|v| js_truthy(v)))
            .or_else(|| snapshot.and_then(|s| s.get(b)).filter(|v| js_truthy(v)))
            .cloned()
    };
    let primary = pick("primary_window", "primary");
    let secondary = pick("secondary_window", "secondary");

    let key = |suffix: &str| {
        if prefix.is_empty() {
            suffix.to_string()
        } else {
            format!("{prefix}_{suffix}")
        }
    };
    let mut added = false;
    if let Some(primary) = primary {
        quotas.insert(key("session"), format_codex_window(Some(&primary)));
        added = true;
    }
    if let Some(secondary) = secondary {
        quotas.insert(key("weekly"), format_codex_window(Some(&secondary)));
        added = true;
    }
    added
}

/// `getCodexReviewRateLimit(data)`.
///
/// The first `||` pair is a truthiness test on the raw values; the
/// `additional_rate_limits` fallback lowercases `limit_name || metered_feature ||
/// id` and accepts an exact or `includes("review")` match.
pub fn get_codex_review_rate_limit(data: Option<&Value>) -> Option<Value> {
    let data = data?;
    reject_null(data)?;
    if let Some(found) = first_truthy(data, &["code_review_rate_limit", "review_rate_limit"]) {
        return Some(found);
    }
    let by_id = data
        .get("rate_limits_by_limit_id")
        .filter(|v| v.is_object() && !v.is_array());
    if let Some(by_id) = by_id {
        if let Some(found) = first_truthy(by_id, &["code_review", "codex_review", "review"]) {
            return Some(found);
        }
    }
    find_additional(
        data,
        &["code_review", "codex_review", "review"],
        true,
        "review",
    )
}

/// `getCodexSparkRateLimit(data)`.
pub fn get_codex_spark_rate_limit(data: Option<&Value>) -> Option<Value> {
    let data = data?;
    reject_null(data)?;
    if let Some(found) = first_truthy(
        data,
        &["spark_rate_limit", "gpt_5_3_codex_spark_rate_limit"],
    ) {
        return Some(found);
    }
    let by_id = data
        .get("rate_limits_by_limit_id")
        .filter(|v| v.is_object() && !v.is_array());
    if let Some(by_id) = by_id {
        if let Some(found) = first_truthy(
            by_id,
            &["gpt-5.3-codex-spark", "gpt_5_3_codex_spark", "spark"],
        ) {
            return Some(found);
        }
    }
    let spark_matches = |id: &str| id.contains("spark") || id.contains("5.3-codex-spark");
    find_additional_with(data, spark_matches)
}

/// `data.code_review_rate_limit || data.review_rate_limit` style lookup: the
/// first truthy value among `keys`.
fn first_truthy(data: &Value, keys: &[&str]) -> Option<Value> {
    keys.iter()
        .filter_map(|key| data.get(*key))
        .find(|value| js_truthy(value))
        .cloned()
}

/// A `null` `data` is a `TypeError` in the source.
fn reject_null(data: &Value) -> Option<()> {
    if data.is_null() {
        None
    } else {
        Some(())
    }
}

fn find_additional(
    data: &Value,
    exact_ids: &[&str],
    allow_includes: bool,
    includes_needle: &str,
) -> Option<Value> {
    find_additional_with(data, |id| {
        exact_ids.contains(&id) || (allow_includes && id.contains(includes_needle))
    })
}

fn find_additional_with<F: Fn(&str) -> bool>(data: &Value, matches: F) -> Option<Value> {
    let additional = data
        .get("additional_rate_limits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    additional.into_iter().find(|entry| {
        // `String(entry?.limit_name || entry?.metered_feature || entry?.id || "")`
        let text = ["limit_name", "metered_feature", "id"]
            .iter()
            .filter_map(|key| entry.get(*key))
            .find(|value| js_truthy(value))
            .map(js_string)
            .unwrap_or_default();
        matches(&text.to_lowercase())
    })
}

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

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// Post-fetch shaping of `getCodexUsage`.
///
/// `ok`/`status`/`json` are the one GET to `usage.url`; everything below the
/// status guard is pure.
pub fn codex_usage_envelope(ok: bool, status: i64, json: Option<&Value>) -> Value {
    if !ok {
        return json!({
            "message": format!(
                "Codex connected. Usage API temporarily unavailable ({status})."
            ),
        });
    }
    let data = json.filter(|v| v.is_object());
    // `data.rate_limit || data.rate_limits || data.rate_limits_by_limit_id?.codex || {}`
    let normal_rate_limit = data
        .and_then(|d| first_truthy(d, &["rate_limit", "rate_limits"]))
        .or_else(|| {
            data.and_then(|d| d.get("rate_limits_by_limit_id"))
                .filter(|v| js_truthy(v))
                .and_then(|by_id| by_id.get("codex").filter(|v| js_truthy(v)).cloned())
        })
        .unwrap_or_else(|| json!({}));
    let review_rate_limit = get_codex_review_rate_limit(data);
    let spark_rate_limit = get_codex_spark_rate_limit(data);
    let available_reset_credits = usage_models_core::to_finite_number(
        data.and_then(|d| d.get("rate_limit_reset_credits"))
            .and_then(|c| c.get("available_count")),
        0.0,
    )
    .max(0.0);

    let mut quotas = Map::new();
    append_codex_quota_windows(&mut quotas, "", Some(&normal_rate_limit));
    if let Some(review) = review_rate_limit.as_ref() {
        append_codex_quota_windows(&mut quotas, "review", Some(review));
    }
    if let Some(spark) = spark_rate_limit.as_ref() {
        append_codex_quota_windows(&mut quotas, "spark", Some(spark));
    }

    let limit_reached = |snapshot: Option<&Value>| {
        get_codex_rate_limit_body(snapshot)
            .and_then(|body| body.get("limit_reached").filter(|v| js_truthy(v)).cloned())
            .unwrap_or(json!(false))
    };

    let plan = data
        .and_then(|d| d.get("plan_type").filter(|v| js_truthy(v)).cloned())
        .or_else(|| {
            data.and_then(|d| d.get("summary"))
                .filter(|v| js_truthy(v))
                .and_then(|summary| summary.get("plan").filter(|v| js_truthy(v)).cloned())
        })
        .unwrap_or_else(|| json!("unknown"));

    json!({
        "plan": plan,
        "limitReached": limit_reached(Some(&normal_rate_limit)),
        "reviewLimitReached": limit_reached(review_rate_limit.as_ref()),
        "sparkLimitReached": limit_reached(spark_rate_limit.as_ref()),
        "resetCredits": { "availableCount": number_value(available_reset_credits) },
        "quotas": Value::Object(quotas),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn iso_dates_scale_seconds_but_not_strings() {
        assert_eq!(
            to_iso_date(Some(&json!(1_700_000_000))),
            Some("2023-11-14T22:13:20.000Z".into())
        );
        assert_eq!(
            to_iso_date(Some(&json!(1_700_000_000_000i64))),
            Some("2023-11-14T22:13:20.000Z".into())
        );
        assert_eq!(
            to_iso_date(Some(&json!("2026-01-15"))),
            Some("2026-01-15T00:00:00.000Z".into())
        );
        assert_eq!(
            to_iso_date(Some(&json!(true))),
            Some("1970-01-01T00:00:00.001Z".into())
        );
        for falsy in [json!(null), json!(0), json!("")] {
            assert_eq!(to_iso_date(Some(&falsy)), None, "{falsy}");
        }
        assert_eq!(to_iso_date(Some(&json!("bogus"))), None);
        assert_eq!(to_iso_date(Some(&json!([]))), None);
        assert_eq!(to_iso_date(None), None);
    }

    #[test]
    fn error_message_prefers_a_string_message_then_serialises() {
        assert_eq!(error_message(None, "fb"), "fb");
        assert_eq!(error_message(Some(&json!("")), "fb"), "fb");
        assert_eq!(error_message(Some(&json!("s")), "fb"), "s");
        assert_eq!(error_message(Some(&json!({"message": "m"})), "fb"), "m");
        assert_eq!(
            error_message(Some(&json!({"message": 5})), "fb"),
            "{\"message\":5}"
        );
        assert_eq!(error_message(Some(&json!({"a": 1})), "fb"), "{\"a\":1}");
        assert_eq!(error_message(Some(&json!(5)), "fb"), "5");
    }

    #[test]
    fn the_account_id_falls_through_to_the_first_non_empty_string() {
        assert_eq!(
            get_codex_account_id(Some(&json!({"workspaceId": "w"}))),
            Some("w".into())
        );
        // An empty string is not `||`-truthy, so `accountId` wins.
        assert_eq!(
            get_codex_account_id(Some(&json!({"workspaceId": "", "accountId": "a"}))),
            Some("a".into())
        );
        assert_eq!(get_codex_account_id(Some(&json!({}))), None);
        assert_eq!(get_codex_account_id(None), None);
    }

    #[test]
    fn the_rate_limit_body_unwraps_a_nested_object() {
        assert_eq!(
            get_codex_rate_limit_body(Some(&json!({"rate_limit": {"a": 1}}))).unwrap(),
            json!({"a": 1})
        );
        // A non-object `rate_limit` leaves the snapshot itself.
        assert_eq!(
            get_codex_rate_limit_body(Some(&json!({"rate_limit": "x"}))).unwrap(),
            json!({"rate_limit": "x"})
        );
        assert_eq!(
            get_codex_rate_limit_body(Some(&json!({"a": 1}))).unwrap(),
            json!({"a": 1})
        );
        for rejected in [json!(null), json!(5), json!("x"), json!([])] {
            assert!(
                get_codex_rate_limit_body(Some(&rejected)).is_none(),
                "{rejected}"
            );
        }
    }

    #[test]
    fn windows_clamp_and_treat_non_numbers_as_zero() {
        let win = |w: Value| format_codex_window(Some(&w));
        assert_eq!(win(json!({"used_percent": 50}))["used"], json!(50));
        assert_eq!(win(json!({"used_percent": 50}))["remaining"], json!(50));
        // A value above 100 clamps; below 0 clamps to 0.
        assert_eq!(win(json!({"used_percent": 150}))["used"], json!(100));
        assert_eq!(win(json!({"percent_used": -5}))["used"], json!(0));
        assert_eq!(win(json!({"used_percent": "25"}))["used"], json!(25));
        // `toFiniteNumber(x, 0)`, not `Number(x)`: "abc" is 0, not NaN.
        assert_eq!(win(json!({"used_percent": "abc"}))["used"], json!(0));
        assert_eq!(win(json!({}))["used"], json!(0));
        assert_eq!(
            win(json!({"used_percent": 10, "reset_at": 1700000000}))["resetAt"],
            json!("2023-11-14T22:13:20.000Z")
        );
        assert_eq!(win(json!({"used_percent": 10}))["resetAt"], json!(null));
    }

    #[test]
    fn appending_windows_names_them_by_prefix() {
        let mut quotas = Map::new();
        assert!(append_codex_quota_windows(
            &mut quotas,
            "",
            Some(&json!({"primary_window": {"used_percent": 10}}))
        ));
        assert_eq!(quotas["session"]["used"], json!(10));
        assert!(!quotas.contains_key("weekly"));

        let mut quotas = Map::new();
        assert!(append_codex_quota_windows(
            &mut quotas,
            "review",
            Some(&json!({"primary": {"used_percent": 5}}))
        ));
        assert_eq!(quotas["review_session"]["used"], json!(5));

        // A snapshot with no windows adds nothing.
        let mut quotas = Map::new();
        assert!(!append_codex_quota_windows(
            &mut quotas,
            "",
            Some(&json!({}))
        ));
        assert!(quotas.is_empty());
        assert!(!append_codex_quota_windows(&mut quotas, "", None));
    }

    #[test]
    fn review_and_spark_limits_are_matched_by_key_or_suffix() {
        assert_eq!(
            get_codex_review_rate_limit(Some(&json!({"code_review_rate_limit": {"r": 1}})))
                .unwrap(),
            json!({"r": 1})
        );
        assert_eq!(
            get_codex_review_rate_limit(Some(
                &json!({"rate_limits_by_limit_id": {"codex_review": {"r": 4}}})
            ))
            .unwrap(),
            json!({"r": 4})
        );
        // The `additional_rate_limits` fallback lowercases and uses `includes`.
        assert_eq!(
            get_codex_review_rate_limit(Some(
                &json!({"additional_rate_limits": [{"id": "MY_REVIEW_X"}]})
            ))
            .unwrap(),
            json!({"id": "MY_REVIEW_X"})
        );
        assert!(get_codex_review_rate_limit(Some(
            &json!({"additional_rate_limits": [{"id": "unrelated"}]})
        ))
        .is_none());
        // A null data is the source's TypeError.
        assert!(get_codex_review_rate_limit(Some(&json!(null))).is_none());
        assert!(get_codex_review_rate_limit(None).is_none());

        assert_eq!(
            get_codex_spark_rate_limit(Some(
                &json!({"rate_limits_by_limit_id": {"spark": {"s": 5}}})
            ))
            .unwrap(),
            json!({"s": 5})
        );
        assert_eq!(
            get_codex_spark_rate_limit(Some(
                &json!({"additional_rate_limits": [{"id": "5.3-codex-spark"}]})
            ))
            .unwrap(),
            json!({"id": "5.3-codex-spark"})
        );
        assert!(get_codex_spark_rate_limit(Some(
            &json!({"additional_rate_limits": [{"id": "unrelated"}]})
        ))
        .is_none());
    }
}
