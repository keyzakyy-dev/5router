//! Port of the pure helpers in `open-sse/services/usage/codebuddy-cn.js` and
//! `usage/deepseek.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `codebuddy-cn.js` `num(precise, plain)` | [`num`] |
//! | `codebuddy-cn.js` `refillCadence(acc)` | [`refill_cadence`] |
//! | `deepseek.js` `parseBalanceInfos(data)` | [`parse_balance_infos`] |
//!
//! **Not ported:** `getCodeBuddyUsage` / `getCodeBuddyCnUsage` /
//! `getCodeBuddyIntlUsage` and `getDeepseekUsage` — `proxyAwareFetch`.
//!
//! # Fidelity
//!
//! - `num` is `Number(precise ?? plain)`, so an empty string and an object both
//!   become `0` (non-finite), while `"1.5"` is `1.5`.
//! - `refillCadence` needs **both** cycle bounds to parse; the day gap is
//!   `<= 1.5` → Daily, `<= 10` → Weekly, else Monthly.
//! - `parseBalanceInfos` upper-cases a string `currency` and skips anything else
//!   (a numeric currency is dropped, not stringified); balances use
//!   `toFiniteNumber(..., 0)` so `"abc"` is `0`.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::reset_at_value;

/// `num(precise, plain)` — `Number(precise ?? plain)`, non-finite becomes 0.
pub fn num(precise: Option<&Value>, plain: Option<&Value>) -> f64 {
    let chosen = precise
        .filter(|v| !v.is_null())
        .or(plain)
        .unwrap_or(&Value::Null);
    let value = js_to_number(chosen);
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// `refillCadence(acc)`.
pub fn refill_cadence(acc: Option<&Value>) -> String {
    let start = reset_at_value(acc.and_then(|a| a.get("CycleStartTime")));
    let end = reset_at_value(acc.and_then(|a| a.get("CycleEndTime")));
    if let (Some(start), Some(end)) = (start.as_str(), end.as_str()) {
        if let (Some(start_ms), Some(end_ms)) = (iso_ms(start), iso_ms(end)) {
            let days = (end_ms - start_ms) as f64 / 86_400_000.0;
            if days <= 1.5 {
                return "Daily".to_string();
            }
            if days <= 10.0 {
                return "Weekly".to_string();
            }
        }
    }
    "Monthly".to_string()
}

/// Epoch millis of an already-serialised ISO string.
fn iso_ms(iso: &str) -> Option<i64> {
    let (date, time) = iso.split_once('T')?;
    let ymd: Vec<i64> = date
        .split('-')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let time = time.trim_end_matches('Z');
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let hms: Vec<i64> = hms
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    if ymd.len() != 3 || hms.len() != 3 {
        return None;
    }
    Some(
        js_date_core::civil_to_millis(ymd[0], ymd[1], ymd[2], hms[0], hms[1], hms[2])
            + frac.parse::<i64>().unwrap_or(0),
    )
}

/// `parseBalanceInfos(data)`.
pub fn parse_balance_infos(data: Option<&Value>) -> Vec<Value> {
    let list = data
        .and_then(|d| d.get("balance_infos"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut results = Vec::new();
    for item in list {
        if !item.is_object() {
            continue;
        }
        let currency = match item.get("currency") {
            Some(Value::String(text)) => text.to_uppercase(),
            _ => String::new(),
        };
        if currency.is_empty() {
            continue;
        }
        let field = |snake: &str, camel: &str| {
            item.get(snake)
                .filter(|v| !v.is_null())
                .or_else(|| item.get(camel))
        };
        let mut out = Map::new();
        out.insert("currency".into(), json!(currency));
        out.insert(
            "totalBalance".into(),
            number_value(usage_models_core::to_finite_number(
                field("total_balance", "totalBalance"),
                0.0,
            )),
        );
        out.insert(
            "grantedBalance".into(),
            number_value(usage_models_core::to_finite_number(
                field("granted_balance", "grantedBalance"),
                0.0,
            )),
        );
        out.insert(
            "toppedUpBalance".into(),
            number_value(usage_models_core::to_finite_number(
                field("topped_up_balance", "toppedUpBalance"),
                0.0,
            )),
        );
        results.push(Value::Object(out));
    }
    results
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

/// `getCodeBuddyUsage(providerId, …)` after the single POST.
///
/// `provider_id` only appears in the two messages that name the provider.
pub fn codebuddy_usage_envelope(
    provider_id: &str,
    has_credential: bool,
    ok: bool,
    status: i64,
    json: Option<&Value>,
) -> Value {
    if !has_credential {
        return json!({ "message": format!("CodeBuddy ({provider_id}) credential not available.") });
    }
    if status == 401 || status == 403 {
        return json!({ "message": "CodeBuddy CN credential invalid or expired." });
    }
    if !ok {
        return json!({ "message": format!("CodeBuddy CN quota API error ({status}).") });
    }
    let Some(json) = json.filter(|v| v.is_object()) else {
        return json!({ "message": "CodeBuddy CN quota error: unknown" });
    };
    if json.get("code").map(js_number_core::js_to_number) != Some(0.0) {
        let msg = json
            .get("msg")
            .filter(|v| crate::js_truthy(v))
            .map(|v| match v {
                Value::String(text) => text.clone(),
                other => crate::js_string(other),
            })
            .unwrap_or_else(|| "unknown".to_string());
        return json!({ "message": format!("CodeBuddy CN quota error: {msg}") });
    }
    let data = json
        .pointer("/data/Response/Data")
        .filter(|v| crate::js_truthy(v));
    let accounts = data
        .and_then(|d| d.get("Accounts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if accounts.is_empty() {
        return json!({ "message": "CodeBuddy CN connected. No credit package found." });
    }

    // `cycleEndMs` — the parsed end, or +infinity when it does not parse.
    let cycle_end_ms = |acc: &Value| -> f64 {
        crate::reset_at_value(acc.get("CycleEndTime"))
            .as_str()
            .and_then(iso_ms)
            .map(|ms| ms as f64)
            .unwrap_or(f64::INFINITY)
    };
    const REFILL_GAP_MS: f64 = 2.0 * 24.0 * 60.0 * 60.0 * 1000.0;
    let is_refill = |acc: &Value| -> bool {
        let ce = cycle_end_ms(acc);
        let de = js_number_core::js_to_number(acc.get("DeductionEndTime").unwrap_or(&Value::Null));
        ce.is_finite() && de.is_finite() && de - ce > REFILL_GAP_MS
    };
    let mut refills: Vec<&Value> = accounts.iter().filter(|a| is_refill(a)).collect();
    let mut bonuses: Vec<&Value> = accounts.iter().filter(|a| !is_refill(a)).collect();
    refills.sort_by(|a, b| {
        cycle_end_ms(a)
            .partial_cmp(&cycle_end_ms(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    bonuses.sort_by(|a, b| {
        cycle_end_ms(a)
            .partial_cmp(&cycle_end_ms(b))
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut quotas = Map::new();
    let mut seen_refill: Vec<(String, u32)> = Vec::new();
    for acc in &refills {
        let base = refill_cadence(Some(acc));
        let count = match seen_refill.iter_mut().find(|(name, _)| *name == base) {
            Some((_, count)) => {
                *count += 1;
                *count
            }
            None => {
                seen_refill.push((base.clone(), 1));
                1
            }
        };
        let name = if count > 1 {
            format!("{base} {count}")
        } else {
            base
        };
        let mut row = Map::new();
        row.insert(
            "used".into(),
            number_value(num(
                acc.get("CycleCapacityUsedPrecise"),
                acc.get("CycleCapacityUsed"),
            )),
        );
        row.insert(
            "total".into(),
            number_value(num(
                acc.get("CycleCapacitySizePrecise"),
                acc.get("CycleCapacitySize"),
            )),
        );
        row.insert(
            "resetAt".into(),
            crate::reset_at_value(acc.get("CycleEndTime")),
        );
        row.insert("unlimited".into(), json!(false));
        row.insert("recurring".into(), json!(true));
        quotas.insert(name, Value::Object(row));
    }
    for (index, acc) in bonuses.iter().enumerate() {
        let mut row = Map::new();
        row.insert(
            "used".into(),
            number_value(num(acc.get("CapacityUsedPrecise"), acc.get("CapacityUsed"))),
        );
        row.insert(
            "total".into(),
            number_value(num(acc.get("CapacitySizePrecise"), acc.get("CapacitySize"))),
        );
        row.insert(
            "resetAt".into(),
            crate::reset_at_value(acc.get("CycleEndTime")),
        );
        row.insert("unlimited".into(), json!(false));
        row.insert("recurring".into(), json!(false));
        quotas.insert(format!("Bonus Pack {}", index + 1), Value::Object(row));
    }

    // `refills[0] || accounts[0] || {}`
    let base_pkg = refills
        .first()
        .copied()
        .or_else(|| accounts.first())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let plan = ["PackageName", "SubProductName"]
        .iter()
        .filter_map(|key| base_pkg.get(*key))
        .find(|value| crate::js_truthy(value))
        .cloned()
        .unwrap_or_else(|| json!("CodeBuddy"));

    json!({ "plan": plan, "quotas": Value::Object(quotas) })
}

/// `parseBalanceInfos`'s consumer: `getDeepseekUsage` after the balance GET.
pub fn deepseek_usage_envelope(
    has_key: bool,
    ok: bool,
    status: i64,
    json: Option<&Value>,
    text: Option<&str>,
) -> Value {
    const PLAN: &str = "DeepSeek";
    if !has_key {
        return json!({ "message": "DeepSeek API key not available. Add a key to view usage." });
    }
    if status == 401 || status == 403 {
        return json!({ "plan": PLAN, "message": "DeepSeek authentication failed. Check the API key." });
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
            "message": format!("DeepSeek balance API error ({status}){suffix}"),
        });
    }
    let Some(data) = json.filter(|v| v.is_object()) else {
        return json!({ "message": "DeepSeek balance response was not JSON." });
    };
    let balances = parse_balance_infos(Some(data));
    if balances.is_empty() {
        return json!({ "plan": PLAN, "message": "DeepSeek connected. No balance data returned." });
    }
    let is_available = data.get("is_available").and_then(Value::as_bool) == Some(true)
        || data.get("isAvailable").and_then(Value::as_bool) == Some(true);
    let mut quotas = Map::new();
    for balance in &balances {
        let currency = balance
            .get("currency")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let total = usage_models_core::to_finite_number(balance.get("totalBalance"), 0.0).max(0.0);
        let mut row = Map::new();
        row.insert("used".into(), json!(0));
        row.insert("total".into(), number_value(total));
        row.insert(
            "remainingPercentage".into(),
            json!(if total > 0.0 { 100 } else { 0 }),
        );
        row.insert("resetAt".into(), Value::Null);
        row.insert("unlimited".into(), json!(false));
        row.insert("isCreditBalance".into(), json!(true));
        row.insert("currency".into(), json!(currency));
        quotas.insert(format!("Balance ({currency})"), Value::Object(row));
    }
    json!({
        "plan": if is_available { PLAN } else { "DeepSeek (Insufficient Balance)" },
        "quotas": Value::Object(quotas),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn refill_detection_uses_the_gap_between_cycle_and_validity() {
        let out = codebuddy_usage_envelope(
            "codebuddy-cn",
            true,
            true,
            200,
            Some(&json!({
                "code": 0,
                "data": {"Response": {"Data": {"Accounts": [
                    {"PackageName": "Pro Plan",
                     "CycleStartTime": "2030-01-01T00:00:00Z",
                     "CycleEndTime": "2030-02-01T00:00:00Z",
                     "DeductionEndTime": 1906502400000i64,
                     "CycleCapacityUsed": 6.54, "CycleCapacitySize": 500},
                    {"CycleStartTime": "2030-01-01T00:00:00Z",
                     "CycleEndTime": "2030-02-01T00:00:00Z",
                     "DeductionEndTime": 1896134400000i64,
                     "CapacityUsed": 10, "CapacitySize": 100}
                ]}}}
            })),
        );
        assert_eq!(out["quotas"]["Monthly"]["used"], json!(6.54), "{out}");
        assert_eq!(out["quotas"]["Bonus Pack 1"]["used"], json!(10), "{out}");
    }

    #[test]
    fn num_prefers_the_precise_string_then_falls_back() {
        assert_eq!(num(Some(&json!("1.5")), None), 1.5);
        assert_eq!(num(None, Some(&json!(5))), 5.0);
        // A non-null `precise` wins even when it is uncoercible.
        assert_eq!(num(Some(&json!({})), Some(&json!(7))), 0.0);
        assert_eq!(num(Some(&json!("abc")), Some(&json!(3))), 0.0);
        assert_eq!(num(Some(&json!("")), Some(&json!(9))), 0.0);
        // A JSON `null` is the one value that falls through.
        assert_eq!(num(Some(&json!(null)), Some(&json!(9))), 9.0);
        assert_eq!(num(None, None), 0.0);
    }

    #[test]
    fn cadence_comes_from_the_cycle_gap() {
        assert_eq!(refill_cadence(None), "Monthly");
        assert_eq!(refill_cadence(Some(&json!({}))), "Monthly");
        assert_eq!(
            refill_cadence(Some(&json!({
                "CycleStartTime": "2026-01-01T00:00:00Z",
                "CycleEndTime": "2026-01-01T12:00:00Z"
            }))),
            "Daily"
        );
        assert_eq!(
            refill_cadence(Some(&json!({
                "CycleStartTime": "2026-01-01T00:00:00Z",
                "CycleEndTime": "2026-01-07T00:00:00Z"
            }))),
            "Weekly"
        );
        assert_eq!(
            refill_cadence(Some(&json!({
                "CycleStartTime": "2026-01-01T00:00:00Z",
                "CycleEndTime": "2026-02-01T00:00:00Z"
            }))),
            "Monthly"
        );
        // A seconds-based epoch start parses through `parseResetTime`.
        assert_eq!(
            refill_cadence(Some(
                &json!({"CycleStartTime": 1_700_000_000, "CycleEndTime": 1_700_086_400})
            )),
            "Daily"
        );
    }

    #[test]
    fn balance_infos_need_a_string_currency() {
        let parsed = parse_balance_infos(Some(&json!({"balance_infos": [
            {"currency": "usd", "total_balance": "1.50"},
            {"currency": 5},
            {"currency": ""},
            null, 5,
            {"currency": "CNY", "total_balance": 10, "granted_balance": 2, "topped_up_balance": 8}
        ]})));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0]["currency"], json!("USD"));
        assert_eq!(parsed[0]["totalBalance"], json!(1.5));
        assert_eq!(parsed[0]["grantedBalance"], json!(0));
        assert_eq!(parsed[1]["currency"], json!("CNY"));
        assert_eq!(parsed[1]["toppedUpBalance"], json!(8));

        // A missing/non-array list is empty.
        assert!(parse_balance_infos(None).is_empty());
        assert!(parse_balance_infos(Some(&json!({"balance_infos": "x"}))).is_empty());
        // A non-numeric balance is 0, not NaN.
        let zeroed = parse_balance_infos(Some(
            &json!({"balance_infos": [{"currency": "eur", "totalBalance": "abc"}]}),
        ));
        assert_eq!(zeroed[0]["totalBalance"], json!(0));
    }
}
