//! Port of the pure helpers in `usage/glm.js`, `usage/clinepass.js` and
//! `usage/synthetic.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `glm.js` `parseGlmQuotaResponse(json)` | [`parse_glm_quota_response`] |
//! | `clinepass.js` `percentQuota(percentUsed, resetsAt)` | [`percent_quota`] |
//! | `synthetic.js` `pick(obj, path)` | [`pick`] |
//! | `synthetic.js` `countQuota(bucket)` | [`count_quota`] |
//! | `synthetic.js` `weeklyQuota(weekly)` | [`weekly_quota`] |
//!
//! **Not ported:** `getGlmUsage`, `getClinepassUsage`, `getSyntheticUsage` —
//! `proxyAwareFetch` / `fetchWithTimeout`.
//!
//! # Fidelity
//!
//! - `parseGlmQuotaResponse` keys rows by `unit` first (`3` → `Session (Nh)`,
//!   `6` → `Weekly (7d)`), then by `type`, and stamps `nextResetTime` (ms)
//!   through `new Date(...).toISOString()` only when positive.
//! - `percentQuota` clamps into `0..=100` and parses `resetsAt` via
//!   `parseResetTime`, so it yields an ISO string where the source does.
//! - `countQuota` returns `None` for a non-positive limit and rounds
//!   `remainingPercentage` with `Math.round`.
//! - `weeklyQuota` treats a missing/`null`/`""` `percentRemaining` as "no
//!   window" and skips the row entirely.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::reset_at_value;

/// `parseGlmQuotaResponse(json)`.
pub fn parse_glm_quota_response(json: Option<&Value>) -> Value {
    let data = json
        .and_then(|j| j.get("data"))
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let limits = data
        .get("limits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut quotas = Map::new();
    for limit in limits {
        if !limit.is_object() {
            continue;
        }
        let limit_type = limit.get("type").and_then(Value::as_str).unwrap_or("");
        if limit_type != "TOKENS_LIMIT" && limit_type != "CREDIT_LIMIT" {
            continue;
        }
        let used_percent = js_or_zero(limit.get("percentage"));
        let reset_ms = js_or_zero(limit.get("nextResetTime"));
        let remaining = (100.0 - used_percent).max(0.0);

        let unit = limit.get("unit").and_then(Value::as_f64);
        let number = limit.get("number").map(js_number_text).unwrap_or_default();
        let key = match unit {
            Some(3.0) => format!("Session ({number}h)"),
            Some(6.0) => "Weekly (7d)".to_string(),
            _ if limit_type == "TOKENS_LIMIT" => "Tokens".to_string(),
            _ => format!("Limit ({number})"),
        };

        let mut row = Map::new();
        row.insert("used".into(), number_value(used_percent));
        row.insert("total".into(), json!(100));
        row.insert("remaining".into(), number_value(remaining));
        row.insert("remainingPercentage".into(), number_value(remaining));
        row.insert(
            "resetAt".into(),
            if reset_ms > 0.0 {
                js_date_core::iso_from_millis(reset_ms)
                    .map(Value::String)
                    .unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        );
        row.insert("unlimited".into(), json!(false));
        quotas.insert(key, Value::Object(row));
    }

    let level_raw = match data.get("level") {
        Some(Value::String(text)) => text.as_str(),
        _ => "",
    };
    let plan = if level_raw.is_empty() {
        "Unknown".to_string()
    } else {
        let mut chars = level_raw.chars();
        let first = chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>())
            .unwrap_or_default();
        format!("{first}{}", chars.as_str().to_lowercase())
    };

    let mut out = Map::new();
    out.insert("plan".into(), json!(plan));
    out.insert("quotas".into(), Value::Object(quotas));
    Value::Object(out)
}

/// `percentQuota(percentUsed, resetsAt)`.
pub fn percent_quota(percent_used: Option<&Value>, resets_at: Option<&Value>) -> Value {
    let used = usage_models_core::to_finite_number(percent_used, 0.0).clamp(0.0, 100.0);
    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(100));
    out.insert(
        "remainingPercentage".into(),
        number_value((100.0 - used).max(0.0)),
    );
    out.insert("resetAt".into(), reset_at_value(resets_at));
    Value::Object(out)
}

/// `pick(obj, path)` — the source's `reduce((acc, key) => acc == null ? acc :
/// acc[key], obj)`.
///
/// Two outcomes matter and they are *not* the same: a `null` on the path
/// short-circuits and returns `null`, while a missing key yields `undefined`.
/// [`Pick`] keeps them apart; array indices (`"a.0"`) index like JS does.
pub enum Pick {
    /// The reduce returned early on a `null`.
    Null,
    /// A key did not exist — JS `undefined`.
    Undefined,
    Value(Value),
}

pub fn pick(obj: Option<&Value>, path: &str) -> Option<Value> {
    match pick_full(obj, path) {
        Pick::Value(value) => Some(value),
        Pick::Null | Pick::Undefined => None,
    }
}

/// [`pick`] with the `null` / `undefined` distinction preserved.
pub fn pick_full(obj: Option<&Value>, path: &str) -> Pick {
    let mut current = match obj {
        Some(value) => value.clone(),
        None => return Pick::Undefined,
    };
    for key in path.split('.') {
        if current.is_null() {
            return Pick::Null;
        }
        let next = match &current {
            Value::Array(items) => key
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index).cloned()),
            Value::Object(map) => map.get(key).cloned(),
            _ => None,
        };
        match next {
            Some(value) => current = value,
            None => return Pick::Undefined,
        }
    }
    Pick::Value(current)
}

/// `countQuota(bucket)`.
pub fn count_quota(bucket: Option<&Value>) -> Option<Value> {
    let bucket = bucket.filter(|v| v.is_object())?;
    let total = usage_models_core::to_finite_number(bucket.get("limit"), 0.0);
    if total <= 0.0 {
        return None;
    }
    let used = usage_models_core::to_finite_number(bucket.get("requests"), 0.0)
        .max(0.0)
        .min(total);

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), number_value(total));
    out.insert(
        "remainingPercentage".into(),
        number_value(js_round(((total - used) / total) * 100.0)),
    );
    out.insert("resetAt".into(), reset_at_value(bucket.get("renewsAt")));
    out.insert("unlimited".into(), json!(false));
    Some(Value::Object(out))
}

/// `weeklyQuota(weekly)`.
pub fn weekly_quota(weekly: Option<&Value>) -> Option<Value> {
    let weekly = weekly.filter(|v| v.is_object())?;
    let raw = weekly.get("percentRemaining")?;
    if raw.is_null() || raw.as_str() == Some("") {
        return None;
    }
    let remaining_percentage =
        usage_models_core::to_finite_number(Some(raw), 0.0).clamp(0.0, 100.0);
    let used = js_round((100.0 - remaining_percentage) * 100.0) / 100.0;

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(100));
    out.insert(
        "remainingPercentage".into(),
        number_value(remaining_percentage),
    );
    out.insert("resetAt".into(), reset_at_value(weekly.get("nextRegenAt")));
    out.insert("unlimited".into(), json!(false));
    Some(Value::Object(out))
}

/// Post-fetch shaping of `getGlmUsage`. Transport stays in JS.
pub fn glm_usage_envelope(ok: bool, status: i64, json: Option<&Value>) -> Value {
    if !ok {
        return if status == 401 {
            json!({ "message": "GLM API key invalid or expired." })
        } else {
            json!({ "message": format!("GLM quota API error ({status}).") })
        };
    }
    parse_glm_quota_response(json)
}

/// Post-fetch shaping of `getClinepassUsage`. `status`/`ok`/`text`/`json` come
/// from the transport.
pub fn clinepass_usage_envelope(
    ok: bool,
    status: i64,
    text: Option<&str>,
    json: Option<&Value>,
) -> Value {
    if status == 401 || status == 403 {
        return json!({
            "plan": "ClinePass",
            "message": "ClinePass authentication expired. Please re-authorize.",
        });
    }
    if !ok {
        let err_text = text.unwrap_or("");
        let suffix = if err_text.is_empty() {
            String::new()
        } else {
            format!(": {}", err_text.chars().take(120).collect::<String>())
        };
        return json!({
            "plan": "ClinePass",
            "message": format!("ClinePass usage API error ({status}){suffix}"),
        });
    }
    let Some(body) = json.filter(|v| v.is_object()) else {
        return json!({ "message": "ClinePass usage response was not JSON." });
    };

    const WINDOW_ORDER: [(&str, &str); 3] = [
        ("five_hour", "Session (5h)"),
        ("weekly", "Weekly (7d)"),
        ("monthly", "Monthly"),
    ];

    let limits = body
        .get("data")
        .and_then(|d| d.get("limits"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut by_type: std::collections::HashMap<&str, &Value> = std::collections::HashMap::new();
    for item in &limits {
        if !item.is_object() {
            continue;
        }
        let Some(kind) = item.get("type").and_then(Value::as_str) else {
            continue;
        };
        if !WINDOW_ORDER.iter().any(|(key, _)| *key == kind) {
            continue;
        }
        // `Map.set` keeps the last occurrence for a repeated type.
        by_type.insert(kind, item);
    }

    let mut quotas = Map::new();
    for (kind, label) in WINDOW_ORDER {
        let Some(item) = by_type.get(kind) else {
            continue;
        };
        quotas.insert(
            label.to_string(),
            percent_quota(item.get("percentUsed"), item.get("resetsAt")),
        );
    }

    if quotas.is_empty() {
        return json!({
            "plan": "ClinePass",
            "message": "ClinePass connected. No usage limits reported for this plan.",
            "quotas": {},
        });
    }
    json!({ "plan": "ClinePass", "quotas": Value::Object(quotas) })
}

/// Post-fetch shaping of `getSyntheticUsage`.
pub fn synthetic_usage_envelope(
    ok: bool,
    status: i64,
    text: Option<&str>,
    json: Option<&Value>,
) -> Value {
    let plan = "Synthetic";
    if status == 401 || status == 403 {
        return json!({ "plan": plan, "message": "Synthetic authentication failed. Check the API key." });
    }
    if !ok {
        let err_text = text.unwrap_or("");
        let suffix = if err_text.is_empty() {
            String::new()
        } else {
            format!(": {}", err_text.chars().take(120).collect::<String>())
        };
        return json!({
            "plan": plan,
            "message": format!("Synthetic quotas API error ({status}){suffix}"),
        });
    }
    let Some(data) = json.filter(|v| v.is_object()) else {
        return json!({ "plan": plan, "message": "Synthetic quotas response was not JSON." });
    };

    let mut quotas = Map::new();
    for (name, path) in [
        ("Subscription", "subscription"),
        ("Search (hourly)", "search.hourly"),
    ] {
        if let Some(quota) = count_quota(pick(Some(data), path).as_ref()) {
            quotas.insert(name.to_string(), quota);
        }
    }
    if let Some(weekly) = weekly_quota(data.get("planWeeklyLimit")) {
        quotas.insert("Weekly".into(), weekly);
    }

    if quotas.is_empty() {
        return json!({
            "plan": plan,
            "message": "Synthetic connected. No quota data reported for this key.",
            "quotas": {},
        });
    }
    json!({ "plan": plan, "quotas": Value::Object(quotas) })
}

/// `Number(x) || 0`.
/// Post-fetch shaping of `getVercelAiGatewayUsage`.
pub fn vercel_ai_gateway_usage_envelope(
    has_key: bool,
    ok: bool,
    status: i64,
    text: Option<&str>,
    json: Option<&Value>,
) -> Value {
    if !has_key {
        return json!({ "message": "Vercel AI Gateway API key not available." });
    }
    if status == 401 || status == 403 {
        return json!({ "message": "Vercel AI Gateway API key invalid or expired." });
    }
    if !ok {
        let err_text = text.unwrap_or("");
        let suffix = if err_text.is_empty() {
            String::new()
        } else {
            format!(": {}", err_text.chars().take(200).collect::<String>())
        };
        return json!({
            "message": format!("Vercel AI Gateway credits API error ({status}){suffix}"),
        });
    }
    let Some(data) = json.filter(|v| v.is_object()) else {
        return json!({ "message": "Vercel AI Gateway error: credits response was not JSON" });
    };
    let balance = js_or_zero(data.get("balance"));
    let total_used = js_or_zero(data.get("total_used"));
    const MONTHLY_CREDIT: f64 = 5.0;
    let remaining_percentage = (balance / MONTHLY_CREDIT) * 100.0;
    if balance <= 0.0 && total_used <= 0.0 {
        return json!({
            "plan": "Pay-as-you-go",
            "message": "Vercel AI Gateway connected. No credit allocation found (BYOK or unfunded account).",
            "quotas": {},
        });
    }

    let mut used_row = Map::new();
    used_row.insert("used".into(), number_value(total_used));
    used_row.insert("total".into(), json!(0));
    used_row.insert("remaining".into(), json!(0));
    used_row.insert("remainingPercentage".into(), json!(100));
    used_row.insert("unlimited".into(), json!(true));

    let mut remaining_row = Map::new();
    remaining_row.insert("used".into(), number_value(balance));
    remaining_row.insert("total".into(), json!(5));
    remaining_row.insert("remaining".into(), number_value(balance));
    remaining_row.insert(
        "remainingPercentage".into(),
        number_value(remaining_percentage),
    );
    remaining_row.insert("unlimited".into(), json!(false));

    let mut quotas = Map::new();
    quotas.insert("Used (USD)".into(), Value::Object(used_row));
    quotas.insert("Remaining (USD)".into(), Value::Object(remaining_row));
    json!({ "plan": "Pay-as-you-go", "quotas": Value::Object(quotas) })
}

/// Post-fetch shaping of `getQoderUsage`.
pub fn qoder_usage_envelope(has_token: bool, ok: bool, status: i64, json: Option<&Value>) -> Value {
    if !has_token {
        return json!({ "message": "Qoder usage unavailable: no access token" });
    }
    if !ok {
        return json!({ "message": format!("Qoder connected. Usage fetch returned {status}.") });
    }
    let Some(body) = json.filter(|v| !v.is_null()) else {
        return json!({ "message": "Qoder connected. Usage response was not JSON." });
    };

    const NO_RESET_SENTINEL_MS: f64 = 253_402_214_400_000.0;
    let expires_raw = js_to_number(body.get("expiresAt").unwrap_or(&Value::Null));
    let expires_at_ms = if expires_raw.is_finite() && expires_raw > 0.0 {
        Some(expires_raw)
    } else {
        None
    };
    let never_expires = expires_at_ms == Some(NO_RESET_SENTINEL_MS);
    let reset_at = match expires_at_ms {
        Some(ms) if !never_expires => js_date_core::iso_from_millis(ms)
            .map(Value::String)
            .unwrap_or(Value::Null),
        _ => Value::Null,
    };

    let bucket = |obj: Option<&Value>, unit_default: &str| -> Value {
        let get = |key: &str| {
            obj.and_then(|o| o.get(key))
                .map(js_to_number)
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        };
        let unit = obj
            .and_then(|o| o.get("unit"))
            .filter(|v| crate::js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(unit_default));
        let mut row = Map::new();
        row.insert("total".into(), number_value(get("total")));
        row.insert("used".into(), number_value(get("used")));
        row.insert("remaining".into(), number_value(get("remaining")));
        row.insert("unit".into(), unit);
        row.insert("resetAt".into(), reset_at.clone());
        row.insert("neverExpires".into(), json!(never_expires));
        Value::Object(row)
    };

    let mut quotas = Map::new();
    quotas.insert("user".into(), bucket(body.get("userQuota"), "credits"));
    quotas.insert(
        "organization".into(),
        bucket(body.get("orgResourcePackage"), "credits"),
    );

    let add_on = body.get("addOnQuota");
    let add_on_total = js_or_zero(add_on.and_then(|o| o.get("total")));
    if add_on_total > 0.0 {
        let get = |key: &str| {
            add_on
                .and_then(|o| o.get(key))
                .map(js_to_number)
                .filter(|n| n.is_finite())
                .unwrap_or(0.0)
        };
        let mut row = Map::new();
        row.insert("total".into(), number_value(add_on_total));
        row.insert("used".into(), number_value(get("used")));
        row.insert("remaining".into(), number_value(get("remaining")));
        row.insert(
            "unit".into(),
            add_on
                .and_then(|o| o.get("unit"))
                .filter(|v| crate::js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!("credits")),
        );
        row.insert("resetAt".into(), Value::Null);
        row.insert("neverExpires".into(), json!(false));
        row.insert(
            "detailUrl".into(),
            add_on
                .and_then(|o| o.get("detailUrl"))
                .filter(|v| crate::js_truthy(v))
                .cloned()
                .unwrap_or(Value::Null),
        );
        quotas.insert("addOn".into(), Value::Object(row));
    }

    json!({
        "quotas": Value::Object(quotas),
        "totalUsagePercentage": number_value(js_or_zero(body.get("totalUsagePercentage"))),
        "isQuotaExceeded": crate::js_truthy(body.get("isQuotaExceeded").unwrap_or(&Value::Null)),
        "expiresAt": expires_at_ms.map(number_value).unwrap_or(Value::Null),
    })
}

fn js_or_zero(value: Option<&Value>) -> f64 {
    let number = js_to_number(value.unwrap_or(&Value::Null));
    if number == 0.0 || number.is_nan() {
        0.0
    } else {
        number
    }
}

/// `String(value)` for the `Limit (N)` key — an absent number is `undefined`.
fn js_number_text(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

fn js_round(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    if value - floor >= 0.5 {
        floor + 1.0
    } else {
        floor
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

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn glm_keys_its_rows_by_unit_then_type() {
        let parsed = parse_glm_quota_response(Some(&json!({"data": {"limits": [
            {"type": "TOKENS_LIMIT", "percentage": 30, "unit": 3, "number": 5, "nextResetTime": 1700000000000i64},
            {"type": "CREDIT_LIMIT", "percentage": 40, "unit": 6},
            {"type": "TOKENS_LIMIT", "percentage": 10},
            {"type": "CREDIT_LIMIT", "percentage": 10, "number": 9}
        ]}})));
        assert_eq!(parsed["quotas"]["Session (5h)"]["used"], json!(30));
        assert_eq!(
            parsed["quotas"]["Session (5h)"]["resetAt"],
            json!("2023-11-14T22:13:20.000Z")
        );
        assert_eq!(parsed["quotas"]["Weekly (7d)"]["remaining"], json!(60));
        assert_eq!(parsed["quotas"]["Tokens"]["used"], json!(10));
        assert_eq!(parsed["quotas"]["Limit (9)"]["used"], json!(10));
        assert_eq!(parsed["plan"], json!("Unknown"));
    }

    #[test]
    fn glm_skips_unknown_types_and_reads_the_level() {
        let parsed = parse_glm_quota_response(Some(&json!({"data": {"limits": [
            {"type": "OTHER", "percentage": 10}, null, 5
        ], "level": "PRO"}})));
        assert_eq!(parsed["plan"], json!("Pro"));
        assert_eq!(parsed["quotas"], json!({}));
        assert_eq!(parse_glm_quota_response(None)["plan"], json!("Unknown"));
    }

    #[test]
    fn percent_quota_clamps_and_parses_the_reset() {
        assert_eq!(
            percent_quota(Some(&json!(50)), None)["remainingPercentage"],
            json!(50)
        );
        assert_eq!(percent_quota(Some(&json!(150)), None)["used"], json!(100));
        assert_eq!(percent_quota(Some(&json!(-5)), None)["used"], json!(0));
        assert_eq!(percent_quota(Some(&json!("abc")), None)["used"], json!(0));
        assert_eq!(
            percent_quota(Some(&json!(50)), Some(&json!(1700000000)))["resetAt"],
            json!("2023-11-14T22:13:20.000Z")
        );
    }

    #[test]
    fn pick_tracks_undefined_through_the_path() {
        assert_eq!(pick(Some(&json!({"a": {"b": 1}})), "a.b"), Some(json!(1)));
        assert_eq!(pick(Some(&json!({"a": {"b": 1}})), "a.c"), None);
        assert_eq!(pick(Some(&json!({"a": null})), "a"), Some(json!(null)));
        assert_eq!(pick(None, "a.b"), None);
    }

    #[test]
    fn count_quota_needs_a_positive_limit() {
        assert!(count_quota(None).is_none());
        assert!(count_quota(Some(&json!({"limit": 0}))).is_none());
        let quota = count_quota(Some(&json!({"limit": 10, "requests": 3}))).unwrap();
        assert_eq!(quota["used"], json!(3));
        assert_eq!(quota["remainingPercentage"], json!(70));
        // Over-use clamps to the limit; a non-numeric count is 0.
        assert_eq!(
            count_quota(Some(&json!({"limit": 10, "requests": 15}))).unwrap()["used"],
            json!(10)
        );
        assert_eq!(
            count_quota(Some(&json!({"limit": "10", "requests": "abc"}))).unwrap()["used"],
            json!(0)
        );
        assert_eq!(
            count_quota(Some(
                &json!({"limit": 3, "requests": 1, "renewsAt": "2026-01-15T00:00:00Z"})
            ))
            .unwrap()["resetAt"],
            json!("2026-01-15T00:00:00.000Z")
        );
    }

    #[test]
    fn weekly_quota_skips_an_absent_percent() {
        assert!(weekly_quota(None).is_none());
        assert!(weekly_quota(Some(&json!({}))).is_none());
        assert!(weekly_quota(Some(&json!({"percentRemaining": null}))).is_none());
        assert!(weekly_quota(Some(&json!({"percentRemaining": ""}))).is_none());
        let quota = weekly_quota(Some(&json!({"percentRemaining": 40}))).unwrap();
        assert_eq!(quota["used"], json!(60));
        assert_eq!(quota["remainingPercentage"], json!(40));
        // Above 100 clamps; below 0 clamps.
        assert_eq!(
            weekly_quota(Some(&json!({"percentRemaining": 150}))).unwrap()["remainingPercentage"],
            json!(100)
        );
        assert_eq!(
            weekly_quota(Some(&json!({"percentRemaining": -5}))).unwrap()["used"],
            json!(100)
        );
    }
}
