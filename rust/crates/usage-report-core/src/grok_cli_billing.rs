//! Port of `open-sse/services/usage/grok-cli.js`'s pure billing shaping:
//! `parseGrokCliBilling` and the four helpers it depends on, plus
//! `planFromAccessToken`.
//!
//! | JS | Rust |
//! |---|---|
//! | `unwrapVal(value, fallback = 0)` | [`unwrap_val`] |
//! | `makeQuota({used, total, resetAt, unlimited})` | [`make_quota`] |
//! | `subscriptionTier(user, config)` | [`subscription_tier`] |
//! | `resolvePlan(user, config)` | [`resolve_plan`] |
//! | `parseGrokCliBilling(billing, user = null)` | [`parse_grok_cli_billing`] |
//! | `planFromAccessToken(accessToken)` | [`plan_from_access_token`] |
//!
//! **Not ported:** `getGrokCliUsage`, `fetchGrokCliCreditsConfig`,
//! `buildGrokCliHeaders`, `quotasFromGrpcCredits` — transport and headers.
//!
//! # Fidelity
//!
//! - `unwrapVal` reads `{ val }` only when the value is a non-array object that
//!   **has** a `val` key; every path goes through `toFiniteNumber`, so `"abc"`
//!   and `{}` are the fallback, not `NaN`.
//! - `makeQuota` writes `resetAt` **verbatim** (it does not call
//!   `parseResetTime`), so a number stays a number; `resetAt: ""` becomes
//!   `null` through the `||` guard. A `total <= 0` yields the `unlimited` shape
//!   whose `remainingPercentage` is 100 only when `unlimited` is requested.
//! - `resolvePlan`'s title-casing is `replace(/[_-]+/g, " ")` then
//!   `replace(/\b\w/g, upper)`: `"a-b_c"` → `"A B C"`, and a lowercase tier keeps
//!   the rest of its letters (`"supergrok"` → `"Supergrok"`).
//! - `subscriptionTier` returns `""` for a non-string tier, so `resolvePlan`
//!   then falls through to its hard-coded defaults.
//! - `planFromAccessToken` reads JWT segment 2 with `base64url` and maps
//!   `tier` 0..6; anything else (including a `NaN` tier or a string `"1"`, which
//!   is not an own property of that numeric map) is `""`.

use serde_json::{json, Map, Value};

use crate::reset_at_value;

/// `toFiniteNumber` from `usage/shared.js`, reused rather than re-written.
fn to_finite(value: Option<&Value>, fallback: f64) -> f64 {
    usage_models_core::to_finite_number(value, fallback)
}

/// `unwrapVal(value, fallback = 0)`.
pub fn unwrap_val(value: Option<&Value>, fallback: f64) -> f64 {
    let Some(value) = value else {
        return fallback;
    };
    if value.is_null() {
        return fallback;
    }
    if let Value::Object(map) = value {
        if let Some(inner) = map.get("val") {
            return to_finite(Some(inner), fallback);
        }
    }
    to_finite(Some(value), fallback)
}

/// `makeQuota({ used, total, resetAt, unlimited = false })`.
///
/// `help` keeps the caller's `undefined` distinct from a supplied value for the
/// `used`/`total`/`unlimited` fields.
pub fn make_quota(
    used: Option<&Value>,
    total: Option<&Value>,
    reset_at: Option<&Value>,
    unlimited: bool,
) -> Value {
    let safe_total = to_finite(total, 0.0).max(0.0);
    let safe_used = to_finite(used, 0.0).max(0.0);

    let mut out = Map::new();
    if unlimited || safe_total == 0.0 {
        out.insert("used".into(), number_value(safe_used));
        out.insert("total".into(), json!(0));
        out.insert(
            "remainingPercentage".into(),
            json!(if unlimited { 100 } else { 0 }),
        );
        out.insert("resetAt".into(), reset_at_verbatim(reset_at));
        out.insert("unlimited".into(), json!(true));
        return Value::Object(out);
    }
    let remaining = (safe_total - safe_used).max(0.0);
    let remaining_percentage = (remaining / safe_total) * 100.0;
    out.insert("used".into(), number_value(safe_used));
    out.insert("total".into(), number_value(safe_total));
    out.insert(
        "remainingPercentage".into(),
        number_value(remaining_percentage),
    );
    out.insert("resetAt".into(), reset_at_verbatim(reset_at));
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `subscriptionTier(user, config)` — the first non-null tier, trimmed; a
/// non-string becomes `""`.
pub fn subscription_tier(user: Option<&Value>, config: Option<&Value>) -> String {
    // `a ?? b ?? c ?? d ?? e` — nullish only, so `""` and `0` are kept.
    let candidates = [
        user.and_then(|u| u.get("subscriptionTier")),
        user.and_then(|u| u.get("subscription_tier")),
        user.and_then(|u| u.get("subscription"))
            .and_then(|s| s.get("tier")),
        config.and_then(|c| c.get("subscriptionTier")),
        config.and_then(|c| c.get("subscription_tier")),
    ];
    let raw = candidates
        .into_iter()
        .flatten()
        .find(|value| !value.is_null());
    match raw {
        Some(Value::String(tier)) => trim(tier).to_string(),
        _ => String::new(),
    }
}

/// `resolvePlan(user, config)`.
pub fn resolve_plan(user: Option<&Value>, config: Option<&Value>) -> String {
    let tier = subscription_tier(user, config);
    if !tier.is_empty() {
        return title_case(&tier.replace(['-', '_'], " "));
    }
    if user.and_then(|u| u.get("hasGrokCodeAccess")) == Some(&Value::Bool(true)) {
        return "Grok Code".to_string();
    }
    // `config?.isUnifiedBillingUser === true` and the terminal fallback are the
    // same label, so the check is only observable through neither branch.
    "Grok Build".to_string()
}

/// `tier.replace(/[_-]+/g, " ").replace(/\b\w/g, c => c.toUpperCase())`.
///
/// `\b\w` on JS strings is ASCII-only in practice for these tier ids; the
/// upper-casing of a single code point is what makes `"supergrok"` stay
/// `"Supergrok"`.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at_word_start = true;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            if at_word_start {
                out.extend(ch.to_uppercase());
            } else {
                out.push(ch);
            }
            at_word_start = false;
        } else {
            out.push(ch);
            at_word_start = true;
        }
    }
    out
}

fn trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// The tier labels `planFromAccessToken` maps.
const TIER_LABELS: [&str; 7] = [
    "Free",
    "SuperGrok",
    "X Basic",
    "X Premium",
    "X Premium Plus",
    "SuperGrok Heavy",
    "SuperGrok Lite",
];

/// `planFromAccessToken(accessToken)` — the JWT `tier` as a label, or `""`.
pub fn plan_from_access_token(access_token: Option<&Value>) -> String {
    let Some(Value::String(token)) = access_token else {
        return String::new();
    };
    let Some(segment) = token.split('.').nth(1) else {
        return String::new();
    };
    let bytes = base64url_decode(segment);
    let Ok(text) = String::from_utf8(bytes) else {
        return String::new();
    };
    let Ok(payload) = serde_json::from_str::<Value>(&text) else {
        return String::new();
    };
    // `{0:"Free",...}[payload.tier] || ""` — JS object keys are strings, so a
    // string `"1"` reaches the same property as the number `1`. A fraction
    // (`1.5`) or an out-of-range value is not an own key.
    let tier = match payload.get("tier") {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(raw)) => raw.parse::<f64>().ok(),
        _ => None,
    };
    match tier {
        Some(value) if value.fract() == 0.0 && (0.0..=6.0).contains(&value) => {
            TIER_LABELS[value as usize].to_string()
        }
        _ => String::new(),
    }
}

/// `Buffer.from(s, "base64url")` — lenient, reusing the shared Node-faithful
/// decoder (the URL-safe alphabet already maps to the same sextets).
fn base64url_decode(segment: &str) -> Vec<u8> {
    utils_core::base64_node::decode(segment)
}

/// `parseGrokCliBilling(billing, user = null)`.
pub fn parse_grok_cli_billing(billing: Option<&Value>, user: Option<&Value>) -> Value {
    // `billing && typeof billing === "object" ? billing : {}` — an array is an
    // object in JS, so `rawConfig` keeps it.
    let root_empty = Map::new();
    let root_value: Option<&Value> = match billing {
        Some(value @ Value::Object(_)) | Some(value @ Value::Array(_)) => Some(value),
        _ => None,
    };
    let root: &Map<String, Value> = match root_value {
        Some(Value::Object(map)) => map,
        _ => &root_empty,
    };
    let config: &Map<String, Value> = match root.get("config") {
        Some(Value::Object(map)) => map,
        _ => root,
    };
    let raw_config: Value = match root.get("config") {
        Some(Value::Object(_)) => Value::Object(config.clone()),
        _ => root_value
            .cloned()
            .unwrap_or_else(|| Value::Object(Map::new())),
    };

    let period_end = pick_period_end(config, root);

    // `a ?? b` chains: the first non-nullish value across config then root.
    let field = |names: &[&str]| -> Option<&Value> {
        names
            .iter()
            .find_map(|name| config.get(*name).filter(|v| !v.is_null()))
            .or_else(|| {
                names
                    .iter()
                    .find_map(|name| root.get(*name).filter(|v| !v.is_null()))
            })
    };

    let tier = subscription_tier(user, Some(&Value::Object(config.clone())));
    let subscription_access = !tier.is_empty() && !matches_ci(&tier, &["free", "none", "null"]);

    let mut quotas = Map::new();

    let monthly_limit = unwrap_val(field(&["monthlyLimit", "monthly_limit"]), f64::NAN);
    if monthly_limit.is_finite() && monthly_limit > 0.0 {
        let included = unwrap_val(field(&["includedUsed", "included_used"]), f64::NAN);
        let total_used = unwrap_val(field(&["totalUsed", "total_used"]), f64::NAN);
        let used = if included.is_finite() {
            included
        } else if total_used.is_finite() {
            total_used
        } else {
            0.0
        };
        let used_value = number_value(used);
        let total_value = number_value(monthly_limit);
        quotas.insert(
            "Monthly included".into(),
            make_quota(
                Some(&used_value),
                Some(&total_value),
                period_end.as_ref(),
                false,
            ),
        );
    }

    let on_demand_cap = unwrap_val(field(&["onDemandCap"]), f64::NAN);
    let on_demand_used = unwrap_val(field(&["onDemandUsed"]), f64::NAN);
    if on_demand_cap.is_finite() && on_demand_cap > 0.0 {
        let used = if on_demand_used.is_finite() {
            on_demand_used.max(0.0)
        } else {
            0.0
        };
        let used_value = number_value(used);
        let cap_value = number_value(on_demand_cap);
        quotas.insert(
            "On-demand".into(),
            make_quota(
                Some(&used_value),
                Some(&cap_value),
                period_end.as_ref(),
                false,
            ),
        );
    } else if !subscription_access
        && on_demand_cap.is_finite()
        && on_demand_cap == 0.0
        && on_demand_used.is_finite()
    {
        // Cap 0 is the exhausted free/promo state -> a synthetic 1/1 row.
        let mut depleted = Map::new();
        depleted.insert("used".into(), json!(1));
        depleted.insert("total".into(), json!(1));
        depleted.insert("remainingPercentage".into(), json!(0));
        depleted.insert("resetAt".into(), period_end.clone().unwrap_or(Value::Null));
        depleted.insert("unlimited".into(), json!(false));
        quotas.insert("On-demand".into(), Value::Object(depleted));
    }

    let prepaid = unwrap_val(field(&["prepaidBalance"]), f64::NAN);
    if prepaid.is_finite() && prepaid > 0.0 {
        let mut row = Map::new();
        row.insert("used".into(), json!(0));
        row.insert("total".into(), number_value(prepaid));
        row.insert("remainingPercentage".into(), json!(100));
        row.insert("resetAt".into(), Value::Null);
        row.insert("unlimited".into(), json!(false));
        quotas.insert("Prepaid".into(), Value::Object(row));
    }

    let used_pct = unwrap_val(
        field(&["creditUsagePercent", "credit_usage_percent"]),
        f64::NAN,
    );
    if used_pct.is_finite() && used_pct >= 0.0 {
        let clamped = used_pct.clamp(0.0, 100.0);
        let used_value = number_value(clamped);
        let hundred = number_value(100.0);
        quotas.insert(
            "Weekly SuperGrok".into(),
            make_quota(
                Some(&used_value),
                Some(&hundred),
                period_end.as_ref(),
                false,
            ),
        );
    }

    // Opportunistic credit envelopes, in the source's bag order.
    let bags: Vec<&Value> = [
        root.get("credits"),
        root.get("creditBalance"),
        root.get("usage"),
        config.get("credits"),
        config.get("includedCredits"),
        config.get("subscriptionCredits"),
    ]
    .into_iter()
    .flatten()
    .filter(|bag| bag.is_object())
    .collect();

    for bag in bags {
        let total = unwrap_val(
            first_of(bag, &["total", "limit", "cap", "allocation", "amount"]),
            f64::NAN,
        );
        let used = unwrap_val(first_of(bag, &["used", "spent", "consumed"]), f64::NAN);
        let remaining = unwrap_val(first_of(bag, &["remaining", "balance", "left"]), f64::NAN);
        if total.is_finite() && total > 0.0 {
            let resolved_used = if used.is_finite() {
                used
            } else if remaining.is_finite() {
                (total - remaining).max(0.0)
            } else {
                0.0
            };
            if !quotas.contains_key("Credits") {
                // `parseResetTime(bag.resetAt || bag.resetsAt || bag.end) || periodEnd`
                let bag_reset = first_of(bag, &["resetAt", "resetsAt", "end"])
                    .filter(|v| js_truthy(v))
                    .map(|v| reset_at_value(Some(v)))
                    .filter(|v| !v.is_null());
                let reset = bag_reset
                    .or_else(|| period_end.clone())
                    .unwrap_or(Value::Null);
                let used_value = number_value(resolved_used);
                let total_value = number_value(total);
                quotas.insert(
                    "Credits".into(),
                    make_quota(Some(&used_value), Some(&total_value), Some(&reset), false),
                );
            }
        } else if remaining.is_finite() && remaining >= 0.0 && !quotas.contains_key("Credits") {
            let mut row = Map::new();
            row.insert("used".into(), json!(0));
            row.insert(
                "total".into(),
                number_value(if remaining > 0.0 { remaining } else { 1.0 }),
            );
            row.insert(
                "remainingPercentage".into(),
                json!(if remaining > 0.0 { 100 } else { 0 }),
            );
            row.insert("resetAt".into(), reset_at_value(period_end.as_ref()));
            row.insert("unlimited".into(), json!(false));
            quotas.insert("Credits".into(), Value::Object(row));
        }
    }

    // Exhausted when every finite bar is at 0% remaining.
    let exhausted = !quotas.is_empty()
        && quotas.values().all(|quota| {
            let unlimited = quota.get("unlimited") == Some(&Value::Bool(true));
            let pct = quota
                .get("remainingPercentage")
                .and_then(Value::as_f64)
                .unwrap_or(100.0);
            !unlimited && pct <= 0.0
        });

    let mut out = Map::new();
    out.insert(
        "plan".into(),
        json!(resolve_plan(user, Some(&Value::Object(config.clone())))),
    );
    out.insert("quotas".into(), Value::Object(quotas));
    out.insert("periodEnd".into(), period_end.unwrap_or(Value::Null));
    out.insert("exhausted".into(), json!(exhausted));
    out.insert("subscriptionAccess".into(), json!(subscription_access));
    out.insert("rawConfig".into(), raw_config);
    Value::Object(out)
}

/// `resetAt || null` — the value is written **verbatim**, not parsed.
fn reset_at_verbatim(value: Option<&Value>) -> Value {
    match value {
        Some(value) if js_truthy(value) => value.clone(),
        _ => Value::Null,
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

/// The `parseResetTime(...) || ... || null` chain, returning the reset value
/// that produced `periodEnd` (the source keeps `periodEnd` as the **parsed**
/// ISO string, so the raw value only matters for choosing the branch).
fn pick_period_end(config: &Map<String, Value>, root: &Map<String, Value>) -> Option<Value> {
    let candidates = [
        config.get("billingPeriodEnd"),
        config.get("billing_period_end"),
        config.get("currentPeriod").and_then(|p| p.get("end")),
        config
            .get("resetAt")
            .or_else(|| config.get("resetsAt"))
            .or_else(|| config.get("periodEnd")),
        root.get("billingPeriodEnd"),
        root.get("billing_period_end"),
        root.get("resetAt")
            .or_else(|| root.get("resetsAt"))
            .or_else(|| root.get("periodEnd")),
    ];
    // `parseResetTime(a) || parseResetTime(b) || ...` — falsy operands fall
    // through, so a `0` or `""` candidate is skipped rather than yielding null.
    for candidate in candidates.into_iter().flatten() {
        if !js_truthy(candidate) {
            continue;
        }
        let iso = reset_at_value(Some(candidate));
        if !iso.is_null() {
            return Some(iso);
        }
    }
    None
}

fn first_of<'a>(value: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names
        .iter()
        .find_map(|name| value.get(*name).filter(|v| !v.is_null()))
}

fn matches_ci(text: &str, needles: &[&str]) -> bool {
    let lowered = text.to_lowercase();
    needles.iter().any(|needle| lowered == *needle)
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

    // Expected values came from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn unwrap_reads_val_objects_and_falls_back() {
        assert_eq!(unwrap_val(None, 0.0), 0.0);
        assert_eq!(unwrap_val(Some(&json!({"val": 9})), 0.0), 9.0);
        assert_eq!(unwrap_val(Some(&json!({"val": "8"})), 0.0), 8.0);
        assert_eq!(unwrap_val(Some(&json!({"val": -3})), 0.0), -3.0);
        // A missing `val` key falls through to the object itself, which
        // `toFiniteNumber` rejects.
        assert_eq!(unwrap_val(Some(&json!({"x": 1})), 0.0), 0.0);
        assert_eq!(unwrap_val(Some(&json!([1])), 0.0), 0.0);
        assert_eq!(unwrap_val(Some(&json!("7")), 0.0), 7.0);
        assert_eq!(unwrap_val(Some(&json!("abc")), 0.0), 0.0);
        assert_eq!(unwrap_val(Some(&json!(null)), 0.0), 0.0);
        assert_eq!(unwrap_val(Some(&json!({"val": "abc"})), 42.0), 42.0);
    }

    #[test]
    fn quota_keeps_reset_at_verbatim_and_zero_totals_are_unlimited() {
        let quota = make_quota(
            Some(&json!(5)),
            Some(&json!(10)),
            Some(&json!("2026-01-15T00:00:00Z")),
            false,
        );
        assert_eq!(quota["remainingPercentage"], json!(50));
        // Not `parseResetTime`d — a string stays a string, a number a number.
        assert_eq!(quota["resetAt"], json!("2026-01-15T00:00:00Z"));
        assert_eq!(
            make_quota(
                Some(&json!(5)),
                Some(&json!(10)),
                Some(&json!(1_700_000_000)),
                false
            )["resetAt"],
            json!(1_700_000_000)
        );

        // A zero total is the "unlimited" shape; 100% only when requested.
        assert_eq!(
            make_quota(Some(&json!(0)), Some(&json!(0)), None, false)["unlimited"],
            json!(true)
        );
        assert_eq!(
            make_quota(Some(&json!(0)), Some(&json!(0)), None, false)["remainingPercentage"],
            json!(0)
        );
        assert_eq!(
            make_quota(Some(&json!(0)), Some(&json!(0)), None, true)["remainingPercentage"],
            json!(100)
        );
        // `used` is clamped: -5 → 0, 15 of 10 → 15 kept but 0% remaining.
        assert_eq!(
            make_quota(Some(&json!(-5)), Some(&json!(10)), None, false)["used"],
            json!(0)
        );
        assert_eq!(
            make_quota(Some(&json!(15)), Some(&json!(10)), None, false)["remainingPercentage"],
            json!(0)
        );
    }

    #[test]
    fn tier_prefers_the_first_non_nullish_and_titles_its_plan() {
        assert_eq!(
            subscription_tier(Some(&json!({"subscriptionTier": "pro"})), None),
            "pro"
        );
        assert_eq!(
            subscription_tier(Some(&json!({"subscription_tier": " pro "})), None),
            "pro"
        );
        assert_eq!(
            subscription_tier(Some(&json!({"subscription": {"tier": "x"}})), None),
            "x"
        );
        assert_eq!(
            subscription_tier(None, Some(&json!({"subscriptionTier": "cfg"}))),
            "cfg"
        );
        // A non-string tier is "".
        assert_eq!(
            subscription_tier(Some(&json!({"subscriptionTier": 5})), None),
            ""
        );
        // `??` skips null but keeps "".
        assert_eq!(
            subscription_tier(
                Some(&json!({"subscriptionTier": null, "subscription_tier": "fb"})),
                None
            ),
            "fb"
        );
        assert_eq!(
            subscription_tier(Some(&json!({"subscriptionTier": ""})), None),
            ""
        );

        assert_eq!(
            resolve_plan(Some(&json!({"subscriptionTier": "super_grok"})), None),
            "Super Grok"
        );
        assert_eq!(
            resolve_plan(Some(&json!({"subscriptionTier": "a-b_c"})), None),
            "A B C"
        );
        // Only the first letter of each word is uppercased.
        assert_eq!(
            resolve_plan(Some(&json!({"subscriptionTier": "supergrok"})), None),
            "Supergrok"
        );
        assert_eq!(
            resolve_plan(Some(&json!({"hasGrokCodeAccess": true})), None),
            "Grok Code"
        );
        assert_eq!(resolve_plan(None, None), "Grok Build");
        assert_eq!(
            resolve_plan(Some(&json!({"hasGrokCodeAccess": "true"})), None),
            "Grok Build"
        );
    }

    #[test]
    fn the_access_token_tier_is_a_string_keyed_lookup() {
        let token = |payload: &str| {
            // Minimal URL-safe base64 (the alphabet the JWT decoder accepts).
            const ALPHABET: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut encoded = String::new();
            for chunk in payload.as_bytes().chunks(3) {
                let b = [
                    chunk[0],
                    chunk.get(1).copied().unwrap_or(0),
                    chunk.get(2).copied().unwrap_or(0),
                ];
                let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
                encoded.push(ALPHABET[(n >> 18) as usize & 63] as char);
                encoded.push(ALPHABET[(n >> 12) as usize & 63] as char);
                if chunk.len() > 1 {
                    encoded.push(ALPHABET[(n >> 6) as usize & 63] as char);
                }
                if chunk.len() > 2 {
                    encoded.push(ALPHABET[n as usize & 63] as char);
                }
            }
            json!(format!("h.{encoded}.s"))
        };
        assert_eq!(plan_from_access_token(Some(&token("{\"tier\":0}"))), "Free");
        assert_eq!(
            plan_from_access_token(Some(&token("{\"tier\":1}"))),
            "SuperGrok"
        );
        assert_eq!(
            plan_from_access_token(Some(&token("{\"tier\":5}"))),
            "SuperGrok Heavy"
        );
        assert_eq!(
            plan_from_access_token(Some(&token("{\"tier\":6}"))),
            "SuperGrok Lite"
        );
        // JS object keys are strings, so `"1"` reaches the same entry as `1`.
        assert_eq!(
            plan_from_access_token(Some(&token("{\"tier\":\"1\"}"))),
            "SuperGrok"
        );
        assert_eq!(plan_from_access_token(Some(&token("{\"tier\":7}"))), "");
        assert_eq!(plan_from_access_token(Some(&token("{\"tier\":1.5}"))), "");
        assert_eq!(plan_from_access_token(Some(&token("{}"))), "");
        assert_eq!(plan_from_access_token(Some(&json!("notajwt"))), "");
        assert_eq!(plan_from_access_token(None), "");
    }

    #[test]
    fn billing_builds_the_source_row_set() {
        let parsed = parse_grok_cli_billing(
            Some(&json!({
                "monthlyLimit": 100, "includedUsed": 10,
                "onDemandCap": 50, "onDemandUsed": 5,
                "prepaidBalance": 12.5,
                "creditUsagePercent": 42
            })),
            None,
        );
        assert_eq!(parsed["plan"], json!("Grok Build"));
        assert_eq!(parsed["quotas"]["Monthly included"]["used"], json!(10));
        assert_eq!(parsed["quotas"]["On-demand"]["used"], json!(5));
        assert_eq!(parsed["quotas"]["Prepaid"]["total"], json!(12.5));
        assert_eq!(parsed["quotas"]["Weekly SuperGrok"]["used"], json!(42));
        assert_eq!(parsed["exhausted"], json!(false));
    }

    #[test]
    fn an_exhausted_free_promo_gets_a_synthetic_depleted_row() {
        let parsed =
            parse_grok_cli_billing(Some(&json!({"onDemandCap": 0, "onDemandUsed": 0})), None);
        assert_eq!(parsed["quotas"]["On-demand"]["used"], json!(1));
        assert_eq!(parsed["quotas"]["On-demand"]["total"], json!(1));
        assert_eq!(
            parsed["quotas"]["On-demand"]["remainingPercentage"],
            json!(0)
        );
        assert_eq!(parsed["exhausted"], json!(true));

        // The same cap is *not* synthesised for a subscription account.
        let subscribed = parse_grok_cli_billing(
            Some(&json!({"onDemandCap": 0, "onDemandUsed": 0})),
            Some(&json!({"subscriptionTier": "supergrok"})),
        );
        assert!(subscribed["quotas"].get("On-demand").is_none());
        assert_eq!(subscribed["subscriptionAccess"], json!(true));
    }

    #[test]
    fn a_non_object_billing_is_an_empty_root() {
        for billing in [json!(null), json!(5), json!("x")] {
            let parsed = parse_grok_cli_billing(Some(&billing), None);
            assert_eq!(parsed["rawConfig"], json!({}), "{billing}");
            assert_eq!(parsed["periodEnd"], json!(null));
        }
        // An array is an object in JS, so it survives into `rawConfig`.
        assert_eq!(
            parse_grok_cli_billing(Some(&json!([])), None)["rawConfig"],
            json!([])
        );
    }
}
