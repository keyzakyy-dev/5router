//! Port of the pure helpers and post-fetch shaping in `usage/deeprelay.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `centsToUsd(cents)` | [`cents_to_usd`] |
//! | `authHeaders(apiKey)` | [`deeprelay_auth_headers`] |
//! | `readErrorCode(body)` | [`read_error_code`] |
//! | `spendQuota(usageBody)` | [`spend_quota`] |
//! | `getDeepRelayUsage` shaping | [`deeprelay_usage_envelope`] |
//!
//! **Not ported:** `fetchWithTimeout`, `fetchUsageSpend` and its
//! `AbortController`/`setTimeout` pair. The envelope takes the balance response
//! plus the already-derived spend row, so the 5 s usage timeout stays in JS.
//!
//! # Fidelity
//!
//! - `centsToUsd` is `Math.round(cents) / 100`, **not** `cursor.js`'s
//!   `Number((cents / 100).toFixed(2))`; `1.005` cents differs between them, so
//!   [`cents_to_usd`] is deliberately separate from
//!   [`crate::cursor_quota::cents_to_usd`].
//! - `readErrorCode` uses `||`, so a falsy `code` (`""`, `0`, `false`) falls
//!   through to `type`, then to the top-level `code`, then to `null`.
//! - `spendQuota` keeps the lexicographically smallest ISO `bucket_start`, which
//!   is chronological for the `toISOString` values `parseResetTime` emits.
//! - `used`/`total` on the balance row are inverted on purpose (the wallet is
//!   money left, not money spent) — do not "fix" it.

use serde_json::{json, Map, Value};

use usage_models_core::{parse_reset_time, to_finite_number};

use crate::{js_round, js_truthy, number_value};

/// `Math.round(toFiniteNumber(cents, 0)) / 100`.
pub fn cents_to_usd(cents: Option<&Value>) -> f64 {
    js_round(to_finite_number(cents, 0.0)) / 100.0
}

/// `authHeaders(apiKey)`.
pub fn deeprelay_auth_headers(api_key: &str) -> [(&'static str, String); 2] {
    [
        ("Authorization", format!("Bearer {}", crate::trim(api_key))),
        ("Accept", "application/json".to_string()),
    ]
}

/// `readErrorCode(body)`.
pub fn read_error_code(body: Option<&Value>) -> Option<Value> {
    let candidates = [
        body.and_then(|b| b.get("error"))
            .and_then(|e| e.get("code")),
        body.and_then(|b| b.get("error"))
            .and_then(|e| e.get("type")),
        body.and_then(|b| b.get("code")),
    ];
    candidates
        .into_iter()
        .flatten()
        .find(|value| js_truthy(value))
        .cloned()
}

/// `spendQuota(usageBody)` — `None` for an empty or unreadable history.
pub fn spend_quota(usage_body: Option<&Value>) -> Option<Value> {
    let rows = usage_body
        .and_then(|body| body.get("data"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if rows.is_empty() {
        return None;
    }

    let mut total_cents = 0.0;
    let mut earliest: Option<String> = None;
    for row in &rows {
        if !row.is_object() {
            continue;
        }
        total_cents += to_finite_number(row.get("cost_cents"), 0.0);
        if let Some(bucket_start) = parse_reset_time(row.get("bucket_start")) {
            if earliest.as_ref().is_none_or(|first| bucket_start < *first) {
                earliest = Some(bucket_start);
            }
        }
    }

    let mut out = Map::new();
    out.insert("used".into(), number_value(js_round(total_cents) / 100.0));
    out.insert("total".into(), json!(0));
    out.insert("remainingPercentage".into(), json!(100));
    out.insert("resetAt".into(), Value::Null);
    out.insert("unlimited".into(), json!(true));
    out.insert("unit".into(), json!("USD"));
    out.insert(
        "windowStart".into(),
        earliest.map(Value::String).unwrap_or(Value::Null),
    );
    Some(Value::Object(out))
}

/// Post-fetch shaping of `getDeepRelayUsage`. `spend` is the row
/// [`spend_quota`] produced from the separate usage call (or `None`).
pub fn deeprelay_usage_envelope(
    api_key: Option<&str>,
    ok: bool,
    status: i64,
    body: Option<&Value>,
    text: Option<&str>,
    spend: Option<Value>,
) -> Value {
    const PLAN: &str = "DeepRelay";

    if !api_key.is_some_and(|key| !crate::trim(key).is_empty()) {
        return json!({ "message": "DeepRelay API key not available. Add a key to view usage." });
    }
    if status == 401 {
        return json!({ "plan": PLAN, "message": "DeepRelay authentication failed. Check the API key." });
    }
    if status == 403 {
        let scope_missing = read_error_code(body).as_ref() == Some(&json!("insufficient_scope"));
        return json!({
            "plan": PLAN,
            "message": if scope_missing {
                "DeepRelay key is missing the billing:read scope needed to read the wallet."
            } else {
                "DeepRelay access forbidden for this API key."
            },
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
            "plan": PLAN,
            "message": format!("DeepRelay balance API error ({status}){suffix}"),
        });
    }
    let Some(balance) = body.filter(|v| v.is_object()) else {
        return json!({ "plan": PLAN, "message": "DeepRelay balance response was not JSON." });
    };

    // `balance.balance_dollars !== undefined` — a present `null` takes this
    // branch and coerces to 0; only an absent key falls back to cents.
    let dollars = match balance.get("balance_dollars") {
        Some(value) => to_finite_number(Some(value), 0.0),
        None => cents_to_usd(balance.get("balance_cents")),
    };

    let mut quotas = Map::new();
    let mut wallet = Map::new();
    wallet.insert("used".into(), json!(0));
    wallet.insert(
        "total".into(),
        number_value((js_round(dollars * 100.0) / 100.0).max(0.0)),
    );
    wallet.insert(
        "remainingPercentage".into(),
        json!(if dollars > 0.0 { 100 } else { 0 }),
    );
    wallet.insert("resetAt".into(), Value::Null);
    wallet.insert("unlimited".into(), json!(false));
    wallet.insert("unit".into(), json!("USD"));
    quotas.insert("Balance ($)".into(), Value::Object(wallet));

    let burn_per_hour = cents_to_usd(balance.get("burn_cents_per_hour"));
    if burn_per_hour > 0.0 {
        let mut burn = Map::new();
        burn.insert("used".into(), number_value(burn_per_hour));
        burn.insert("total".into(), json!(0));
        burn.insert("remainingPercentage".into(), json!(100));
        burn.insert("resetAt".into(), Value::Null);
        burn.insert("unlimited".into(), json!(true));
        burn.insert("unit".into(), json!("USD"));
        quotas.insert("Burn rate ($/h)".into(), Value::Object(burn));
    }

    if let Some(spend) = spend {
        quotas.insert("Spend (30d)".into(), spend);
    }

    json!({ "plan": PLAN, "quotas": Value::Object(quotas) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cents_round_before_dividing() {
        assert_eq!(cents_to_usd(Some(&json!(445))), 4.45);
        assert_eq!(cents_to_usd(Some(&json!(0.5))), 0.01);
        assert_eq!(cents_to_usd(Some(&json!(-1.5))), -0.01);
        assert_eq!(cents_to_usd(Some(&json!("120"))), 1.2);
        assert_eq!(cents_to_usd(Some(&json!("abc"))), 0.0);
        assert_eq!(cents_to_usd(None), 0.0);
        // The cursor variant would give 0.01 here too, but 100.5 vs 100.49
        // cents is where `Math.round` and `toFixed` part ways.
        assert_eq!(cents_to_usd(Some(&json!(100.49))), 1.0);
    }

    #[test]
    fn error_code_prefers_error_then_top_level() {
        assert_eq!(
            read_error_code(Some(&json!({"error": {"code": "x"}}))),
            Some(json!("x"))
        );
        assert_eq!(
            read_error_code(Some(&json!({"error": {"code": "", "type": "t"}}))),
            Some(json!("t"))
        );
        assert_eq!(
            read_error_code(Some(&json!({"code": "c"}))),
            Some(json!("c"))
        );
        assert_eq!(
            read_error_code(Some(&json!({"error": {"code": 0}, "code": "c"}))),
            Some(json!("c"))
        );
        assert_eq!(read_error_code(Some(&json!({}))), None);
        assert_eq!(read_error_code(None), None);
    }

    #[test]
    fn spend_sums_cents_and_keeps_the_earliest_bucket() {
        assert!(spend_quota(None).is_none());
        assert!(spend_quota(Some(&json!({"data": []}))).is_none());
        assert!(spend_quota(Some(&json!({"data": "x"}))).is_none());

        let row = spend_quota(Some(&json!({"data": [
            {"cost_cents": 120.4, "bucket_start": "2026-03-02T00:00:00Z"},
            {"cost_cents": 80, "bucket_start": "2026-03-01T00:00:00Z"},
            null, 5, "x",
            {"cost_cents": "abc"}
        ]})))
        .unwrap();
        assert_eq!(row["used"], json!(2));
        assert_eq!(row["windowStart"], json!("2026-03-01T00:00:00.000Z"));
        assert_eq!(row["total"], json!(0));
        assert_eq!(row["unlimited"], json!(true));

        let no_bucket = spend_quota(Some(&json!({"data": [{"cost_cents": 1}]}))).unwrap();
        assert_eq!(no_bucket["windowStart"], Value::Null);
    }

    #[test]
    fn envelope_wallet_and_burn() {
        let body = json!({
            "balance_cents": 445,
            "balance_dollars": 4.45,
            "burn_cents_per_hour": 0
        });
        let out = deeprelay_usage_envelope(Some("k"), true, 200, Some(&body), None, None);
        assert_eq!(out["plan"], json!("DeepRelay"));
        assert_eq!(out["quotas"]["Balance ($)"]["total"], json!(4.45));
        assert_eq!(
            out["quotas"]["Balance ($)"]["remainingPercentage"],
            json!(100)
        );
        assert_eq!(out["quotas"]["Balance ($)"]["used"], json!(0));
        // Zero burn → no row at all.
        assert!(out["quotas"].get("Burn rate ($/h)").is_none());

        let burning = json!({"balance_dollars": 0, "burn_cents_per_hour": 250});
        let out = deeprelay_usage_envelope(Some("k"), true, 200, Some(&burning), None, None);
        assert_eq!(out["quotas"]["Burn rate ($/h)"]["used"], json!(2.5));
        assert_eq!(
            out["quotas"]["Balance ($)"]["remainingPercentage"],
            json!(0)
        );
        assert_eq!(out["quotas"]["Balance ($)"]["total"], json!(0));

        // Absent `balance_dollars` falls back to cents.
        let cents_only = json!({"balance_cents": 1234});
        let out = deeprelay_usage_envelope(Some("k"), true, 200, Some(&cents_only), None, None);
        assert_eq!(out["quotas"]["Balance ($)"]["total"], json!(12.34));

        let with_spend = spend_quota(Some(&json!({"data": [{"cost_cents": 100}]})));
        let out = deeprelay_usage_envelope(Some("k"), true, 200, Some(&body), None, with_spend);
        assert_eq!(out["quotas"]["Spend (30d)"]["used"], json!(1));
    }

    #[test]
    fn envelope_error_branches() {
        assert_eq!(
            deeprelay_usage_envelope(None, true, 200, Some(&json!({})), None, None)["message"],
            json!("DeepRelay API key not available. Add a key to view usage.")
        );
        assert_eq!(
            deeprelay_usage_envelope(Some("k"), false, 401, None, None, None)["message"],
            json!("DeepRelay authentication failed. Check the API key.")
        );
        assert_eq!(
            deeprelay_usage_envelope(
                Some("k"),
                false,
                403,
                Some(&json!({"error": {"code": "insufficient_scope"}})),
                None,
                None
            )["message"],
            json!("DeepRelay key is missing the billing:read scope needed to read the wallet.")
        );
        assert_eq!(
            deeprelay_usage_envelope(Some("k"), false, 403, None, None, None)["message"],
            json!("DeepRelay access forbidden for this API key.")
        );
        assert_eq!(
            deeprelay_usage_envelope(Some("k"), false, 502, None, Some("bad gateway"), None)
                ["message"],
            json!("DeepRelay balance API error (502): bad gateway")
        );
        // Truncated to 120 chars.
        let long = "x".repeat(200);
        let message = deeprelay_usage_envelope(Some("k"), false, 500, None, Some(&long), None)
            ["message"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            message.len(),
            "DeepRelay balance API error (500): ".len() + 120
        );
        assert_eq!(
            deeprelay_usage_envelope(Some("k"), true, 200, None, None, None)["message"],
            json!("DeepRelay balance response was not JSON.")
        );
    }
}
