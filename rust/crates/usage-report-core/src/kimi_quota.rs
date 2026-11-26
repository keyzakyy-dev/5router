//! Port of the pure helpers in `open-sse/services/usage/kimi.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `getKimiPlanName(level)` | [`plan_name`] |
//! | `makeQuota({ used, total, remaining, resetAt })` | [`make_quota`] |
//! | `formatKimiUsageError(status, responseText)` | [`format_usage_error`] |
//!
//! **Not ported:** `getKimiUsage` — `proxyAwareFetch`.
//!
//! # Fidelity
//!
//! - `getKimiPlanName` stringifies its argument, checks the four `LEVEL_*`
//!   labels, and otherwise strips a leading `LEVEL_` and lowercases.
//! - `makeQuota` prefers a finite `remaining` over `total - used`, keeps
//!   `total <= used` at `0%`, and writes `resetAt` through `|| null`.
//! - `formatUsageError` parses the body as JSON when it can, reads the first
//!   `details[]` entry, and only treats 403 as an entitlement failure when the
//!   reason matches or the permission regex hits.

use serde_json::{json, Map, Value};

use js_number_core::{js_number_to_string, js_to_number};

/// `PLAN_LEVELS` — the four Kimi plan tiers.
const PLAN_LEVELS: [(&str, &str); 4] = [
    ("LEVEL_BASIC", "Moderato"),
    ("LEVEL_INTERMEDIATE", "Allegretto"),
    ("LEVEL_ADVANCED", "Allegro"),
    ("LEVEL_STANDARD", "Vivace"),
];

/// `getKimiPlanName(level)`.
pub fn plan_name(level: Option<&Value>) -> String {
    let Some(level) = level.filter(|v| js_truthy(v)) else {
        return String::new();
    };
    let key = js_string(level);
    for (id, label) in PLAN_LEVELS {
        if key == id {
            return label.to_string();
        }
    }
    key.strip_prefix("LEVEL_").unwrap_or(&key).to_lowercase()
}

/// `makeQuota({ used, total, remaining, resetAt })`.
pub fn make_quota(
    used: Option<&Value>,
    total: Option<&Value>,
    remaining: Option<&Value>,
    reset_at: Option<&Value>,
) -> Value {
    let safe_total = usage_models_core::to_finite_number(total, 0.0).max(0.0);
    let safe_used = usage_models_core::to_finite_number(used, 0.0).max(0.0);

    let remaining_pct = match remaining {
        // `remaining != null` — an explicit JSON `null` falls through to
        // `total - used`, exactly as the source's `!= null` check does.
        Some(value) if !value.is_null() && safe_total > 0.0 => {
            let number = js_to_number(value);
            if number.is_finite() {
                (number.max(0.0) / safe_total) * 100.0
            } else {
                ((safe_total - safe_used).max(0.0) / safe_total) * 100.0
            }
        }
        _ if safe_total > 0.0 => ((safe_total - safe_used).max(0.0) / safe_total) * 100.0,
        _ => 0.0,
    };

    let mut out = Map::new();
    out.insert("used".into(), number_value(safe_used));
    out.insert("total".into(), number_value(safe_total));
    out.insert("remainingPercentage".into(), number_value(remaining_pct));
    out.insert(
        "resetAt".into(),
        reset_at
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or(Value::Null),
    );
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `formatKimiUsageError(status, responseText)`.
pub fn format_usage_error(status: i64, response_text: &str) -> String {
    let parsed: Option<Value> = if response_text.is_empty() {
        None
    } else {
        serde_json::from_str(response_text).ok()
    };

    let detail0 = parsed
        .as_ref()
        .and_then(|p| p.get("details"))
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .cloned()
        .unwrap_or(Value::Null);
    let debug = detail0
        .get("debug")
        .filter(|v| js_truthy(v))
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|p| p.get("debug"))
                .filter(|v| js_truthy(v))
        })
        .cloned()
        .unwrap_or(Value::Null);
    let reason = debug
        .get("reason")
        .filter(|v| js_truthy(v))
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|p| p.get("reason"))
                .filter(|v| js_truthy(v))
        })
        .map(js_string)
        .unwrap_or_default();
    let localized = debug
        .get("localizedMessage")
        .and_then(|m| m.get("message"))
        .filter(|v| js_truthy(v))
        .or_else(|| {
            detail0
                .get("localizedMessage")
                .and_then(|m| m.get("message"))
                .filter(|v| js_truthy(v))
        })
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|p| p.get("message"))
                .filter(|v| js_truthy(v))
        })
        .map(js_string)
        .unwrap_or_default();

    if status == 401 {
        return "Kimi authentication expired. Please re-authorize.".to_string();
    }

    if status == 403 {
        let code = parsed
            .as_ref()
            .and_then(|p| p.get("code"))
            .filter(|v| js_truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let combined = format!("{code} {localized} {response_text}").to_lowercase();
        let permission_like = reason == "REASON_FEATURE_NO_PERMISSION"
            || combined.contains("permission_denied")
            || combined.contains("do not have permission")
            || combined.contains("subscribe");
        if permission_like {
            return if localized.is_empty() {
                "Kimi connected, but this account has no permission to view usage. Subscribe to Kimi Code to access quota.".to_string()
            } else {
                localized
            };
        }
    }

    let snippet_source = if localized.is_empty() {
        response_text.to_string()
    } else {
        localized
    };
    let snippet: String = snippet_source.chars().take(100).collect();
    if snippet.is_empty() {
        format!("Kimi Coding connected. API Error {status}")
    } else {
        format!("Kimi Coding connected. API Error {status}: {snippet}")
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

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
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

/// Post-fetch shaping of `getKimiUsage`. `ok`/`status`/`body` come from the
/// transport, which stays in JS.
pub fn usage_envelope(ok: bool, status: i64, body: &str) -> Value {
    if !ok {
        return json!({
            "plan": "Kimi Coding",
            "message": format_usage_error(status, body),
        });
    }

    let Ok(data) = serde_json::from_str::<Value>(if body.is_empty() { "{}" } else { body }) else {
        return json!({
            "plan": "Kimi Coding",
            "message": "Kimi Coding connected. Invalid JSON response from API.",
        });
    };

    let mut quotas = Map::new();
    let usage_obj = data
        .get("usage")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));

    // `a ?? b` — an explicit `null` falls through, unlike `Option::or_else`.
    let pick_any = |camel: &str, upper: &str| -> Option<Value> {
        usage_obj
            .get(camel)
            .filter(|v| !v.is_null())
            .or_else(|| usage_obj.get(upper).filter(|v| !v.is_null()))
            .cloned()
    };

    let usage_limit = usage_models_core::to_finite_number(pick_any("limit", "Limit").as_ref(), 0.0);
    let usage_used = usage_models_core::to_finite_number(pick_any("used", "Used").as_ref(), 0.0);
    let remaining_raw = pick_any("remaining", "Remaining");
    let usage_remaining = match remaining_raw.as_ref() {
        Some(value) if !value.is_null() && value.as_str() != Some("") => {
            usage_models_core::to_finite_number(Some(value), f64::NAN)
        }
        _ => f64::NAN,
    };
    let reset_time = ["resetTime", "ResetTime", "reset_at", "resetAt"]
        .iter()
        .find_map(|key| usage_obj.get(*key).filter(|v| js_truthy(v)).cloned());

    if usage_limit > 0.0 {
        let used_value = number_value(usage_used);
        let total_value = number_value(usage_limit);
        let remaining_value = number_value(usage_remaining);
        quotas.insert(
            "Weekly".into(),
            make_quota(
                Some(&used_value),
                Some(&total_value),
                if usage_remaining.is_finite() {
                    Some(&remaining_value)
                } else {
                    None
                },
                Some(&crate::reset_at_value(reset_time.as_ref())),
            ),
        );
    }

    if let Some(limits) = data.get("limits").and_then(Value::as_array) {
        for item in limits {
            if !item.is_object() {
                continue;
            }
            let detail = item
                .get("detail")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            let limit = usage_models_core::to_finite_number(
                detail
                    .get("limit")
                    .filter(|v| !v.is_null())
                    .or_else(|| detail.get("Limit").filter(|v| !v.is_null())),
                0.0,
            );
            let remaining = usage_models_core::to_finite_number(
                detail
                    .get("remaining")
                    .filter(|v| !v.is_null())
                    .or_else(|| detail.get("Remaining").filter(|v| !v.is_null())),
                f64::NAN,
            );
            let reset = ["resetTime", "reset_at", "resetAt"]
                .iter()
                .find_map(|key| detail.get(*key).filter(|v| js_truthy(v)).cloned());
            if limit > 0.0 {
                let rem = if remaining.is_finite() {
                    remaining
                } else {
                    limit.max(0.0)
                };
                let used_value = number_value((limit - rem).max(0.0));
                let total_value = number_value(limit);
                let rem_value = number_value(rem);
                quotas.insert(
                    "Ratelimit".into(),
                    make_quota(
                        Some(&used_value),
                        Some(&total_value),
                        Some(&rem_value),
                        Some(&crate::reset_at_value(reset.as_ref())),
                    ),
                );
            }
        }
    }

    let plan = {
        let level = data
            .get("user")
            .and_then(|u| u.get("membership"))
            .and_then(|m| m.get("level"));
        let name = plan_name(level);
        if name.is_empty() {
            "Kimi Coding".to_string()
        } else {
            name
        }
    };

    if quotas.is_empty() {
        json!({
            "plan": plan,
            "message": "Kimi Coding connected. Usage tracked per request.",
        })
    } else {
        json!({ "plan": plan, "quotas": Value::Object(quotas) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn plan_names_map_the_four_levels_and_fall_back() {
        assert_eq!(plan_name(None), "");
        assert_eq!(plan_name(Some(&json!(""))), "");
        assert_eq!(plan_name(Some(&json!("LEVEL_BASIC"))), "Moderato");
        assert_eq!(plan_name(Some(&json!("LEVEL_STANDARD"))), "Vivace");
        assert_eq!(plan_name(Some(&json!("LEVEL_UNKNOWN"))), "unknown");
        assert_eq!(plan_name(Some(&json!("basic"))), "basic");
        assert_eq!(plan_name(Some(&json!(5))), "5");
    }

    #[test]
    fn quota_prefers_a_finite_provider_remaining() {
        let quota = make_quota(Some(&json!(5)), Some(&json!(10)), Some(&json!(8)), None);
        assert_eq!(quota["remainingPercentage"], json!(80));
        // A non-numeric remaining falls back to total - used.
        let fallback = make_quota(Some(&json!(5)), Some(&json!(10)), Some(&json!("abc")), None);
        assert_eq!(fallback["remainingPercentage"], json!(50));
        // Over-use clamps to 0% through the max(0, …).
        let over = make_quota(Some(&json!(15)), Some(&json!(10)), None, None);
        assert_eq!(over["remainingPercentage"], json!(0));
        // A zero total is always 0%.
        assert_eq!(
            make_quota(Some(&json!(0)), Some(&json!(0)), None, None)["remainingPercentage"],
            json!(0)
        );
        // `resetAt || null` drops an empty string.
        assert_eq!(
            make_quota(Some(&json!(1)), Some(&json!(2)), None, Some(&json!("")))["resetAt"],
            json!(null)
        );
    }

    #[test]
    fn usage_errors_keep_the_source_messages() {
        assert_eq!(
            format_usage_error(401, ""),
            "Kimi authentication expired. Please re-authorize."
        );
        assert_eq!(
            format_usage_error(403, ""),
            "Kimi Coding connected. API Error 403"
        );
        assert_eq!(
            format_usage_error(403, "{\"debug\":{\"reason\":\"REASON_FEATURE_NO_PERMISSION\"}}"),
            "Kimi connected, but this account has no permission to view usage. Subscribe to Kimi Code to access quota."
        );
        assert_eq!(
            format_usage_error(
                403,
                "{\"debug\":{\"localizedMessage\":{\"message\":\"no perm\"}}}"
            ),
            "Kimi Coding connected. API Error 403: no perm"
        );
        assert_eq!(
            format_usage_error(500, "plain text"),
            "Kimi Coding connected. API Error 500: plain text"
        );
        // A 403 whose body is plain text is not treated as an entitlement issue.
        assert_eq!(
            format_usage_error(403, "not json"),
            "Kimi Coding connected. API Error 403: not json"
        );
    }
}
