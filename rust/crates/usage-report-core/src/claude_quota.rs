//! Port of the pure helpers in `open-sse/services/usage/claude.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseClaudeResetGrants(block)` | [`parse_reset_grants`] |
//! | `hasUtilization` + `createQuotaObject` + window loop | [`oauth_quotas`] |
//!
//! **Not ported:** `getClaudeUsage`, `fetchClaudeUsageRaw`,
//! `getClaudeUsageLegacy`, `consumeClaudeResetGrant` — `proxyAwareFetch`, the
//! per-token cache and the 429 cooldown maps.
//!
//! # Fidelity
//!
//! - `parseResetGrants` returns `None` unless `eligible` is truthy **and**
//!   `grants` is an array; a non-array `grants` is the source's `null`.
//! - `availableCount` adds `Number(resets_left)` over the grants that pass
//!   `Number(g.resets_left) > 0`, so a non-numeric value is filtered out of the
//!   sum while still appearing in `grants` with a coerced `resetsLeft` of 0.
//! - `next` prefers the grant whose `id` matches `next_grant_id`, else the
//!   first usable grant, else `null`; the `|| null` / `|| []` fallbacks keep
//!   the keys present with `null` / `[]`.
//! - `oauthQuotas` iterates `data` in insertion order (serde_json's
//!   `preserve_order` keeps the source's key order), writes `session (5h)` and
//!   `weekly (7d)` first, then every `seven_day_*` key, then `limits[]`
//!   `weekly_scoped` rows. Re-assigning an existing key keeps its original
//!   position, as JS does.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::reset_at_value;

/// `parseClaudeResetGrants(block)`.
pub fn parse_reset_grants(block: Option<&Value>) -> Option<Value> {
    let block = block.filter(|v| v.is_object())?;
    if !js_truthy(block.get("eligible").unwrap_or(&Value::Null)) {
        return None;
    }
    let all_grants = block.get("grants")?.as_array()?;

    let usable: Vec<&Value> = all_grants
        .iter()
        .filter(|g| {
            js_truthy(g.get("id").unwrap_or(&Value::Null))
                && !(g.get("paused") == Some(&Value::Bool(true)))
                && js_to_number(g.get("resets_left").unwrap_or(&Value::Null)) > 0.0
        })
        .collect();

    let next = {
        let wanted = block.get("next_grant_id");
        let by_id =
            wanted.and_then(|wanted| usable.iter().find(|g| g.get("id") == Some(wanted)).copied());
        by_id.or_else(|| usable.first().copied())
    };

    let available_count: f64 = usable.iter().fold(0.0, |sum, g| {
        sum + js_to_number(g.get("resets_left").unwrap_or(&Value::Null))
    });

    let grants: Vec<Value> = all_grants
        .iter()
        .filter(|g| js_truthy(g.get("id").unwrap_or(&Value::Null)))
        .map(|g| {
            let mut row = Map::new();
            row.insert("id".into(), g.get("id").cloned().unwrap_or(Value::Null));
            row.insert("label".into(), json!(or_string(g.get("label"))));
            row.insert(
                "resetsLeft".into(),
                number_value(or_zero(g.get("resets_left"))),
            );
            row.insert(
                "resetsTotal".into(),
                number_value(or_zero(g.get("resets_total"))),
            );
            row.insert("startsAt".into(), or_null(g.get("starts_at")));
            row.insert("endsAt".into(), or_null(g.get("ends_at")));
            row.insert(
                "clears".into(),
                g.get("clears")
                    .filter(|v| v.is_array())
                    .cloned()
                    .unwrap_or_else(|| json!([])),
            );
            row.insert(
                "paused".into(),
                json!(g.get("paused") == Some(&Value::Bool(true))),
            );
            row.insert(
                "usableNow".into(),
                json!(g.get("usable_now") == Some(&Value::Bool(true))),
            );
            row.insert(
                "useRequiresLimit".into(),
                json!(g.get("use_requires_limit") != Some(&Value::Bool(false))),
            );
            Value::Object(row)
        })
        .collect();

    let mut out = Map::new();
    out.insert("availableCount".into(), number_value(available_count));
    out.insert(
        "nextGrantId".into(),
        or_null(next.and_then(|g| g.get("id"))),
    );
    out.insert(
        "expiresAt".into(),
        or_null(next.and_then(|g| g.get("ends_at"))),
    );
    out.insert(
        "clears".into(),
        next.and_then(|g| g.get("clears"))
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!([])),
    );
    out.insert("cooldownUntil".into(), or_null(block.get("cooldown_until")));
    out.insert(
        "weeklyResetsAt".into(),
        or_null(block.get("weekly_resets_at")),
    );
    out.insert("grants".into(), Value::Array(grants));
    Some(Value::Object(out))
}

/// The `OAuth usage` body → quota rows. `data` is the parsed endpoint body.
pub fn oauth_quotas(data: Option<&Value>) -> Map<String, Value> {
    let Some(data) = data.filter(|v| v.is_object()) else {
        return Map::new();
    };
    let mut quotas = Map::new();

    if has_utilization(data.get("five_hour")) {
        quotas.insert(
            "session (5h)".into(),
            create_quota_object(data.get("five_hour").unwrap()),
        );
    }
    if has_utilization(data.get("seven_day")) {
        quotas.insert(
            "weekly (7d)".into(),
            create_quota_object(data.get("seven_day").unwrap()),
        );
    }
    for (key, value) in data.as_object().unwrap() {
        if key.starts_with("seven_day_") && key != "seven_day" && has_utilization(Some(value)) {
            let model = &key["seven_day_".len()..];
            quotas.insert(format!("weekly {model} (7d)"), create_quota_object(value));
        }
    }

    if let Some(limits) = data.get("limits").and_then(Value::as_array) {
        for limit in limits {
            if limit.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
                continue;
            }
            let model_name = limit
                .get("scope")
                .and_then(|s| s.get("model"))
                .and_then(|m| m.get("display_name"))
                .map(js_string)
                .unwrap_or_default()
                .trim()
                .to_lowercase();
            let percent = limit.get("percent");
            if model_name.is_empty() || percent.and_then(Value::as_f64).is_none() {
                continue;
            }
            let clamped = percent
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                .clamp(0.0, 100.0);
            quotas.insert(
                format!("weekly {model_name} (7d)"),
                create_quota_object(&json!({
                    "utilization": clamped,
                    "resets_at": limit.get("resets_at").cloned().unwrap_or(Value::Null),
                })),
            );
        }
    }

    quotas
}

fn has_utilization(window: Option<&Value>) -> bool {
    window.is_some_and(|w| w.is_object() && w.get("utilization").and_then(Value::as_f64).is_some())
}

fn create_quota_object(window: &Value) -> Value {
    let used = window
        .get("utilization")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let remaining = (100.0 - used).max(0.0);
    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(100));
    out.insert("remaining".into(), number_value(remaining));
    out.insert("remainingPercentage".into(), number_value(remaining));
    out.insert("resetAt".into(), reset_at_value(window.get("resets_at")));
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `x || ""` — every falsy value collapses to an empty string.
fn or_string(value: Option<&Value>) -> String {
    match value.filter(|v| js_truthy(v)) {
        Some(value) => js_string(value),
        None => String::new(),
    }
}

/// `x || null`.
fn or_null(value: Option<&Value>) -> Value {
    value
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `Number(x) || 0`.
fn or_zero(value: Option<&Value>) -> f64 {
    let number = js_to_number(value.unwrap_or(&Value::Null));
    if number == 0.0 || number.is_nan() {
        0.0
    } else {
        number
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

fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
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

pub(crate) fn number_value(value: f64) -> Value {
    if !value.is_finite() {
        return Value::Null;
    }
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
    fn grants_need_eligible_and_an_array() {
        assert_eq!(parse_reset_grants(None), None);
        assert_eq!(parse_reset_grants(Some(&json!({}))), None);
        assert_eq!(parse_reset_grants(Some(&json!({"eligible": true}))), None);
        assert_eq!(
            parse_reset_grants(Some(&json!({"eligible": false, "grants": []}))),
            None
        );
        // `grants` non-array is `null` in the source, not an empty list.
        assert_eq!(
            parse_reset_grants(Some(&json!({"eligible": true, "grants": {}}))),
            None
        );
    }

    #[test]
    fn next_prefers_the_requested_grant() {
        let parsed = parse_reset_grants(Some(&json!({
            "eligible": true,
            "next_grant_id": "b",
            "grants": [
                {"id": "a", "resets_left": 2},
                {"id": "b", "resets_left": 1, "ends_at": "2026-12-01T00:00:00Z"},
                {"id": "c", "resets_left": 0},
            ],
        })))
        .unwrap();
        assert_eq!(parsed["nextGrantId"], json!("b"));
        assert_eq!(parsed["expiresAt"], json!("2026-12-01T00:00:00Z"));
        // Only `a` and `b` are usable; `c` has none left.
        assert_eq!(parsed["availableCount"], json!(3));
        assert_eq!(parsed["grants"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn a_non_numeric_resets_left_drops_out_of_the_usable_set() {
        let parsed = parse_reset_grants(Some(&json!({
            "eligible": true,
            "grants": [{"id": "a", "resets_left": "abc"}],
        })))
        .unwrap();
        // `Number("abc") > 0` is false, so the grant is filtered out of the
        // sum *and* out of the `next` pick, while staying in `grants` with a
        // coerced `resetsLeft` of 0.
        assert_eq!(parsed["availableCount"], json!(0));
        assert_eq!(parsed["nextGrantId"], json!(null));
        assert_eq!(parsed["grants"][0]["resetsLeft"], json!(0));
        // A numeric string still counts.
        let numeric = parse_reset_grants(Some(&json!({
            "eligible": true,
            "grants": [{"id": "a", "resets_left": "3"}],
        })))
        .unwrap();
        assert_eq!(numeric["availableCount"], json!(3));
        assert_eq!(numeric["grants"][0]["resetsLeft"], json!(3));
    }

    #[test]
    fn quota_rows_follow_the_source_windows() {
        let quotas = oauth_quotas(Some(&json!({
            "five_hour": {"utilization": 87, "resets_at": "2026-01-01T00:00:00Z"},
            "seven_day": {"utilization": 10},
            "seven_day_opus": {"utilization": 40},
            "seven_day_": {"utilization": 5},
            "limits": [
                {"kind": "weekly_scoped", "percent": 150,
                 "scope": {"model": {"display_name": "  Fable "}}},
                {"kind": "other", "percent": 3}
            ],
        })));
        assert_eq!(quotas["session (5h)"]["used"], json!(87));
        assert_eq!(quotas["session (5h)"]["remaining"], json!(13));
        assert_eq!(
            quotas["session (5h)"]["resetAt"],
            json!("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(quotas["weekly opus (7d)"]["used"], json!(40));
        // The bare `seven_day_` prefix yields an empty model name, which the
        // source happily renders as `weekly  (7d)`.
        assert_eq!(quotas["weekly  (7d)"]["used"], json!(5));
        // `percent` above 100 clamps to 100, so remaining is 0.
        assert_eq!(quotas["weekly fable (7d)"]["used"], json!(100));
        assert_eq!(quotas["weekly fable (7d)"]["remaining"], json!(0));
        // A non-numeric percent is rejected rather than clamped to 0.
        assert!(!quotas.contains_key("weekly null (7d)"));
        assert_eq!(quotas.len(), 5);
    }
}
