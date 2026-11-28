//! Port of the pure quota builders in `open-sse/services/usage/cursor.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `centsToUsd(cents)` | [`cents_to_usd`] |
//! | `remainingFromPercentUsed(percentUsed)` | [`remaining_from_percent_used`] |
//! | `addPlanSpendQuotas(quotas, data)` | [`add_plan_spend_quotas`] |
//! | `addOnDemandQuota(quotas, data)` | [`add_on_demand_quota`] |
//! | `addAuthUsageQuotas(quotas, data)` | [`add_auth_usage_quotas`] |
//!
//! **Not ported:** `getCursorUsage`, `postConnectJson`, `readJson`,
//! `connectJsonHeaders` — `fetch`, HTTP/2 and header assembly.
//!
//! # The mutation is the contract
//!
//! All three `add*` helpers write into the caller's `quotas` object and are
//! called in a fixed order (`plan`, then on-demand, then — only if the map is
//! still empty — auth usage). They only ever **insert**, never clear, so an
//! existing row survives; the port therefore takes `&mut Map` rather than
//! returning a fresh map.
//!
//! # Fidelity
//!
//! - `centsToUsd` is `Number((x / 100).toFixed(2))`, so trailing zeros vanish
//!   (`100` → `1`, `12.345` → `0.12` after the round-trip).
//! - `remainingFromPercentUsed` clamps to `0..=100` then subtracts from 100.
//! - `addPlanSpendQuotas` prefers `totalPercentUsed` and only falls back to
//!   `remainingUsd / total * 100` when it is nullish; `limit <= 0` switches to
//!   the `"Included usage"` shape.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::{js_truthy, reset_at_value};

/// `centsToUsd(cents)` — `Number((toFiniteNumber(cents, 0) / 100).toFixed(2))`.
pub fn cents_to_usd(cents: Option<&Value>) -> f64 {
    let cents = usage_models_core::to_finite_number(cents, 0.0);
    let fixed = js_number_core::js_to_fixed(cents / 100.0, 2);
    // `Number("1.50")` is 1.5; the text is already JS-format.
    fixed.parse::<f64>().unwrap_or(0.0)
}

/// `remainingFromPercentUsed(percentUsed)`.
pub fn remaining_from_percent_used(percent_used: Option<&Value>) -> f64 {
    let used = usage_models_core::to_finite_number(percent_used, 0.0);
    let used = used.clamp(0.0, 100.0);
    (100.0 - used).max(0.0)
}

/// `addPlanSpendQuotas(quotas, data)` — returns whether anything was added.
pub fn add_plan_spend_quotas(quotas: &mut Map<String, Value>, data: Option<&Value>) -> bool {
    let Some(plan_usage) = data
        .and_then(|d| d.get("planUsage"))
        .filter(|v| v.is_object())
    else {
        return false;
    };

    let limit_cents = usage_models_core::to_finite_number(plan_usage.get("limit"), 0.0);
    let used_source = plan_usage
        .get("includedSpend")
        .filter(|v| !v.is_null())
        .or_else(|| plan_usage.get("totalSpend"));
    let used_cents = usage_models_core::to_finite_number(used_source, 0.0);
    let remaining_fallback = (limit_cents - used_cents).max(0.0);
    let remaining_cents =
        usage_models_core::to_finite_number(plan_usage.get("remaining"), remaining_fallback);
    let reset_at = reset_at_value(data.and_then(|d| d.get("billingCycleEnd")));

    if limit_cents > 0.0 {
        let total = cents_to_usd(Some(&json!(limit_cents)));
        let used = cents_to_usd(Some(&json!(used_cents)));
        let remaining_usd = cents_to_usd(Some(&json!(remaining_cents)));
        let percent = match plan_usage.get("totalPercentUsed").filter(|v| !v.is_null()) {
            Some(value) => remaining_from_percent_used(Some(value)),
            None => {
                if total > 0.0 {
                    (remaining_usd / total) * 100.0
                } else {
                    0.0
                }
            }
        };
        let mut row = Map::new();
        row.insert("used".into(), number_value(used));
        row.insert("total".into(), number_value(total));
        row.insert("remainingPercentage".into(), number_value(percent));
        row.insert("resetAt".into(), reset_at.clone());
        quotas.insert("Plan (USD)".to_string(), Value::Object(row));
    } else if plan_usage
        .get("totalPercentUsed")
        .is_some_and(|v| !v.is_null())
    {
        let used = usage_models_core::to_finite_number(plan_usage.get("totalPercentUsed"), 0.0);
        let mut row = Map::new();
        row.insert("used".into(), number_value(used));
        row.insert("total".into(), json!(100));
        row.insert(
            "remainingPercentage".into(),
            number_value(remaining_from_percent_used(Some(&json!(used)))),
        );
        row.insert("resetAt".into(), reset_at.clone());
        quotas.insert("Included usage".to_string(), Value::Object(row));
    }

    for (field, label) in [
        ("autoPercentUsed", "Auto models (%)"),
        ("apiPercentUsed", "Named models (%)"),
    ] {
        if let Some(value) = plan_usage.get(field).filter(|v| !v.is_null()) {
            let used = usage_models_core::to_finite_number(Some(value), 0.0);
            let mut row = Map::new();
            row.insert("used".into(), number_value(used));
            row.insert("total".into(), json!(100));
            row.insert(
                "remainingPercentage".into(),
                number_value(remaining_from_percent_used(Some(value))),
            );
            row.insert("resetAt".into(), reset_at.clone());
            quotas.insert(label.to_string(), Value::Object(row));
        }
    }

    !quotas.is_empty()
}

/// `addOnDemandQuota(quotas, data)`.
pub fn add_on_demand_quota(quotas: &mut Map<String, Value>, data: Option<&Value>) {
    let Some(spend) = data
        .and_then(|d| d.get("spendLimitUsage"))
        .filter(|v| v.is_object())
    else {
        return;
    };

    let individual_limit = usage_models_core::to_finite_number(spend.get("individualLimit"), 0.0);
    let pooled_limit = usage_models_core::to_finite_number(spend.get("pooledLimit"), 0.0);
    let reset_at = reset_at_value(data.and_then(|d| d.get("billingCycleEnd")));

    if individual_limit > 0.0 {
        insert_on_demand(
            quotas,
            "On-demand (USD)",
            spend,
            "individualUsed",
            "individualRemaining",
            individual_limit,
            &reset_at,
        );
        return;
    }
    if pooled_limit > 0.0 {
        insert_on_demand(
            quotas,
            "Team on-demand (USD)",
            spend,
            "pooledUsed",
            "pooledRemaining",
            pooled_limit,
            &reset_at,
        );
    }
}

fn insert_on_demand(
    quotas: &mut Map<String, Value>,
    label: &str,
    spend: &Value,
    used_key: &str,
    remaining_key: &str,
    limit_cents: f64,
    reset_at: &Value,
) {
    let used = cents_to_usd(spend.get(used_key));
    let total = cents_to_usd(Some(&json!(limit_cents)));
    let fallback =
        (limit_cents - usage_models_core::to_finite_number(spend.get(used_key), 0.0)).max(0.0);
    let remaining_source = spend
        .get(remaining_key)
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json!(fallback));
    let remaining_usd = cents_to_usd(Some(&remaining_source));
    let percent = if total > 0.0 {
        (remaining_usd / total) * 100.0
    } else {
        0.0
    };
    let mut row = Map::new();
    row.insert("used".into(), number_value(used));
    row.insert("total".into(), number_value(total));
    row.insert("remainingPercentage".into(), number_value(percent));
    row.insert("resetAt".into(), reset_at.clone());
    quotas.insert(label.to_string(), Value::Object(row));
}

/// `addAuthUsageQuotas(quotas, data)` — returns whether anything was added.
pub fn add_auth_usage_quotas(quotas: &mut Map<String, Value>, data: Option<&Value>) -> bool {
    let Some(Value::Object(map)) = data else {
        return false;
    };
    let reset_at = reset_at_value(map.get("startOfMonth"));
    let mut added = false;

    for (key, bucket) in map {
        if !bucket.is_object() || bucket.is_array() {
            continue;
        }
        let total = usage_models_core::to_finite_number(bucket.get("maxRequestUsage"), 0.0);
        if total <= 0.0 {
            continue;
        }
        let used = usage_models_core::to_finite_number(bucket.get("numRequests"), 0.0);
        let percent = if total > 0.0 {
            (((total - used) / total) * 100.0).max(0.0)
        } else {
            0.0
        };
        let mut row = Map::new();
        row.insert("used".into(), number_value(used));
        row.insert("total".into(), number_value(total));
        row.insert("remainingPercentage".into(), number_value(percent));
        row.insert("resetAt".into(), reset_at.clone());
        quotas.insert(format!("{key} requests"), Value::Object(row));
        added = true;
    }

    added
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

/// `Number(value)` kept for the `toFiniteNumber`-free paths.
#[allow(dead_code)]
fn js_number(value: Option<&Value>) -> f64 {
    value.map(js_to_number).unwrap_or(f64::NAN)
}

/// The rows the `GetCurrentPeriodUsage` reply alone produces. The source falls
/// back to `/auth/usage` exactly when this is empty, so the transport calls it
/// first to decide whether the extra GET is needed.
pub fn period_quotas(period: crate::Fetched) -> Map<String, Value> {
    let mut quotas = Map::new();
    if period.ok {
        let body = period.json.filter(|v| v.is_object());
        add_plan_spend_quotas(&mut quotas, body);
        add_on_demand_quota(&mut quotas, body);
    }
    quotas
}

/// Post-fetch shaping of `getCursorUsage` **after** every call.
///
/// | argument | source |
/// |---|---|
/// | `period` | the `GetCurrentPeriodUsage` reply |
/// | `auth_usage` | the `/auth/usage` reply, or `None` when the source skipped it |
/// | `plan_name` | `GetPlanInfo`'s `planInfo.planName`, or `None` on failure |
/// | `period_text` | the period body as text, used only by the auth-failure message |
pub fn cursor_usage_envelope(
    period: crate::Fetched,
    auth_usage: Option<crate::Fetched>,
    plan_name: Option<&Value>,
    period_text: Option<&str>,
) -> Value {
    if period.status == 401 || period.status == 403 {
        return json!({
            "plan": "Cursor",
            "message": "Cursor authentication failed. Reconnect the Cursor provider.",
        });
    }

    let mut quotas = period_quotas(period);
    let period_data = if period.ok {
        period.json.filter(|v| v.is_object())
    } else {
        None
    };

    if quotas.is_empty() {
        if let Some(auth) = auth_usage {
            if auth.ok {
                add_auth_usage_quotas(&mut quotas, auth.json);
            } else if !period.ok {
                let err_text = period_text.unwrap_or("");
                let suffix = if err_text.is_empty() {
                    String::new()
                } else {
                    format!(": {}", err_text.chars().take(120).collect::<String>())
                };
                return json!({
                    "plan": "Cursor",
                    "message": format!(
                        "Cursor usage API error ({}){}", period.status, suffix
                    ),
                });
            }
        }
    }

    if quotas.is_empty() {
        let message = period_data
            .and_then(|d| d.get("displayMessage"))
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!("Cursor connected. No quota data returned for this plan."));
        return json!({ "plan": "Cursor", "message": message });
    }

    let mut plan = "Cursor".to_string();
    if let Some(Value::String(name)) = plan_name {
        let trimmed = crate::trim(name);
        if !trimmed.is_empty() {
            plan = format!("Cursor {trimmed}");
        }
    }
    json!({ "plan": plan, "quotas": Value::Object(quotas) })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn cents_round_trip_through_to_fixed() {
        assert_eq!(cents_to_usd(Some(&json!(0))), 0.0);
        assert_eq!(cents_to_usd(Some(&json!(100))), 1.0);
        assert_eq!(cents_to_usd(Some(&json!(150))), 1.5);
        assert_eq!(cents_to_usd(Some(&json!("150"))), 1.5);
        assert_eq!(cents_to_usd(Some(&json!("abc"))), 0.0);
        assert_eq!(cents_to_usd(Some(&json!(12.345))), 0.12);
        assert_eq!(cents_to_usd(None), 0.0);
    }

    #[test]
    fn remaining_percentage_clamps_before_subtracting() {
        assert_eq!(remaining_from_percent_used(Some(&json!(0))), 100.0);
        assert_eq!(remaining_from_percent_used(Some(&json!(50))), 50.0);
        assert_eq!(remaining_from_percent_used(Some(&json!(150))), 0.0);
        assert_eq!(remaining_from_percent_used(Some(&json!(-5))), 100.0);
        assert_eq!(remaining_from_percent_used(Some(&json!("30"))), 70.0);
        assert_eq!(remaining_from_percent_used(Some(&json!("abc"))), 100.0);
    }

    #[test]
    fn plan_spend_prefers_the_percent_and_inserts_without_clearing() {
        let mut quotas = Map::new();
        quotas.insert("Existing".to_string(), json!({"used": 1}));
        assert!(add_plan_spend_quotas(
            &mut quotas,
            Some(&json!({"planUsage": {"limit": 10000, "totalPercentUsed": 25}}))
        ));
        assert_eq!(quotas["Plan (USD)"]["used"], json!(0));
        assert_eq!(quotas["Plan (USD)"]["total"], json!(100));
        assert_eq!(quotas["Plan (USD)"]["remainingPercentage"], json!(75));
        // The pre-existing row survived.
        assert_eq!(quotas["Existing"], json!({"used": 1}));
    }

    #[test]
    fn a_zero_limit_switches_to_the_included_usage_shape() {
        let mut quotas = Map::new();
        assert!(add_plan_spend_quotas(
            &mut quotas,
            Some(&json!({"planUsage": {"limit": 0, "totalPercentUsed": 40}}))
        ));
        assert_eq!(quotas["Included usage"]["used"], json!(40));
        assert_eq!(quotas["Included usage"]["remainingPercentage"], json!(60));
        assert!(quotas.get("Plan (USD)").is_none());

        // Neither branch: nothing written, `false` returned.
        let mut empty = Map::new();
        assert!(!add_plan_spend_quotas(
            &mut empty,
            Some(&json!({"planUsage": {"limit": 0}}))
        ));
    }

    #[test]
    fn the_auto_and_named_model_rows_are_independent() {
        let mut quotas = Map::new();
        add_plan_spend_quotas(
            &mut quotas,
            Some(
                &json!({"planUsage": {"limit": 10000, "autoPercentUsed": 10, "apiPercentUsed": 20}}),
            ),
        );
        assert_eq!(quotas["Auto models (%)"]["used"], json!(10));
        assert_eq!(quotas["Named models (%)"]["used"], json!(20));
    }

    #[test]
    fn on_demand_uses_the_individual_limit_before_the_pooled_one() {
        let mut quotas = Map::new();
        add_on_demand_quota(
            &mut quotas,
            Some(&json!({"spendLimitUsage": {"individualLimit": 1000, "individualUsed": 250}})),
        );
        assert_eq!(quotas["On-demand (USD)"]["used"], json!(2.5));
        assert_eq!(quotas["On-demand (USD)"]["total"], json!(10));
        assert_eq!(quotas["On-demand (USD)"]["remainingPercentage"], json!(75));

        let mut pooled = Map::new();
        add_on_demand_quota(
            &mut pooled,
            Some(&json!({
                "spendLimitUsage": {"pooledLimit": 2000, "pooledUsed": 500},
                "billingCycleEnd": 1800000000
            })),
        );
        assert_eq!(pooled["Team on-demand (USD)"]["total"], json!(20));
        assert_eq!(
            pooled["Team on-demand (USD)"]["resetAt"],
            json!("2027-01-15T08:00:00.000Z")
        );
    }

    #[test]
    fn auth_usage_rows_key_on_the_bucket_name() {
        let mut quotas = Map::new();
        assert!(add_auth_usage_quotas(
            &mut quotas,
            Some(&json!({
                "foo": {"maxRequestUsage": 100, "numRequests": 40},
                "startOfMonth": "2026-01-01T00:00:00Z"
            }))
        ));
        assert_eq!(quotas["foo requests"]["remainingPercentage"], json!(60));
        assert_eq!(
            quotas["foo requests"]["resetAt"],
            json!("2026-01-01T00:00:00.000Z")
        );

        // A zero max is skipped; over-use clamps to 0%.
        let mut partial = Map::new();
        add_auth_usage_quotas(
            &mut partial,
            Some(&json!({
                "skip": {"maxRequestUsage": 0},
                "over": {"maxRequestUsage": 10, "numRequests": 20}
            })),
        );
        assert!(partial.get("skip requests").is_none());
        assert_eq!(partial["over requests"]["remainingPercentage"], json!(0));
    }
}
