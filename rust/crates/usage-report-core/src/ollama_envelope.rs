//! Port of the pure envelope of `getOllamaUsage`
//! (`open-sse/services/usage/misc.js`).
//!
//! The source interleaves three `proxyAwareFetch` calls with the shaping code.
//! Everything after those calls is pure, so the port takes their parsed bodies
//! as arguments and reproduces the whole decision tree — including the
//! `"No usage limits reported"` branch and the `message`-only shapes.
//!
//! | JS | Rust |
//! |---|---|
//! | `planRaw`/`plan` title-casing | [`ollama_plan`] |
//! | the `OLLAMA_LIMIT_WINDOWS` loop | [`ollama_window_quotas`] |
//! | the `/api/balance` `included`/`purchased` shaping | [`ollama_balance_quotas`] |
//! | the whole envelope after the fetches | [`ollama_usage_envelope`] |
//!
//! **Not ported:** the three `fetch` calls in `getOllamaUsage`, and the
//! `!apiKey` guard's message is exposed as a constant ([`NO_API_KEY_MESSAGE`])
//! rather than a function, since the route owns the argument check.
//!
//! # Fidelity
//!
//! - The plan label is `charAt(0).toUpperCase() + slice(1).toLowerCase()`, so
//!   `"pRo"` → `"Pro"` (not `"PRO"`); a non-string `Plan` is `""`; an empty
//!   string falls back to `"Ollama Cloud"`.
//! - `monthlyResetAt` is computed **before** the window loop and only enters
//!   rows for the `monthly` key.
//! - A window is skipped when `usage` is `undefined`/`null` or non-numeric;
//!   `0` is kept.
//! - The balance rows are only built when the ratio loop produced **no** rows.
//! - `Purchased Credits` is emitted only for a strictly positive
//!   `balance_usd`, and intentionally carries no `resetAt`/`unlimited` key.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::monthly_reset::{next_monthly_reset_from_signup, UtcParts};
use crate::ollama_quota::ratio_quota;

/// `"Ollama Cloud API key not available."` — the `!apiKey` branch.
pub const NO_API_KEY_MESSAGE: &str = "Ollama Cloud API key not available.";

/// `OLLAMA_LIMIT_WINDOWS`, in the source's insertion order.
pub const LIMIT_WINDOWS: [(&str, &str); 3] = [
    ("session", "Session (5h)"),
    ("weekly", "Weekly (7d)"),
    ("monthly", "Monthly"),
];

/// `planRaw` → display label. `None` is the source's `""` (a non-string plan).
pub fn ollama_plan(plan_raw: Option<&Value>) -> String {
    let raw = match plan_raw {
        Some(Value::String(text)) => text.as_str(),
        _ => "",
    };
    if raw.is_empty() {
        return "Ollama Cloud".to_string();
    }
    // `charAt(0).toUpperCase() + slice(1).toLowerCase()`
    let mut chars = raw.chars();
    let first = chars
        .next()
        .map(|c| c.to_uppercase().collect::<String>())
        .unwrap_or_default();
    format!("{first}{}", chars.as_str().to_lowercase())
}

/// The `OLLAMA_LIMIT_WINDOWS` loop.
///
/// `monthly_reset_at` is the already-serialised `nextMonthlyResetFromSignup`
/// value (or `None`), injected so the caller owns the clock.
pub fn ollama_window_quotas(
    limits: Option<&Value>,
    monthly_reset_at: Option<&Value>,
) -> Map<String, Value> {
    let limits = match limits {
        Some(value) if value.is_object() => value.clone(),
        _ => Value::Object(Map::new()),
    };
    let mut quotas = Map::new();
    for (key, label) in LIMIT_WINDOWS {
        let raw = match limits.get(key).and_then(|window| window.get("usage")) {
            None => continue,
            Some(Value::Null) => continue,
            Some(value) => value,
        };
        // `Number(raw)`; `NaN` skips the window.
        let ratio = js_to_number(raw);
        if ratio.is_nan() {
            continue;
        }
        let reset = if key == "monthly" {
            monthly_reset_at
        } else {
            None
        };
        quotas.insert(label.to_string(), ratio_quota(Some(&json!(ratio)), reset));
    }
    quotas
}

/// The `/api/balance` block, used only when no ratio window produced a row.
pub fn ollama_balance_quotas(balance_data: Option<&Value>) -> Map<String, Value> {
    let mut quotas = Map::new();
    let Some(include) = balance_data.and_then(|data| data.get("included")) else {
        // `purchased` is still checked below when `included` is absent.
        maybe_purchased(&mut quotas, balance_data);
        return quotas;
    };
    if !js_truthy(include) {
        maybe_purchased(&mut quotas, balance_data);
        return quotas;
    }

    for (key, label) in [("session", "Session (5h)"), ("weekly", "Weekly (7d)")] {
        let window = match include.get(key) {
            Some(window) if js_truthy(window) => window,
            _ => continue,
        };
        let rem = match window.get("remaining_percent") {
            Some(value) => js_to_number(value),
            None => js_to_number(&Value::Null),
        };
        let rem_pct = if rem.is_finite() {
            rem.clamp(0.0, 100.0)
        } else {
            100.0
        };
        let mut row = Map::new();
        row.insert(
            "used".into(),
            number_value(js_round((100.0 - rem_pct) * 100.0) / 100.0),
        );
        row.insert("total".into(), json!(100));
        row.insert("remainingPercentage".into(), number_value(rem_pct));
        row.insert(
            "resetAt".into(),
            match window.get("resets_at").filter(|v| js_truthy(v)) {
                Some(value) => value.clone(),
                None => Value::Null,
            },
        );
        row.insert("unlimited".into(), json!(false));
        quotas.insert(label.to_string(), Value::Object(row));
    }

    let allowance = include.get("allowance_usd");
    let balance = include.get("balance_usd");
    if let (Some(allowance), Some(balance)) = (allowance, balance) {
        if !allowance.is_null() && !balance.is_null() {
            let allowance_value = js_or_zero(allowance);
            let balance_value = js_or_zero(balance);
            let used = (allowance_value - balance_value).max(0.0);
            let used = js_round(used * 100.0) / 100.0;
            let rem_pct = if allowance_value > 0.0 {
                js_round((balance_value / allowance_value) * 10_000.0) / 100.0
            } else {
                0.0
            };
            let mut row = Map::new();
            row.insert("used".into(), number_value(used));
            row.insert("total".into(), number_value(allowance_value));
            row.insert("remainingPercentage".into(), number_value(rem_pct));
            row.insert(
                "resetAt".into(),
                include
                    .get("period")
                    .and_then(|period| period.get("until"))
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or(Value::Null),
            );
            row.insert("unlimited".into(), json!(false));
            row.insert("unit".into(), json!("USD"));
            quotas.insert("Allowance ($)".to_string(), Value::Object(row));
        }
    }

    maybe_purchased(&mut quotas, balance_data);
    quotas
}

/// `if (Number(balanceData?.purchased?.balance_usd) > 0)` — a positive credit
/// balance becomes its own row with no `resetAt`/`unlimited`.
fn maybe_purchased(quotas: &mut Map<String, Value>, balance_data: Option<&Value>) {
    let purchased = balance_data
        .and_then(|data| data.get("purchased"))
        .and_then(|purchased| purchased.get("balance_usd"));
    let value = purchased.map(js_to_number).unwrap_or(f64::NAN);
    // `Number(x) > 0` — false for NaN, which is the "skip" case.
    let positive = matches!(value.partial_cmp(&0.0), Some(std::cmp::Ordering::Greater));
    if !positive {
        return;
    }
    let mut row = Map::new();
    row.insert("used".into(), json!(0));
    row.insert("total".into(), number_value(value));
    row.insert("remainingPercentage".into(), json!(100));
    row.insert("isCreditBalance".into(), json!(true));
    row.insert("currency".into(), json!("$"));
    quotas.insert("Purchased Credits".to_string(), Value::Object(row));
}

/// The `getOllamaUsage` envelope, after the three fetches.
///
/// `usage_data` is the `/api/usage` body, `me` the `/api/me` body (or `None`
/// when that call failed), `balance_data` the `/api/balance` body or `None`.
/// `monthly_reset_at` is the caller-computed `nextMonthlyResetFromSignup` value,
/// or `None`.
pub fn ollama_usage_envelope(
    usage_data: Option<&Value>,
    me: Option<&Value>,
    balance_data: Option<&Value>,
    monthly_reset_at: Option<&Value>,
) -> Value {
    let plan_raw = match me.and_then(|me| me.get("Plan")) {
        Some(Value::String(text)) => Some(Value::String(text.clone())),
        _ => None,
    };
    let plan = ollama_plan(plan_raw.as_ref());

    let limits = usage_data
        .and_then(|data| data.get("limits"))
        .filter(|limits| js_truthy(limits) && limits.is_object());

    let mut quotas = ollama_window_quotas(limits, monthly_reset_at);
    if quotas.is_empty() {
        quotas = ollama_balance_quotas(balance_data);
    }

    let mut out = Map::new();
    out.insert("plan".into(), json!(plan));
    if quotas.is_empty() {
        out.insert(
            "message".into(),
            json!("Ollama Cloud connected. No usage limits reported."),
        );
        out.insert("quotas".into(), Value::Object(Map::new()));
    } else {
        out.insert("quotas".into(), Value::Object(quotas));
    }
    Value::Object(out)
}

/// The `planRaw.toLowerCase() === "free" && me?.CreatedAt` guard plus
/// `nextMonthlyResetFromSignup`, as the serialised ISO string the source writes.
///
/// `None` (an invalid Date) and a `CreatedAt` that only makes the loop return
/// `null` both flatten to the source's `null`, because the caller applies
/// `|| null` to the whole expression.
pub fn ollama_monthly_reset_at(
    plan_raw: Option<&Value>,
    created_at: Option<&Value>,
    created_at_ms: Option<i64>,
    now_ms: i64,
) -> Option<String> {
    let plan = match plan_raw {
        Some(Value::String(text)) => text.to_lowercase(),
        _ => String::new(),
    };
    if plan != "free" {
        return None;
    }
    // `me?.CreatedAt` must be truthy; the caller resolves it to millis.
    created_at.filter(|v| js_truthy(v))?;
    let parts: UtcParts = next_monthly_reset_from_signup(created_at_ms, now_ms)?;
    js_date_core::iso_from_millis(parts.to_millis() as f64)
}

/// `Number(value) || 0`.
fn js_or_zero(value: &Value) -> f64 {
    let number = js_to_number(value);
    if number == 0.0 || number.is_nan() {
        0.0
    } else {
        number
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
    // `tests/compat/usage-report-crosscheck.mjs` (stubbed fetches).

    #[test]
    fn the_plan_label_only_upper_cases_the_first_letter() {
        assert_eq!(ollama_plan(Some(&json!("pRo"))), "Pro");
        assert_eq!(ollama_plan(Some(&json!("free"))), "Free");
        assert_eq!(ollama_plan(Some(&json!(""))), "Ollama Cloud");
        assert_eq!(ollama_plan(Some(&json!(5))), "Ollama Cloud");
        assert_eq!(ollama_plan(None), "Ollama Cloud");
    }

    #[test]
    fn windows_skip_missing_and_non_numeric_usage_but_keep_zero() {
        let quotas = ollama_window_quotas(
            Some(&json!({
                "session": {"usage": "0.35"},
                "weekly": {"usage": "abc"},
                "monthly": {"usage": null}
            })),
            None,
        );
        assert_eq!(quotas.len(), 1);
        assert_eq!(quotas["Session (5h)"]["used"], json!(35));

        let zeros = ollama_window_quotas(
            Some(&json!({"session": {"usage": 0}, "weekly": {"usage": -1}})),
            None,
        );
        assert_eq!(zeros["Session (5h)"]["used"], json!(0));
        assert_eq!(zeros["Weekly (7d)"]["used"], json!(0));
    }

    #[test]
    fn only_the_monthly_window_takes_the_signup_reset() {
        let reset = json!("2026-11-30T00:00:00.000Z");
        let quotas = ollama_window_quotas(
            Some(&json!({"session": {"usage": 0.5}, "monthly": {"usage": 0.5}})),
            Some(&reset),
        );
        assert_eq!(quotas["Session (5h)"]["resetAt"], json!(null));
        assert_eq!(quotas["Monthly"]["resetAt"], reset);
    }

    #[test]
    fn balance_rows_follow_the_included_block() {
        let quotas = ollama_balance_quotas(Some(&json!({"included": {
            "session": {"remaining_percent": 40, "resets_at": "2026-01-15T00:00:00Z"}
        }})));
        assert_eq!(quotas["Session (5h)"]["used"], json!(60));
        assert_eq!(quotas["Session (5h)"]["remainingPercentage"], json!(40));
        assert_eq!(
            quotas["Session (5h)"]["resetAt"],
            json!("2026-01-15T00:00:00Z")
        );

        // A non-finite remaining defaults to 100%; above 100 clamps.
        let clamped = ollama_balance_quotas(Some(&json!({"included": {
            "session": {"remaining_percent": "abc"}, "weekly": {"remaining_percent": 150}
        }})));
        assert_eq!(clamped["Session (5h)"]["remainingPercentage"], json!(100));
        assert_eq!(clamped["Weekly (7d)"]["remainingPercentage"], json!(100));
        assert_eq!(clamped["Weekly (7d)"]["used"], json!(0));
    }

    #[test]
    fn the_allowance_row_and_purchased_credits_are_independent() {
        let allowance = ollama_balance_quotas(Some(&json!({"included": {
            "allowance_usd": 10, "balance_usd": 4, "period": {"until": "2026-02-01T00:00:00Z"}
        }})));
        assert_eq!(allowance["Allowance ($)"]["used"], json!(6));
        assert_eq!(allowance["Allowance ($)"]["total"], json!(10));
        assert_eq!(allowance["Allowance ($)"]["remainingPercentage"], json!(40));
        assert_eq!(allowance["Allowance ($)"]["unit"], json!("USD"));

        // Purchased credits carry no resetAt/unlimited.
        let purchased = ollama_balance_quotas(Some(&json!({"purchased": {"balance_usd": 5}})));
        let row = &purchased["Purchased Credits"];
        assert_eq!(row["total"], json!(5));
        assert_eq!(row["isCreditBalance"], json!(true));
        assert!(row.get("resetAt").is_none());
        assert!(row.get("unlimited").is_none());

        // Both can coexist.
        let both = ollama_balance_quotas(Some(&json!({
            "included": {"session": {"remaining_percent": 100}},
            "purchased": {"balance_usd": 5}
        })));
        assert!(both.contains_key("Session (5h)"));
        assert!(both.contains_key("Purchased Credits"));
    }

    #[test]
    fn the_envelope_uses_windows_before_balance_and_messages_when_empty() {
        let windows = ollama_usage_envelope(
            Some(&json!({"limits": {"session": {"usage": 0.5}}})),
            None,
            Some(&json!({"included": {"weekly": {"remaining_percent": 10}}})),
            None,
        );
        assert_eq!(windows["quotas"].as_object().unwrap().len(), 1);
        assert_eq!(windows["quotas"]["Session (5h)"]["used"], json!(50));

        let empty = ollama_usage_envelope(Some(&json!({"limits": {}})), None, None, None);
        assert_eq!(empty["plan"], json!("Ollama Cloud"));
        assert_eq!(
            empty["message"],
            json!("Ollama Cloud connected. No usage limits reported.")
        );
        assert_eq!(empty["quotas"], json!({}));
    }

    #[test]
    fn the_signup_reset_needs_a_free_plan_and_a_created_at() {
        let now = 1_785_000_000_000i64;
        let created = 1_769_817_600_000i64; // 2026-01-31T00:00:00Z
        let iso =
            ollama_monthly_reset_at(Some(&json!("free")), Some(&json!("x")), Some(created), now);
        // Anchored 2026-01-31, "now" 2026-07-25 → the next reset is July 31.
        assert_eq!(iso.as_deref(), Some("2026-07-31T00:00:00.000Z"));
        // Not free, no CreatedAt, or unparseable.
        assert_eq!(
            ollama_monthly_reset_at(Some(&json!("pro")), Some(&json!("x")), Some(created), now),
            None
        );
        assert_eq!(
            ollama_monthly_reset_at(Some(&json!("free")), None, Some(created), now),
            None
        );
        assert_eq!(
            ollama_monthly_reset_at(Some(&json!("free")), Some(&json!("x")), None, now),
            None
        );
    }
}
