//! Port of `ratioQuota` (`open-sse/services/usage/misc.js`) and the Grok CLI
//! envelope assembler `quotasFromGrpcCredits` (`usage/grok-cli.js`).
//!
//! | JS | Rust |
//! |---|---|
//! | `ratioQuota(usageRatio, resetAt = null)` | [`ratio_quota`] |
//! | `quotasFromGrpcCredits(decoded)` | [`quotas_from_grpc_credits`] |
//!
//! **Not ported:** `getOllamaUsage` and `getGrokCliUsage` — fetch, `Promise.all`
//! and cache.
//!
//! # Fidelity
//!
//! - `ratioQuota` clamps with `Number(x) || 0`, so `"abc"`, `""`, `false`,
//!   `[]` and `{}` all become `0` (`NaN` is falsy). `Number([0.5])` is `0.5`
//!   because a one-element array stringifies to its element.
//! - Its `resetAt` is written **verbatim** — `""` stays `""`, a number stays a
//!   number. `quotasFromGrpcCredits` differs: it writes `decoded.resetAt || null`,
//!   so a falsy reset becomes `null`.
//! - `quotasFromGrpcCredits` returns `null` unless `decoded` is an object whose
//!   `percentUsed` is finite (`"42"` is a string, so it is rejected).

use serde_json::{json, Map, Value};

/// `ratioQuota(usageRatio, resetAt = null)`.
pub fn ratio_quota(usage_ratio: Option<&Value>, reset_at: Option<&Value>) -> Value {
    // `Number(x) || 0`
    let mut ratio = js_number_core::js_to_number(usage_ratio.unwrap_or(&Value::Null));
    if ratio == 0.0 || ratio.is_nan() {
        ratio = 0.0;
    }
    let ratio = ratio.clamp(0.0, 1.0);
    let used_pct = js_round(ratio * 100.0);

    let mut out = Map::new();
    out.insert("used".into(), number_value(used_pct));
    out.insert("total".into(), json!(100));
    out.insert("remainingPercentage".into(), number_value(100.0 - used_pct));
    out.insert("resetAt".into(), reset_at.cloned().unwrap_or(Value::Null));
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `quotasFromGrpcCredits(decoded)`.
pub fn quotas_from_grpc_credits(decoded: Option<&Value>) -> Option<Value> {
    let decoded = decoded?;
    if !decoded.is_object() {
        return None;
    }
    // `Number.isFinite(decoded.percentUsed)` — a string is not a number.
    let percent = match decoded.get("percentUsed") {
        Some(Value::Number(number)) => number.as_f64()?,
        _ => return None,
    };
    if !percent.is_finite() {
        return None;
    }
    let used = js_round(percent.clamp(0.0, 100.0));
    let reset_at = decoded
        .get("resetAt")
        .filter(|value| js_truthy(value))
        .cloned()
        .unwrap_or(Value::Null);

    let mut quotas = Map::new();
    quotas.insert(
        "Weekly SuperGrok".into(),
        crate::grok_cli_billing::make_quota(
            Some(&number_value(used)),
            Some(&json!(100)),
            Some(&reset_at),
            false,
        ),
    );
    Some(Value::Object(quotas))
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

/// `Math.round` — halves round toward `+Infinity`.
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

    fn quota(ratio: Value) -> Value {
        ratio_quota(Some(&ratio), None)
    }

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.
    #[test]
    fn the_ratio_is_coerced_then_clamped() {
        assert_eq!(quota(json!(0.5))["used"], json!(50));
        assert_eq!(quota(json!("0.35"))["used"], json!(35));
        assert_eq!(quota(json!(1))["used"], json!(100));
        assert_eq!(quota(json!(2))["used"], json!(100));
        assert_eq!(quota(json!(-0.5))["used"], json!(0));
        // `Number(x) || 0` turns every uncoercible value into 0.
        for zeroish in [
            json!("abc"),
            json!(""),
            json!(false),
            json!([]),
            json!({}),
            json!(null),
        ] {
            assert_eq!(quota(zeroish.clone())["used"], json!(0), "{zeroish}");
        }
        // A one-element array stringifies to its element.
        assert_eq!(quota(json!([0.5]))["used"], json!(50));
        assert_eq!(quota(json!(true))["used"], json!(100));
        assert_eq!(ratio_quota(None, None)["used"], json!(0));
    }

    #[test]
    fn rounding_is_half_up() {
        assert_eq!(quota(json!(0.004))["used"], json!(0));
        assert_eq!(quota(json!(0.005))["used"], json!(1));
        assert_eq!(quota(json!(0.994))["used"], json!(99));
        assert_eq!(quota(json!(0.995))["used"], json!(100));
    }

    #[test]
    fn reset_at_is_verbatim_here_but_nulled_in_the_grpc_envelope() {
        let reset = json!("2026-01-15T00:00:00Z");
        assert_eq!(
            ratio_quota(Some(&json!(0.5)), Some(&reset))["resetAt"],
            reset
        );
        assert_eq!(
            ratio_quota(Some(&json!(0.5)), Some(&json!(1_700_000_000)))["resetAt"],
            json!(1_700_000_000)
        );
        // An empty string survives — no `||` on this path.
        assert_eq!(
            ratio_quota(Some(&json!(0.5)), Some(&json!("")))["resetAt"],
            json!("")
        );

        // The envelope nulls it.
        let envelope =
            quotas_from_grpc_credits(Some(&json!({"percentUsed": 42, "resetAt": ""}))).unwrap();
        assert_eq!(envelope["Weekly SuperGrok"]["resetAt"], json!(null));
    }

    #[test]
    fn the_grpc_envelope_needs_a_finite_number() {
        for rejected in [
            json!(null),
            json!(5),
            json!("x"),
            json!({}),
            json!({"percentUsed": "42"}),
        ] {
            assert!(
                quotas_from_grpc_credits(Some(&rejected)).is_none(),
                "{rejected}"
            );
        }
        // `NaN` cannot be written through `json!`, so it is checked directly.
        let nan = serde_json::Number::from_f64(f64::NAN);
        assert!(
            nan.is_none(),
            "serde_json cannot represent NaN, as expected"
        );
        assert!(quotas_from_grpc_credits(None).is_none());
    }

    #[test]
    fn the_grpc_envelope_rounds_and_clamps() {
        let used = |percent: f64| {
            quotas_from_grpc_credits(Some(&json!({"percentUsed": percent}))).unwrap()
                ["Weekly SuperGrok"]["used"]
                .clone()
        };
        assert_eq!(used(34.999), json!(35));
        assert_eq!(used(0.5), json!(1));
        assert_eq!(used(-5.0), json!(0));
        assert_eq!(used(150.0), json!(100));
        let envelope = quotas_from_grpc_credits(Some(&json!({"percentUsed": 42}))).unwrap();
        assert_eq!(envelope["Weekly SuperGrok"]["total"], json!(100));
        // `100 - 42` in f64 is not exactly 58; the source serialises the same text.
        assert_eq!(
            envelope["Weekly SuperGrok"]["remainingPercentage"],
            json!(57.99999999999999)
        );
    }
}
