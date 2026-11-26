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

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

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
