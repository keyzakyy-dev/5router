//! Port of the pure helpers and post-fetch shaping in `usage/github.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `formatGitHubQuotaSnapshot(quota)` | [`format_github_quota_snapshot`] |
//! | `getGitHubUsage` shaping | [`github_usage_envelope`] |
//!
//! **Not ported:** `proxyAwareFetch`, the registry-derived header block
//! (`PROVIDER_OAUTH.github`) and `response.json()`. The envelope is handed
//! already-parsed JSON, so a non-JSON **body** is a transport concern; a `null`
//! body is modelled because the source's own `data.quota_snapshots` read throws
//! on it.
//!
//! # Fidelity — this handler throws, it does not report
//!
//! Every failure path in the source is a `throw` inside one `try`, so the
//! caller only ever sees `Failed to fetch GitHub usage: <inner>`. The port keeps
//! that: [`github_usage_envelope`] returns `Err(inner_message)` and the wrapper
//! text is added by the caller. The success paths return `Ok`.
//!
//! `JSON.stringify` drops keys whose value is `undefined`, so an absent
//! `copilot_plan` / `quota_reset_date` / `limited_user_reset_date` omits the key
//! rather than emitting `null` — [`github_usage_envelope`] does the same.
//!
//! # `undefined` in the arithmetic
//!
//! `quota.entitlement - quota.remaining` with either side missing is `NaN`, and
//! `JSON.stringify(NaN)` is `null`. [`js_sub`] maps that to `Value::Null`
//! instead of losing the key.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::{js_truthy, reset_at_value};

/// `formatGitHubQuotaSnapshot(quota)`.
pub fn format_github_quota_snapshot(quota: Option<&Value>) -> Value {
    let Some(quota) = quota.filter(|v| js_truthy(v)) else {
        return json!({ "used": 0, "total": 0, "unlimited": true });
    };

    let mut out = Map::new();
    out.insert(
        "used".into(),
        js_sub(quota.get("entitlement"), quota.get("remaining")),
    );
    // `total`/`remaining` are raw reads: `undefined` drops the key, a string
    // stays a string. Only `used` is arithmetic.
    if let Some(total) = quota.get("entitlement") {
        out.insert("total".into(), total.clone());
    }
    if let Some(remaining) = quota.get("remaining") {
        out.insert("remaining".into(), remaining.clone());
    }
    // `quota.unlimited || false` yields the value itself when truthy.
    out.insert(
        "unlimited".into(),
        match quota.get("unlimited").filter(|v| js_truthy(v)) {
            Some(found) => found.clone(),
            None => json!(false),
        },
    );
    Value::Object(out)
}

/// Post-fetch shaping of `getGitHubUsage`. `Err` carries the message the
/// source's outer `catch` would prefix with `Failed to fetch GitHub usage: `.
pub fn github_usage_envelope(
    access_token: Option<&Value>,
    ok: bool,
    data: Option<&Value>,
    error_text: Option<&str>,
) -> Result<Value, String> {
    if !access_token.is_some_and(js_truthy) {
        return Err(
            "No GitHub access token available. Please re-authorize the connection.".to_string(),
        );
    }
    if !ok {
        return Err(format!("GitHub API error: {}", error_text.unwrap_or("")));
    }
    // `await response.json()` produced `null`, so `data.quota_snapshots` throws.
    let Some(data) = data else {
        return Err("Cannot read properties of null (reading 'quota_snapshots')".to_string());
    };

    let reset_date = data.get("quota_reset_date");
    if let Some(snapshots) = data.get("quota_snapshots").filter(|v| js_truthy(v)) {
        let reset_at = reset_at_value(reset_date);
        let mut quotas = Map::new();
        for (name, key) in [
            ("chat", "chat"),
            ("completions", "completions"),
            ("premium_interactions", "premium_interactions"),
        ] {
            quotas.insert(name.to_string(), with_reset(snapshots.get(key), &reset_at));
        }
        let mut out = Map::new();
        if let Some(plan) = data.get("copilot_plan") {
            out.insert("plan".into(), plan.clone());
        }
        if let Some(date) = reset_date {
            out.insert("resetDate".into(), date.clone());
        }
        out.insert("quotas".into(), Value::Object(quotas));
        return Ok(Value::Object(out));
    }

    let monthly = data.get("monthly_quotas");
    let limited = data.get("limited_user_quotas");
    if monthly.is_some_and(js_truthy) || limited.is_some_and(js_truthy) {
        // `data.monthly_quotas || {}` picks the truthy side, so a falsy one is
        // replaced wholesale rather than merged.
        let monthly_quotas = monthly.filter(|v| js_truthy(v));
        let used_quotas = limited.filter(|v| js_truthy(v));
        let reset_at = reset_at_value(data.get("limited_user_reset_date"));

        let mut quotas = Map::new();
        for key in ["chat", "completions"] {
            let mut row = Map::new();
            row.insert("used".into(), or_zero(used_quotas.and_then(|q| q.get(key))));
            row.insert(
                "total".into(),
                or_zero(monthly_quotas.and_then(|q| q.get(key))),
            );
            row.insert("unlimited".into(), json!(false));
            row.insert("resetAt".into(), reset_at.clone());
            quotas.insert(key.to_string(), Value::Object(row));
        }

        let mut out = Map::new();
        // `data.copilot_plan || data.access_type_sku` — a falsy plan id falls
        // through to the sku, and an absent sku drops the key entirely.
        if let Some(plan) = data
            .get("copilot_plan")
            .filter(|v| js_truthy(v))
            .or_else(|| data.get("access_type_sku"))
        {
            out.insert("plan".into(), plan.clone());
        }
        if let Some(date) = data.get("limited_user_reset_date") {
            out.insert("resetDate".into(), date.clone());
        }
        out.insert("quotas".into(), Value::Object(quotas));
        return Ok(Value::Object(out));
    }

    Ok(json!({ "message": "GitHub Copilot connected. Unable to parse quota data." }))
}

/// `{ ...formatGitHubQuotaSnapshot(q), resetAt }`.
fn with_reset(quota: Option<&Value>, reset_at: &Value) -> Value {
    let Value::Object(mut row) = format_github_quota_snapshot(quota) else {
        unreachable!("snapshot rows are always objects")
    };
    row.insert("resetAt".into(), reset_at.clone());
    Value::Object(row)
}

/// `a || 0` — keeps a non-number (`"5"`, `{}`) exactly as the source does.
fn or_zero(value: Option<&Value>) -> Value {
    match value {
        Some(found) if js_truthy(found) => found.clone(),
        _ => json!(0),
    }
}

/// `ToNumber(value)` with `undefined` promoted to `NaN`.
fn to_number(value: Option<&Value>) -> f64 {
    match value {
        Some(found) => js_to_number(found),
        None => f64::NAN,
    }
}

/// `a - b`, as JSON: `NaN`/`±Infinity` serialise to `null`.
fn js_sub(a: Option<&Value>, b: Option<&Value>) -> Value {
    if !(a.is_some() && b.is_some()) {
        return Value::Null;
    }
    crate::number_value(to_number(a) - to_number(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_needs_a_truthy_quota() {
        assert_eq!(
            format_github_quota_snapshot(None),
            json!({"used": 0, "total": 0, "unlimited": true})
        );
        assert_eq!(
            format_github_quota_snapshot(Some(&Value::Null)),
            json!({"used": 0, "total": 0, "unlimited": true})
        );
        let row = format_github_quota_snapshot(Some(&json!({
            "entitlement": 300, "remaining": 120, "unlimited": false
        })));
        assert_eq!(row["used"], json!(180));
        assert_eq!(row["total"], json!(300));
        assert_eq!(row["remaining"], json!(120));
        assert_eq!(row["unlimited"], json!(false));
        // Key order is exactly the source's object literal.
        let keys: Vec<&str> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, ["used", "total", "remaining", "unlimited"]);
    }

    #[test]
    fn snapshot_arithmetic_coerces_and_nulls_nan() {
        let row =
            format_github_quota_snapshot(Some(&json!({"entitlement": "10", "remaining": "4"})));
        // Only `used` is arithmetic; `total`/`remaining` are raw reads.
        assert_eq!(row["used"], json!(6));
        assert_eq!(row["total"], json!("10"));
        assert_eq!(row["remaining"], json!("4"));
        // A missing operand is `NaN` → `null`, not a dropped key.
        let row = format_github_quota_snapshot(Some(&json!({"entitlement": 10})));
        assert_eq!(row["used"], Value::Null);
        assert_eq!(row["total"], json!(10));
        assert!(row.as_object().unwrap().get("remaining").is_none());
        // `quota.unlimited || false` yields the truthy value itself.
        assert_eq!(
            format_github_quota_snapshot(Some(&json!({"unlimited": "yes"})))["unlimited"],
            json!("yes")
        );
        assert_eq!(
            format_github_quota_snapshot(Some(&json!({"unlimited": 0})))["unlimited"],
            json!(false)
        );
    }

    #[test]
    fn paid_snapshots_share_one_reset() {
        let data = json!({
            "copilot_plan": "individual",
            "quota_reset_date": "2026-01-01T00:00:00Z",
            "quota_snapshots": {
                "chat": {"entitlement": 300, "remaining": 200, "unlimited": false},
                "completions": {"entitlement": 2000, "remaining": 1500},
                "premium_interactions": {"entitlement": 50, "remaining": 50}
            }
        });
        let out = github_usage_envelope(Some(&json!("tok")), true, Some(&data), None).unwrap();
        assert_eq!(out["plan"], json!("individual"));
        assert_eq!(out["resetDate"], json!("2026-01-01T00:00:00Z"));
        assert_eq!(out["quotas"]["chat"]["used"], json!(100));
        assert_eq!(
            out["quotas"]["chat"]["resetAt"],
            json!("2026-01-01T00:00:00.000Z")
        );
        // `unlimited` absent on a snapshot object → `false`.
        assert_eq!(out["quotas"]["completions"]["unlimited"], json!(false));
        // A missing snapshot is the all-zero unlimited row, still with a reset.
        let missing = json!({
            "quota_snapshots": {"chat": null},
            "quota_reset_date": 1700000000
        });
        let out = github_usage_envelope(Some(&json!("t")), true, Some(&missing), None).unwrap();
        assert_eq!(
            out["quotas"]["completions"],
            json!({"used": 0, "total": 0, "unlimited": true,
                   "resetAt": "2023-11-14T22:13:20.000Z"})
        );
        assert_eq!(out["quotas"]["chat"]["unlimited"], json!(true));
        // `copilot_plan` absent → the key is dropped, not null.
        assert!(out.as_object().unwrap().get("plan").is_none());
    }

    #[test]
    fn free_quotas_keep_raw_values() {
        let data = json!({
            "access_type_sku": "copilot_free",
            "limited_user_reset_date": "2026-02-01",
            "monthly_quotas": {"chat": 50, "completions": 2000},
            "limited_user_quotas": {"chat": "12"}
        });
        let out = github_usage_envelope(Some(&json!("tok")), true, Some(&data), None).unwrap();
        assert_eq!(out["plan"], json!("copilot_free"));
        assert_eq!(
            out["quotas"]["chat"]["used"],
            json!("12"),
            "a string is passed through"
        );
        assert_eq!(out["quotas"]["chat"]["total"], json!(50));
        assert_eq!(out["quotas"]["completions"]["used"], json!(0));
        assert_eq!(
            out["quotas"]["chat"]["resetAt"],
            json!("2026-02-01T00:00:00.000Z")
        );
        assert_eq!(out["quotas"]["chat"]["unlimited"], json!(false));

        // `monthly_quotas` falsy but `limited_user_quotas` truthy still enters
        // the branch; the totals then all collapse to `0`.
        let only_limited = json!({"limited_user_quotas": {"chat": 3}});
        let out =
            github_usage_envelope(Some(&json!("t")), true, Some(&only_limited), None).unwrap();
        assert_eq!(out["quotas"]["chat"]["total"], json!(0));
        assert_eq!(out["quotas"]["chat"]["used"], json!(3));
    }

    #[test]
    fn every_failure_is_a_throw() {
        assert_eq!(
            github_usage_envelope(None, true, Some(&json!({})), None),
            Err("No GitHub access token available. Please re-authorize the connection.".into())
        );
        assert_eq!(
            github_usage_envelope(Some(&json!("")), true, Some(&json!({})), None),
            Err("No GitHub access token available. Please re-authorize the connection.".into())
        );
        assert_eq!(
            github_usage_envelope(Some(&json!("t")), false, None, Some("nope")),
            Err("GitHub API error: nope".into())
        );
        assert_eq!(
            github_usage_envelope(Some(&json!("t")), true, None, None),
            Err("Cannot read properties of null (reading 'quota_snapshots')".into())
        );
        // A parseable but shapeless body is a plain message, not a throw.
        assert_eq!(
            github_usage_envelope(Some(&json!("t")), true, Some(&json!({"x": 1})), None),
            Ok(json!({ "message": "GitHub Copilot connected. Unable to parse quota data." }))
        );
        assert_eq!(
            github_usage_envelope(Some(&json!("t")), true, Some(&json!(5)), None),
            Ok(json!({ "message": "GitHub Copilot connected. Unable to parse quota data." }))
        );
    }
}
