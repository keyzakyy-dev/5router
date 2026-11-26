//! Port of the pure helpers and post-fetch shaping in `usage/opencode-go.js`
//! and `usage/opencode-zen.js`. The two files are the same handler with
//! different labels, so one module serves both via [`OpenCodeFlavor`].
//!
//! | JS | Rust |
//! |---|---|
//! | `parsePercent(value)` | [`parse_percent`] |
//! | the `QUOTA_NAMES` loop | [`percent_quotas`] |
//! | `getOpenCodeGoUsage` / `getOpenCodeZenUsage` shaping | [`opencode_usage_envelope`] |
//!
//! **Not ported:** `proxyAwareFetch` and the `json().catch(() => null)` read.
//!
//! # Fidelity
//!
//! - `parsePercent` takes a finite number as-is, else a **non-blank** string
//!   through `Number()`; so `" 25 "` is 25, `""` and `"  "` are `null`, and
//!   `true`/`null`/`{}` are `null`.
//! - The clamp is `Math.max(0, Math.min(100, toFiniteNumber(percent, 0)))`,
//!   applied *after* the null check, so a percent of `-5` becomes `0`, not a
//!   dropped row.
//! - Only 401 is the auth message on both flavors; 403 is its own branch and
//!   reads `error?.error?.type` for `"EntitlementError"`.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::{js_truthy, number_value, reset_at_value, trim};

/// The only two things the two handlers disagree on.
#[derive(Clone, Copy)]
pub struct OpenCodeFlavor {
    pub plan: &'static str,
    /// `subscriptionRequired` message on 403.
    pub entitled: &'static str,
}

pub const GO: OpenCodeFlavor = OpenCodeFlavor {
    plan: "OpenCode Go",
    entitled: "OpenCode Go subscription required for this API key.",
};

pub const ZEN: OpenCodeFlavor = OpenCodeFlavor {
    plan: "OpenCode Zen",
    entitled: "OpenCode Zen billing required for this API key.",
};

const QUOTA_NAMES: [(&str, &str); 3] = [
    ("rolling", "Rolling"),
    ("weekly", "Weekly"),
    ("monthly", "Monthly"),
];

/// `parsePercent(value)`.
pub fn parse_percent(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(number) => {
            let n = number.as_f64()?;
            n.is_finite().then_some(n)
        }
        Value::String(text) => {
            if text.trim().is_empty() {
                return None;
            }
            let n = js_to_number(&Value::String(text.clone()));
            n.is_finite().then_some(n)
        }
        _ => None,
    }
}

/// The `for (const [period, name] of Object.entries(QUOTA_NAMES))` loop.
pub fn percent_quotas(usage: &Value) -> Map<String, Value> {
    let mut quotas = Map::new();
    for (period, name) in QUOTA_NAMES {
        let Some(quota) = usage.get(period).filter(|v| js_truthy(v)) else {
            continue;
        };
        if !(quota.is_object() || quota.is_array()) {
            continue;
        }
        let Some(percent) = parse_percent(quota.get("percent")) else {
            continue;
        };
        let used = percent.clamp(0.0, 100.0);

        let mut row = Map::new();
        row.insert("used".into(), number_value(used));
        row.insert("total".into(), json!(100));
        row.insert("remaining".into(), number_value(100.0 - used));
        row.insert("remainingPercentage".into(), number_value(100.0 - used));
        row.insert("resetAt".into(), reset_at_value(quota.get("resetsAt")));
        row.insert("unlimited".into(), json!(false));
        quotas.insert(name.to_string(), Value::Object(row));
    }
    quotas
}

/// Post-fetch shaping of `getOpenCode{Go,Zen}Usage`.
pub fn opencode_usage_envelope(
    flavor: OpenCodeFlavor,
    api_key: Option<&str>,
    ok: bool,
    status: i64,
    error_body: Option<&Value>,
    data: Option<&Value>,
) -> Value {
    let plan = flavor.plan;

    if !api_key.is_some_and(|key| !trim(key).is_empty()) {
        return json!({ "message": format!("{plan} API key not available. Add a key to view usage.") });
    }
    if status == 401 {
        return json!({
            "plan": plan,
            "message": format!("{plan} authentication failed. Check the API key."),
        });
    }
    if status == 403 {
        let entitled = error_body
            .and_then(|body| body.get("error"))
            .and_then(|error| error.get("type"))
            .is_some_and(|kind| kind == "EntitlementError");
        let message = if entitled {
            flavor.entitled.to_string()
        } else {
            format!("{plan} access forbidden for this API key.")
        };
        return json!({ "plan": plan, "message": message });
    }
    if !ok {
        return json!({
            "plan": plan,
            "message": format!("{plan} usage API error ({status})."),
        });
    }

    let usage = data.and_then(|body| body.get("usage"));
    let Some(usage) = usage.filter(|v| js_truthy(v)) else {
        return json!({
            "plan": plan,
            "message": format!("{plan} usage response did not contain quota data."),
        });
    };
    if !(usage.is_object() || usage.is_array()) {
        return json!({
            "plan": plan,
            "message": format!("{plan} usage response did not contain quota data."),
        });
    }

    let quotas = percent_quotas(usage);
    if quotas.is_empty() {
        return json!({
            "plan": plan,
            "message": format!("{plan} usage response did not contain valid quota data."),
        });
    }

    json!({ "plan": plan, "quotas": Value::Object(quotas) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_accepts_numbers_and_non_blank_strings() {
        assert_eq!(parse_percent(Some(&json!(25))), Some(25.0));
        assert_eq!(parse_percent(Some(&json!("25"))), Some(25.0));
        assert_eq!(parse_percent(Some(&json!(" 25 "))), Some(25.0));
        assert_eq!(parse_percent(Some(&json!("1e2"))), Some(100.0));
        assert_eq!(parse_percent(Some(&json!(""))), None);
        assert_eq!(parse_percent(Some(&json!("   "))), None);
        assert_eq!(parse_percent(Some(&json!("abc"))), None);
        assert_eq!(parse_percent(Some(&json!(true))), None);
        assert_eq!(parse_percent(Some(&Value::Null)), None);
        assert_eq!(parse_percent(None), None);
    }

    #[test]
    fn quotas_clamp_and_keep_key_order() {
        let usage = json!({
            "rolling": {"percent": -5, "resetsAt": 1700000000},
            "weekly": {"percent": "40.5"},
            "monthly": {"percent": 250},
        });
        let quotas = percent_quotas(&usage);
        assert_eq!(quotas.len(), 3);
        assert_eq!(quotas["Rolling"]["used"], json!(0));
        assert_eq!(
            quotas["Rolling"]["resetAt"],
            json!("2023-11-14T22:13:20.000Z")
        );
        assert_eq!(quotas["Weekly"]["used"], json!(40.5));
        assert_eq!(quotas["Monthly"]["used"], json!(100));
        assert_eq!(quotas["Weekly"]["remaining"], json!(59.5));
        assert_eq!(quotas["Weekly"]["total"], json!(100));
        assert_eq!(quotas["Weekly"]["unlimited"], json!(false));
        let keys: Vec<&str> = quotas["Weekly"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "used",
                "total",
                "remaining",
                "remainingPercentage",
                "resetAt",
                "unlimited"
            ]
        );
    }

    #[test]
    fn quotas_skip_bad_entries() {
        let usage = json!({
            "rolling": null,
            "weekly": "not-an-object",
            "monthly": {"percent": null}
        });
        assert!(percent_quotas(&usage).is_empty());
        // An array is `typeof "object"` in JS, so it is not skipped; `percent`
        // is then absent and the row is.
        assert!(percent_quotas(&json!({"rolling": [1, 2]})).is_empty());
    }

    #[test]
    fn envelope_branches() {
        assert_eq!(
            opencode_usage_envelope(GO, Some(" "), true, 200, None, None)["message"],
            json!("OpenCode Go API key not available. Add a key to view usage.")
        );
        assert_eq!(
            opencode_usage_envelope(ZEN, Some("k"), false, 401, None, None)["message"],
            json!("OpenCode Zen authentication failed. Check the API key.")
        );
        assert_eq!(
            opencode_usage_envelope(
                GO,
                Some("k"),
                false,
                403,
                Some(&json!({"error": {"type": "EntitlementError"}})),
                None
            )["message"],
            json!("OpenCode Go subscription required for this API key.")
        );
        assert_eq!(
            opencode_usage_envelope(ZEN, Some("k"), false, 403, None, None)["message"],
            json!("OpenCode Zen access forbidden for this API key.")
        );
        assert_eq!(
            opencode_usage_envelope(GO, Some("k"), false, 500, None, None)["message"],
            json!("OpenCode Go usage API error (500).")
        );
        assert_eq!(
            opencode_usage_envelope(GO, Some("k"), true, 200, None, None)["message"],
            json!("OpenCode Go usage response did not contain quota data.")
        );
        assert_eq!(
            opencode_usage_envelope(GO, Some("k"), true, 200, None, Some(&json!({"usage": "x"})))
                ["message"],
            json!("OpenCode Go usage response did not contain quota data.")
        );
        assert_eq!(
            opencode_usage_envelope(
                ZEN,
                Some("k"),
                true,
                200,
                None,
                Some(&json!({"usage": {"rolling": {"percent": null}}}))
            )["message"],
            json!("OpenCode Zen usage response did not contain valid quota data.")
        );

        let out = opencode_usage_envelope(
            ZEN,
            Some("k"),
            true,
            200,
            None,
            Some(&json!({"usage": {"rolling": {"percent": 12}}})),
        );
        assert_eq!(out["plan"], json!("OpenCode Zen"));
        assert_eq!(out["quotas"]["Rolling"]["used"], json!(12));
    }
}
