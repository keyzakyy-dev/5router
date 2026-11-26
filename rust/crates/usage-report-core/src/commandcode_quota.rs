//! Port of the pure helpers and post-fetch shaping in `usage/commandcode.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `normalizePlanId(planId)` | [`normalize_plan_id`] |
//! | `qs(route, params)` | [`qs`] |
//! | `windowQuota(win)` | [`window_quota`] |
//! | `getCommandCodeUsage` shaping | [`commandcode_usage_envelope`] |
//!
//! **Not ported:** the `proxyAwareFetch` calls, `buildCommandCodeHeaders`, and
//! the `whoami → credits + subscriptions` fan-out. The envelope takes the three
//! responses as values (ADR-108).
//!
//! # Fidelity
//!
//! - `normalizePlanId` indexes a plain object literal, so a plan id equal to an
//!   `Object.prototype` key (`"constructor"`, `"__proto__"`, `"toString"`, …)
//!   returns a *non-string* from the source. Every downstream use then falls
//!   through to `rawPlanId` / `"Command Code"` with `cap = 0`, which is exactly
//!   what [`normalize_plan_id`] yields by returning the string itself.
//! - `qs` drops `null`/`undefined` params (not `0` or `""`) and serialises with
//!   `application/x-www-form-urlencoded` (`+` for space, `*`/`-`/`.`/`_`
//!   literal, everything else percent-encoded as UTF-8 bytes).
//! - `windowQuota` gates on the raw `win.resetAt` truthiness for
//!   `emptyMessage`, while `resetAt` itself goes through `parseResetTime`.
//! - `plan` is emitted as the raw JSON value, because `rawPlanId || "Command
//!   Code"` passes a non-string through untouched.

use serde_json::{json, Map, Value};

use usage_models_core::to_finite_number;

use crate::{js_round, js_truthy, number_value, reset_at_value, trim};

const PLAN_NAMES: [(&str, &str); 9] = [
    ("individual-go", "Go"),
    ("individual-go-v1", "Go"),
    ("individual-goat", "GOAT"),
    ("individual-pro", "Pro"),
    ("individual-pro-v1", "Pro"),
    ("individual-provider", "Provider"),
    ("individual-max", "Max"),
    ("individual-ultra", "Ultra"),
    ("teams-pro", "Teams Pro"),
];

const PLAN_CAPS: [(&str, f64); 9] = [
    ("individual-go", 10.0),
    ("individual-go-v1", 10.0),
    ("individual-goat", 70.0),
    ("individual-pro", 30.0),
    ("individual-pro-v1", 80.0),
    ("individual-provider", 15.0),
    ("individual-max", 150.0),
    ("individual-ultra", 300.0),
    ("teams-pro", 40.0),
];

const PLAN_ID_ALIASES: [(&str, &str); 7] = [
    ("go", "individual-go"),
    ("go-v1", "individual-go-v1"),
    ("goat", "individual-goat"),
    ("pro", "individual-pro"),
    ("provider", "individual-provider"),
    ("max", "individual-max"),
    ("ultra", "individual-ultra"),
];

fn lookup(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

fn cap_of(key: &str) -> Option<f64> {
    PLAN_CAPS.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// `normalizePlanId(planId)`.
pub fn normalize_plan_id(plan_id: Option<&Value>) -> Option<String> {
    let Value::String(text) = plan_id? else {
        return None;
    };
    let normalized = trim(text).to_lowercase();
    if let Some(alias) = lookup(&PLAN_ID_ALIASES, &normalized) {
        return Some(alias.to_string());
    }
    (!normalized.is_empty()).then_some(normalized)
}

/// `qs(route, params)` — `params` filtered to non-null, form-urlencoded.
pub fn qs(route: &str, params: &[(&str, Option<&Value>)]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (key, value) in params {
        let Some(value) = value else { continue };
        let text = match value {
            Value::Null => continue,
            other => crate::js_string(other),
        };
        parts.push(format!("{}={}", form_encode(key), form_encode(&text)));
    }
    if parts.is_empty() {
        route.to_string()
    } else {
        format!("{route}?{}", parts.join("&"))
    }
}

fn form_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `windowQuota(win)` — the command-code window, keyed on `used`/`cap`.
pub fn window_quota(win: Option<&Value>) -> Option<Value> {
    let win = win.filter(|v| v.is_object())?;
    let used = to_finite_number(win.get("used"), 0.0);
    let total = to_finite_number(win.get("cap"), 0.0);
    if total <= 0.0 && used <= 0.0 {
        return None;
    }
    let reset_raw = win.get("resetAt");

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), number_value(total));
    out.insert(
        "percentage".into(),
        number_value(if total > 0.0 {
            js_round((used / total) * 100.0)
        } else {
            0.0
        }),
    );
    out.insert(
        "colorPercentage".into(),
        number_value(if total > 0.0 {
            js_round(((total - used) / total) * 100.0)
        } else {
            100.0
        }),
    );
    out.insert("percentageIsUsed".into(), json!(true));
    out.insert("remaining".into(), number_value((total - used).max(0.0)));
    out.insert("unlimited".into(), json!(false));
    out.insert("resetAt".into(), reset_at_value(reset_raw));
    let no_reset = !reset_raw.is_some_and(js_truthy);
    out.insert(
        "emptyMessage".into(),
        if used == 0.0 && no_reset {
            json!("No usage in this window")
        } else {
            Value::Null
        },
    );
    Some(Value::Object(out))
}

/// One upstream response as the envelope sees it. `json: None` is
/// `response.json().catch(() => ({}))`.
pub struct Fetched<'a> {
    pub ok: bool,
    pub status: i64,
    pub json: Option<&'a Value>,
}

fn at<'a>(value: Option<&'a Value>, path: &[&str]) -> Option<&'a Value> {
    let mut current = value?;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

/// Post-fetch shaping of `getCommandCodeUsage`. Transport stays in JS.
pub fn commandcode_usage_envelope(
    api_key: Option<&str>,
    whoami: Fetched,
    credits: Fetched,
    subs: Fetched,
) -> Value {
    const PLAN_LABEL: &str = "Command Code";
    const AUTH: &str = "Command Code authentication failed. Check the API key.";

    if !api_key.is_some_and(|key| !crate::trim(key).is_empty()) {
        return json!({ "message": "Command Code API key not available. Add a key to view usage." });
    }

    if whoami.status == 401 || whoami.status == 403 {
        return json!({ "plan": PLAN_LABEL, "message": AUTH });
    }
    if !whoami.ok {
        return json!({
            "plan": PLAN_LABEL,
            "message": format!("Command Code usage API error ({})", whoami.status),
        });
    }
    if credits.status == 401 || credits.status == 403 || subs.status == 401 || subs.status == 403 {
        return json!({ "plan": PLAN_LABEL, "message": AUTH });
    }
    if !credits.ok {
        return json!({
            "plan": PLAN_LABEL,
            "message": format!("Command Code credits API error ({})", credits.status),
        });
    }
    if !subs.ok {
        return json!({
            "plan": PLAN_LABEL,
            "message": format!("Command Code subscriptions API error ({})", subs.status),
        });
    }

    let raw_plan_id = at(subs.json, &["data", "planId"])
        .cloned()
        .unwrap_or(Value::Null);
    let plan_id = normalize_plan_id(Some(&raw_plan_id));
    let plan = match plan_id.as_deref().and_then(|id| lookup(&PLAN_NAMES, id)) {
        Some(name) => json!(name),
        None => {
            if js_truthy(&raw_plan_id) {
                raw_plan_id.clone()
            } else {
                json!(PLAN_LABEL)
            }
        }
    };
    let cap = plan_id.as_deref().and_then(cap_of).unwrap_or(0.0);

    let c = at(credits.json, &["credits"]).filter(|v| js_truthy(v));
    let remaining = to_finite_number(c.and_then(|o| o.get("monthlyCredits")), 0.0)
        + to_finite_number(c.and_then(|o| o.get("purchasedCredits")), 0.0)
        + to_finite_number(c.and_then(|o| o.get("freeCredits")), 0.0);
    let used = if cap > 0.0 {
        (cap - remaining).max(0.0)
    } else {
        0.0
    };
    let total = if cap > 0.0 { cap } else { remaining };

    let mut credit_row = Map::new();
    credit_row.insert("name".into(), json!("Monthly"));
    credit_row.insert("used".into(), number_value(used));
    credit_row.insert("total".into(), number_value(total));
    credit_row.insert(
        "percentage".into(),
        number_value(if cap > 0.0 {
            js_round((used / cap) * 100.0)
        } else {
            0.0
        }),
    );
    credit_row.insert(
        "colorPercentage".into(),
        number_value(if cap > 0.0 {
            js_round((remaining / cap) * 100.0)
        } else {
            100.0
        }),
    );
    credit_row.insert("percentageIsUsed".into(), json!(true));
    credit_row.insert("remaining".into(), number_value(remaining));
    credit_row.insert("unlimited".into(), json!(cap <= 0.0));
    credit_row.insert(
        "resetAt".into(),
        reset_at_value(at(subs.json, &["data", "currentPeriodEnd"])),
    );

    let mut quotas = Map::new();
    quotas.insert("Credits".into(), Value::Object(credit_row));

    if let Some(five_hour) = window_quota(at(credits.json, &["windowLimits", "fiveHour"])) {
        quotas.insert("Session (5h)".into(), with_name(five_hour, "5-hour limit"));
    }
    if let Some(weekly) = window_quota(at(credits.json, &["windowLimits", "weekly"])) {
        quotas.insert("Weekly".into(), with_name(weekly, "Weekly limit"));
    }

    let mut out = Map::new();
    out.insert("plan".into(), plan);
    out.insert("quotas".into(), Value::Object(quotas));
    Value::Object(out)
}

/// `{ ...row, name }` — the spread keeps the row's key order and appends `name`.
fn with_name(row: Value, name: &str) -> Value {
    let Value::Object(mut map) = row else {
        return row;
    };
    map.insert("name".into(), json!(name));
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_table_then_lowercase_then_null() {
        assert_eq!(
            normalize_plan_id(Some(&json!("  GO "))).as_deref(),
            Some("individual-go")
        );
        assert_eq!(
            normalize_plan_id(Some(&json!("teams-pro"))).as_deref(),
            Some("teams-pro")
        );
        assert_eq!(
            normalize_plan_id(Some(&json!("unknown"))).as_deref(),
            Some("unknown")
        );
        assert_eq!(normalize_plan_id(Some(&json!("   "))), None);
        assert_eq!(normalize_plan_id(Some(&json!(""))), None);
        assert_eq!(normalize_plan_id(Some(&json!(5))), None);
        assert_eq!(normalize_plan_id(None), None);
        // `Object.prototype` keys reach a non-string in JS, but every downstream
        // read still falls through identically.
        assert_eq!(
            normalize_plan_id(Some(&json!("constructor"))).as_deref(),
            Some("constructor")
        );
    }

    #[test]
    fn qs_skips_nulls_and_form_encodes() {
        assert_eq!(qs("/a", &[("limits", Some(&json!("1")))]), "/a?limits=1");
        assert_eq!(qs("/a", &[("orgId", None)]), "/a");
        assert_eq!(qs("/a", &[]), "/a");
        assert_eq!(qs("/a", &[("q", Some(&json!("a b&c")))]), "/a?q=a+b%26c");
        // `0` and `""` survive the `!= null` filter.
        assert_eq!(qs("/a", &[("n", Some(&json!(0)))]), "/a?n=0");
        assert_eq!(qs("/a", &[("e", Some(&json!("")))]), "/a?e=");
    }

    #[test]
    fn window_quota_needs_a_positive_side() {
        assert!(window_quota(None).is_none());
        assert!(window_quota(Some(&json!(0))).is_none());
        let row = window_quota(Some(&json!({"used": 50, "cap": 200}))).unwrap();
        assert_eq!(row["percentage"], json!(25));
        assert_eq!(row["colorPercentage"], json!(75));
        assert_eq!(row["remaining"], json!(150));
        assert_eq!(row["emptyMessage"], Value::Null);
        // Only `used` present: no percentage, and a burn (not an empty window).
        let used_only = window_quota(Some(&json!({"used": 4}))).unwrap();
        assert_eq!(used_only["percentage"], json!(0));
        assert_eq!(used_only["colorPercentage"], json!(100));
        assert_eq!(used_only["emptyMessage"], Value::Null);
        // A falsy reset keeps the message; a real one clears it.
        assert_eq!(
            window_quota(Some(&json!({"used": 0, "cap": 5, "resetAt": 0}))).unwrap()
                ["emptyMessage"],
            json!("No usage in this window")
        );
        assert_eq!(
            window_quota(Some(&json!({"used": 0, "cap": 5, "resetAt": 1700000000}))).unwrap()
                ["emptyMessage"],
            Value::Null
        );
        // Over-use clamps the remainder but leaves the percentage negative-free.
        assert_eq!(
            window_quota(Some(&json!({"used": 30, "cap": 10}))).unwrap()["remaining"],
            json!(0)
        );
    }

    #[test]
    fn envelope_assembles_credits_and_windows() {
        let credits = json!({
            "credits": {"monthlyCredits": 4, "purchasedCredits": 2, "freeCredits": 1},
            "windowLimits": {
                "fiveHour": {"used": 1, "cap": 4, "resetAt": 1700000000},
                "weekly": {"used": 0, "cap": 10}
            }
        });
        let subs = json!({"data": {"planId": "go", "currentPeriodEnd": 1800000000000i64}});
        let out = commandcode_usage_envelope(
            Some("k"),
            Fetched {
                ok: true,
                status: 200,
                json: Some(&json!({"org": {"id": "o"}})),
            },
            Fetched {
                ok: true,
                status: 200,
                json: Some(&credits),
            },
            Fetched {
                ok: true,
                status: 200,
                json: Some(&subs),
            },
        );
        assert_eq!(out["plan"], json!("Go"));
        assert_eq!(out["quotas"]["Credits"]["remaining"], json!(7));
        assert_eq!(out["quotas"]["Credits"]["total"], json!(10));
        assert_eq!(out["quotas"]["Credits"]["used"], json!(3));
        assert_eq!(out["quotas"]["Credits"]["percentage"], json!(30));
        assert_eq!(
            out["quotas"]["Credits"]["resetAt"],
            json!("2027-01-15T08:00:00.000Z")
        );
        assert_eq!(out["quotas"]["Session (5h)"]["name"], json!("5-hour limit"));
        assert_eq!(out["quotas"]["Weekly"]["name"], json!("Weekly limit"));
        // Key order must match `JSON.stringify` of the source.
        let keys: Vec<&str> = out["quotas"]["Session (5h)"]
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
                "percentage",
                "colorPercentage",
                "percentageIsUsed",
                "remaining",
                "unlimited",
                "resetAt",
                "emptyMessage",
                "name"
            ]
        );
    }

    #[test]
    fn envelope_auth_and_error_branches() {
        let auth = json!({"plan": "Command Code", "message": "Command Code authentication failed. Check the API key."});
        fn ok(json: &Value) -> Fetched<'_> {
            Fetched {
                ok: true,
                status: 200,
                json: Some(json),
            }
        }
        let empty = json!({});
        assert_eq!(
            commandcode_usage_envelope(
                Some("k"),
                Fetched {
                    ok: false,
                    status: 403,
                    json: None
                },
                ok(&empty),
                ok(&empty)
            ),
            auth
        );
        assert_eq!(
            commandcode_usage_envelope(
                Some("k"),
                ok(&empty),
                Fetched {
                    ok: false,
                    status: 401,
                    json: None
                },
                ok(&empty)
            ),
            auth
        );
        assert_eq!(
            commandcode_usage_envelope(
                Some("k"),
                ok(&empty),
                ok(&empty),
                Fetched {
                    ok: false,
                    status: 500,
                    json: None
                }
            ),
            json!({"plan": "Command Code", "message": "Command Code subscriptions API error (500)"})
        );
        assert_eq!(
            commandcode_usage_envelope(None, ok(&empty), ok(&empty), ok(&empty))["message"],
            json!("Command Code API key not available. Add a key to view usage.")
        );
        // No plan id at all → the generic label and `cap 0` unlimited credits.
        let out = commandcode_usage_envelope(Some("k"), ok(&empty), ok(&empty), ok(&empty));
        assert_eq!(out["plan"], json!("Command Code"));
        assert_eq!(out["quotas"]["Credits"]["unlimited"], json!(true));
        assert_eq!(out["quotas"]["Credits"]["total"], json!(0));
    }
}
