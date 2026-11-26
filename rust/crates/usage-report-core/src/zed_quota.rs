//! Port of the pure part of `open-sse/services/usage/zed.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `formatZedPlanLabel(raw)` | [`format_plan_label`] |
//! | `parseZedUsageLimit(limit)` | [`parse_usage_limit`] |
//! | `isZedTokenBillingModelRequestsLimit(limit)` | [`is_token_billing_limit`] |
//! | `makeZedQuotaRow(...)` | [`make_quota_row`] |
//! | `usageBucketLimit(bucket)` | [`usage_bucket_limit`] |
//! | `parseZedAuthenticatedUserUsage(userInfo)` | [`parse_authenticated_user_usage`] |
//!
//! **Not ported:** `getZedUsage` — `proxyAwareFetch` and the token guard.
//!
//! # Fidelity
//!
//! - `formatZedPlanLabel` stringifies with `String(raw || "")`, so `5` becomes
//!   `"5"` and an object becomes `"[object Object]"`; five known ids map to
//!   fixed labels and anything else is title-cased per word.
//! - `parseZedUsageLimit` treats `"unlimited"` and `{ unlimited: true }` as
//!   unbounded, accepts a finite number or numeric string (clamped at 0), then
//!   falls back to `limited`/`Limited`.
//! - `makeZedQuotaRow` clamps `used` into `0..=total` when a real cap exists,
//!   but keeps the raw (still ≥ 0) used value on the unlimited/zero-cap rows.
//! - `parseZedAuthenticatedUserUsage` reports `"Hosted Model Requests"` only
//!   when the limit is unlimited or positive, and the token-billing note only
//!   when that row was skipped.

use serde_json::{json, Map, Value};

use js_number_core::{js_number_to_string, js_to_number};

use crate::reset_at_value;

/// `String(value || "")` — the shape `formatZedPlanLabel` needs.
fn js_string_or_empty(value: Option<&Value>) -> String {
    match value {
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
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

/// `formatZedPlanLabel(rawPlan)`.
pub fn format_plan_label(raw_plan: Option<&Value>) -> String {
    let raw = js_string_or_empty(raw_plan);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Zed".to_string();
    }
    match trimmed.to_lowercase().as_str() {
        "zed_free" => return "Zed Free".to_string(),
        "zed_pro" => return "Zed Pro".to_string(),
        "zed_pro_trial" => return "Zed Pro Trial".to_string(),
        "zed_student" => return "Zed Student".to_string(),
        "zed_business" => return "Zed Business".to_string(),
        _ => {}
    }
    trimmed
        .replace('_', " ")
        .split_whitespace()
        .map(|word| {
            let mut chars = word.chars();
            let first = chars
                .next()
                .map(|c| c.to_uppercase().collect::<String>())
                .unwrap_or_default();
            format!("{first}{}", chars.as_str().to_lowercase())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// `parseZedUsageLimit(limit)` → `(unlimited, total)`.
pub fn parse_usage_limit(limit: Option<&Value>) -> (bool, f64) {
    let Some(limit) = limit else {
        return (false, 0.0);
    };
    if limit.is_null() {
        return (false, 0.0);
    }
    let is_unlimited_string = matches!(limit, Value::String(s) if s == "unlimited");
    let has_unlimited_flag = limit.get("unlimited").and_then(Value::as_bool) == Some(true);
    if is_unlimited_string || has_unlimited_flag {
        return (true, 0.0);
    }

    if let Value::Number(number) = limit {
        if let Some(value) = number.as_f64().filter(|v| v.is_finite()) {
            return (false, value.max(0.0));
        }
    }
    if let Value::String(text) = limit {
        let trimmed = text.trim();
        if trimmed == "unlimited" {
            return (true, 0.0);
        }
        let parsed = js_to_number(&Value::String(trimmed.to_string()));
        if parsed.is_finite() {
            return (false, parsed.max(0.0));
        }
    }

    let limited = limit
        .get("limited")
        .filter(|v| !v.is_null())
        .or_else(|| limit.get("Limited").filter(|v| !v.is_null()));
    if let Some(Value::Number(number)) = limited {
        if let Some(value) = number.as_f64().filter(|v| v.is_finite()) {
            return (false, value.max(0.0));
        }
    }

    (false, 0.0)
}

/// `isZedTokenBillingModelRequestsLimit(limitRaw)`.
pub fn is_token_billing_limit(limit_raw: Option<&Value>) -> bool {
    let (unlimited, total) = parse_usage_limit(limit_raw);
    !unlimited && total == 0.0
}

/// `makeZedQuotaRow(name, usedRaw, limitRaw, resetAt = null)`.
pub fn make_quota_row(
    used_raw: Option<&Value>,
    limit_raw: Option<&Value>,
    reset_at: Option<&Value>,
) -> Value {
    let used = usage_models_core::to_finite_number(used_raw, 0.0).max(0.0);
    let (unlimited, total) = parse_usage_limit(limit_raw);
    // `resetAt || null`
    let reset = reset_at
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or(Value::Null);

    let mut out = Map::new();
    if unlimited {
        out.insert("used".into(), number_value(used));
        out.insert("total".into(), json!(0));
        out.insert("remainingPercentage".into(), json!(100));
        out.insert("resetAt".into(), reset);
        out.insert("unlimited".into(), json!(true));
        return Value::Object(out);
    }
    if total <= 0.0 {
        out.insert("used".into(), number_value(used));
        out.insert("total".into(), json!(0));
        out.insert("remainingPercentage".into(), json!(0));
        out.insert("resetAt".into(), reset);
        out.insert("unlimited".into(), json!(false));
        return Value::Object(out);
    }
    let clamped_used = used.min(total);
    let remaining = (total - clamped_used).max(0.0);
    out.insert("used".into(), number_value(clamped_used));
    out.insert("total".into(), number_value(total));
    out.insert(
        "remainingPercentage".into(),
        number_value((remaining / total) * 100.0),
    );
    out.insert("resetAt".into(), reset);
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `usageBucketLimit(bucket)` — `bucket.limit` when present, else the bucket.
pub fn usage_bucket_limit(bucket: Option<&Value>) -> Option<Value> {
    let bucket = bucket?;
    if !bucket.is_object() {
        return None;
    }
    match bucket.get("limit").filter(|v| !v.is_null()) {
        Some(limit) => Some(limit.clone()),
        None => Some(bucket.clone()),
    }
}

/// `TRIAL_NOTE` / `OVERDUE_NOTE` / `TOKEN_BILLING_NOTE`.
const TOKEN_BILLING_NOTE: &str = "Hosted AI models are billed per token (not request count). Edit Predictions are tracked below. Token spend is on dashboard.zed.dev.";
const OVERDUE_NOTE: &str =
    "This Zed account has overdue invoices. Usage may be blocked until billing is resolved.";

/// `parseZedAuthenticatedUserUsage(userInfo)`.
pub fn parse_authenticated_user_usage(user_info: Option<&Value>) -> Value {
    let plan = user_info
        .and_then(|u| u.get("plan"))
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let plan_id = plan
        .get("plan_v3")
        .filter(|v| js_truthy(v))
        .or_else(|| plan.get("plan_v2").filter(|v| js_truthy(v)))
        .or_else(|| plan.get("plan").filter(|v| js_truthy(v)))
        .or_else(|| {
            user_info
                .and_then(|u| u.get("plan_v3"))
                .filter(|v| js_truthy(v))
        });

    let reset_from = plan
        .get("subscription_period")
        .and_then(|period| period.get("ended_at"))
        .filter(|v| js_truthy(v))
        .or_else(|| {
            plan.get("subscriptionPeriod")
                .and_then(|period| period.get("endedAt"))
                .filter(|v| js_truthy(v))
        });
    let reset_at = reset_at_value(reset_from);

    let usage = plan
        .get("usage")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut quotas = Map::new();

    if let Some(predictions) = usage
        .get("edit_predictions")
        .filter(|v| js_truthy(v))
        .or_else(|| usage.get("editPredictions").filter(|v| js_truthy(v)))
    {
        quotas.insert(
            "Edit Predictions".to_string(),
            make_quota_row(
                predictions.get("used"),
                predictions.get("limit"),
                Some(&reset_at),
            ),
        );
    }

    let model_requests = usage
        .get("model_requests")
        .filter(|v| js_truthy(v))
        .or_else(|| usage.get("modelRequests").filter(|v| js_truthy(v)));

    if let Some(model_requests) = model_requests {
        let limit_raw = model_requests
            .get("limit")
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| {
                usage_bucket_limit(Some(model_requests))
                    .and_then(|bucket| bucket.get("limit").cloned())
            });
        let (unlimited, total) = parse_usage_limit(limit_raw.as_ref());
        if unlimited || total > 0.0 {
            quotas.insert(
                "Hosted Model Requests".to_string(),
                make_quota_row(
                    model_requests.get("used"),
                    limit_raw.as_ref(),
                    Some(&reset_at),
                ),
            );
        }
    }

    let token_billing_note = match model_requests {
        Some(model_requests) => {
            let limit_raw = model_requests
                .get("limit")
                .filter(|v| !v.is_null())
                .cloned()
                .or_else(|| {
                    usage_bucket_limit(Some(model_requests))
                        .and_then(|bucket| bucket.get("limit").cloned())
                });
            if is_token_billing_limit(limit_raw.as_ref()) {
                Some(TOKEN_BILLING_NOTE)
            } else {
                None
            }
        }
        None => None,
    };

    let mut plan_label = format_plan_label(plan_id);
    let trial_started = plan
        .get("trial_started_at")
        .filter(|v| js_truthy(v))
        .or_else(|| plan.get("trialStartedAt").filter(|v| js_truthy(v)))
        .is_some();
    if trial_started && !plan_label.to_lowercase().contains("trial") {
        plan_label = format!("{plan_label} (Trial active)");
    }

    let has_overdue = plan
        .get("has_overdue_invoices")
        .filter(|v| js_truthy(v))
        .or_else(|| plan.get("hasOverdueInvoices").filter(|v| js_truthy(v)))
        .is_some();
    let message = if has_overdue {
        Some(OVERDUE_NOTE)
    } else {
        token_billing_note
    };

    let mut out = Map::new();
    out.insert("plan".into(), json!(plan_label));
    out.insert("quotas".into(), Value::Object(quotas));
    out.insert(
        "message".into(),
        message.map(|m| json!(m)).unwrap_or(Value::Null),
    );
    out.insert("hasOverdueInvoices".into(), json!(has_overdue));
    out.insert("trialStarted".into(), json!(trial_started));
    out.insert(
        "planId".into(),
        plan_id
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or(Value::Null),
    );
    out.insert("resetAt".into(), reset_at);
    Value::Object(out)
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

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn plan_labels_handle_the_known_ids_and_fall_back_to_title_case() {
        assert_eq!(format_plan_label(None), "Zed");
        assert_eq!(format_plan_label(Some(&json!(""))), "Zed");
        assert_eq!(format_plan_label(Some(&json!("  "))), "Zed");
        assert_eq!(format_plan_label(Some(&json!("ZED_PRO"))), "Zed Pro");
        assert_eq!(
            format_plan_label(Some(&json!("zed_pro_trial"))),
            "Zed Pro Trial"
        );
        assert_eq!(
            format_plan_label(Some(&json!("zed_unknown_x"))),
            "Zed Unknown X"
        );
        assert_eq!(format_plan_label(Some(&json!(5))), "5");
        assert_eq!(format_plan_label(Some(&json!({"a": 1}))), "[object Object]");
    }

    #[test]
    fn usage_limits_accept_every_shape() {
        assert_eq!(parse_usage_limit(None), (false, 0.0));
        assert_eq!(parse_usage_limit(Some(&json!("unlimited"))), (true, 0.0));
        assert_eq!(
            parse_usage_limit(Some(&json!({"unlimited": true}))),
            (true, 0.0)
        );
        assert_eq!(
            parse_usage_limit(Some(&json!({"limited": 50}))),
            (false, 50.0)
        );
        assert_eq!(
            parse_usage_limit(Some(&json!({"Limited": 25}))),
            (false, 25.0)
        );
        assert_eq!(
            parse_usage_limit(Some(&json!({"limited": 0}))),
            (false, 0.0)
        );
        assert_eq!(parse_usage_limit(Some(&json!(42))), (false, 42.0));
        // A negative number clamps at 0.
        assert_eq!(parse_usage_limit(Some(&json!(-5))), (false, 0.0));
        assert_eq!(parse_usage_limit(Some(&json!("  42  "))), (false, 42.0));
        assert_eq!(parse_usage_limit(Some(&json!("abc"))), (false, 0.0));
        assert_eq!(parse_usage_limit(Some(&json!({}))), (false, 0.0));
    }

    #[test]
    fn token_billing_is_a_zero_cap() {
        assert!(is_token_billing_limit(Some(&json!({"limited": 0}))));
        assert!(is_token_billing_limit(None));
        assert!(!is_token_billing_limit(Some(&json!({"limited": 10}))));
        assert!(!is_token_billing_limit(Some(&json!("unlimited"))));
    }

    #[test]
    fn quota_rows_clamp_only_when_a_real_cap_exists() {
        let capped = make_quota_row(Some(&json!(150)), Some(&json!({"limited": 100})), None);
        assert_eq!(capped["used"], json!(100));
        assert_eq!(capped["remainingPercentage"], json!(0));

        let unlimited = make_quota_row(Some(&json!(10)), Some(&json!({"unlimited": true})), None);
        assert_eq!(unlimited["total"], json!(0));
        assert_eq!(unlimited["remainingPercentage"], json!(100));
        assert_eq!(unlimited["unlimited"], json!(true));
        assert_eq!(unlimited["used"], json!(10), "raw used is kept");

        let zero = make_quota_row(Some(&json!(10)), None, None);
        assert_eq!(zero["unlimited"], json!(false));
        assert_eq!(zero["remainingPercentage"], json!(0));

        // A negative used clamps to 0; reset passes through when truthy.
        assert_eq!(
            make_quota_row(Some(&json!(-5)), Some(&json!(100)), None)["used"],
            json!(0)
        );
        assert_eq!(
            make_quota_row(
                Some(&json!(10)),
                Some(&json!(100)),
                Some(&json!("2026-01-15T00:00:00Z"))
            )["resetAt"],
            json!("2026-01-15T00:00:00Z")
        );
    }

    #[test]
    fn the_envelope_reports_plan_trial_and_notes() {
        let parsed = parse_authenticated_user_usage(Some(&json!({
            "plan": {"plan_v3": "zed_pro", "trial_started_at": "2026-01-01T00:00:00Z"}
        })));
        assert_eq!(parsed["plan"], json!("Zed Pro (Trial active)"));
        assert_eq!(parsed["trialStarted"], json!(true));

        let overdue = parse_authenticated_user_usage(Some(&json!({
            "plan": {"plan_v3": "zed_pro", "has_overdue_invoices": true}
        })));
        assert_eq!(overdue["hasOverdueInvoices"], json!(true));
        assert!(overdue["message"]
            .as_str()
            .unwrap()
            .contains("overdue invoices"));

        // Token-billed plans get the note and no Hosted Model Requests row.
        let token = parse_authenticated_user_usage(Some(&json!({
            "plan": {"plan_v3": "zed_pro", "usage": {"model_requests": {"used": 5, "limit": 0}}}
        })));
        assert!(token["quotas"].get("Hosted Model Requests").is_none());
        assert!(token["message"]
            .as_str()
            .unwrap()
            .contains("billed per token"));

        // An empty user is the bare envelope.
        let empty = parse_authenticated_user_usage(None);
        assert_eq!(empty["plan"], json!("Zed"));
        assert_eq!(empty["quotas"], json!({}));
        assert_eq!(empty["message"], json!(null));
        assert_eq!(empty["planId"], json!(null));
    }
}
