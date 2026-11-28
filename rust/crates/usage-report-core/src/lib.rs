//! Port of the pure quota-shaping helpers in three usage handlers:
//!
//! | JS | Rust |
//! |---|---|
//! | `usage/opendesign.js` `parseCredits` | [`parse_credits`] |
//! | `usage/opendesign.js` `remainingPercentOf` | [`remaining_percent_of`] |
//! | `usage/opendesign.js` `windowQuota` | [`window_quota`] |
//! | `usage/opendesign.js` `planQuotas` | [`plan_quotas`] |
//! | `usage/opendesign.js` `balanceQuota` | [`balance_quota`] |
//! | `usage/opendesign.js` `workspaceMatches` | [`workspace_matches`] |
//! | `usage/opendesign.js` `authHeaders` | [`auth_headers`] |
//! | `usage/opendesign.js` `describeFailure` | [`describe_failure`] |
//! | `usage/antigravity-weekly.js` `parseWeeklyQuotaSummary` | [`parse_weekly_quota_summary`] |
//! | `usage/google.js` per-bucket Gemini quota | [`gemini_bucket_quota`] |
//! | `usage/google.js` per-model Antigravity quota | [`antigravity_model_quota`] |
//!
//! **Not ported:** every handler (`getGeminiUsage`, `getAntigravityUsage`,
//! `getOpenDesignUsage`, `fetchAntigravityWeeklyQuota`) and
//! `resolveWorkspaceId` — `fetch`, `AbortSignal.timeout` and a cache. The
//! weekly-quota overlay reconciliation that reads `Date` for ordering is in the
//! handler and stays there until the transport phase.
//!
//! # The credit math is BigInt, not f64
//!
//! `remainingPercentOf` deliberately keeps the numerator exact: `used` and
//! `limit` can exceed `Number.MAX_SAFE_INTEGER`, and `1 credit / 2^53` is below
//! a double ratio's resolution. The port therefore uses `num_bigint` for the
//! same integer division and only narrows the final small ratio, so
//! `parse_credits("999999999999999999999999")` stays exact.
//!
//! # `undefined` versus `null`
//!
//! Everything here returns `Option`/`None` where the source returns `null` or
//! omits a key. `windowQuota` returning `None` is the source's bare `null`; a
//! quota object with a `null` `resetAt` keeps the key with `Value::Null`.

pub mod claude_quota;
pub mod codebuddy_quota;
pub mod codex_usage;
pub mod commandcode_quota;
pub mod cursor_quota;
pub mod deeprelay_quota;
pub mod github_quota;
pub mod grok_cli_billing;
pub mod groq_quota;
pub mod kimi_quota;
pub mod minimax_quota;
pub mod misc_usage;
pub mod monthly_reset;
pub mod ollama_envelope;
pub mod ollama_quota;
pub mod opencode_quota;
pub mod zed_quota;

use num_bigint::BigInt;
use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

/// `new Date(value).getTime()` for a JSON value, via the shared
/// `usage-models-core` parser. Used by `codex_usage::to_iso_date`.
pub(crate) fn js_date_value_to_millis(value: &Value) -> Option<f64> {
    let iso = usage_models_core::parse_reset_time(Some(value))?;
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
        js_date_core::civil_to_millis(ymd[0], ymd[1], ymd[2], hms[0], hms[1], hms[2]) as f64
            + frac.parse::<i64>().ok()? as f64,
    )
}

/// `parseResetTime(v)` from `usage/shared.js`, reused from `usage-models-core`
/// (ADR-098) rather than duplicated. `None`/`null` becomes JSON `null`.
pub(crate) fn reset_at_value(value: Option<&Value>) -> Value {
    match usage_models_core::parse_reset_time(value) {
        Some(iso) => Value::String(iso),
        None => Value::Null,
    }
}

// ---------------------------------------------------------------------------
// opendesign.js
// ---------------------------------------------------------------------------

/// `parseCredits(value)` — an exact, non-negative integer or `None`.
///
/// A `bigint` passes when non-negative; a `number` must be a **safe** integer;
/// a string must be `/^\d+$/` after trimming (so `"12.5"`, `"1e3"`, `"0x10"`,
/// `"-1"` and `""` are all `None`).
pub fn parse_credits(value: Option<&Value>) -> Option<BigInt> {
    match value? {
        Value::Number(number) => {
            let n = number.as_f64()?;
            // `Number.isSafeInteger(value) && value >= 0`
            if n.fract() != 0.0 || n.abs() > 9_007_199_254_740_991.0 || n < 0.0 {
                return None;
            }
            Some(BigInt::from(n as i64))
        }
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            trimmed.parse::<BigInt>().ok()
        }
        _ => None,
    }
}

/// `remainingPercentOf(used, limit)`.
///
/// `null` when `limit <= 0`. The used value is clamped to the limit first, then
/// `remaining * 1e9 / limit` is integer-divided and scaled down by `1e7`, which
/// is how the source keeps two decimals without a float ratio. The result is
/// clamped to `0..=100`.
pub fn remaining_percent_of(used: &BigInt, limit: &BigInt) -> Option<f64> {
    if limit <= &BigInt::from(0) {
        return None;
    }
    let used_clamped = if used > limit { limit } else { used };
    let remaining = limit - used_clamped;
    let scaled = (&remaining * BigInt::from(1_000_000_000)) / limit;
    // `Number(scaled) / 10000000` — `scaled` fits in f64 for every real pool.
    let ratio = big_to_f64(&scaled) / 10_000_000.0;
    Some(ratio.clamp(0.0, 100.0))
}

/// `Number(bigint)` — rounds a huge BigInt the way `Number()` does.
fn big_to_f64(value: &BigInt) -> f64 {
    value.to_string().parse::<f64>().unwrap_or(f64::NAN)
}

/// An f64 as a JSON number, integral values as integers.
pub(crate) fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// `Math.round` — halves round toward `+Infinity`.
pub(crate) fn js_round(value: f64) -> f64 {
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

/// `windowQuota(window)`.
///
/// `None` when the window is not an object, either credit is unparseable, the
/// limit is zero, or the percentage cannot be computed.
pub fn window_quota(window: Option<&Value>) -> Option<Value> {
    let window = window?;
    if !window.is_object() {
        return None;
    }
    let used = parse_credits(window.get("usedCredits"))?;
    let limit = parse_credits(window.get("limitCredits"))?;
    if limit <= BigInt::from(0) {
        return None;
    }
    let remaining_percent = remaining_percent_of(&used, &limit)?;

    let mut out = Map::new();
    out.insert("used".into(), number_value(big_to_f64(&used)));
    out.insert("total".into(), number_value(big_to_f64(&limit)));
    out.insert(
        "remainingPercentage".into(),
        number_value(js_round(remaining_percent * 100.0) / 100.0),
    );
    out.insert("resetAt".into(), reset_at_value(window.get("resetsAt")));
    out.insert("unlimited".into(), json!(false));
    Some(Value::Object(out))
}

/// `WINDOW_NAMES` — only these two windows reach the dashboard.
pub const WINDOW_NAMES: [(f64, &str); 2] = [(18_000.0, "Session (5h)"), (604_800.0, "Weekly (7d)")];

/// `planQuotas(preflight)`.
pub fn plan_quotas(preflight: Option<&Value>) -> Value {
    let coding_plan = preflight.and_then(|p| p.get("codingPlan"));
    let windows: Vec<&Value> = coding_plan
        .and_then(|plan| plan.get("windows"))
        .and_then(Value::as_array)
        .map(|items| items.iter().collect())
        .unwrap_or_default();

    let ineligible = coding_plan
        .and_then(|plan| plan.get("eligible"))
        .and_then(Value::as_bool)
        == Some(false);
    if ineligible || windows.is_empty() {
        return json!({});
    }

    let mut quotas = Map::new();
    for (duration, name) in WINDOW_NAMES {
        let found = windows.iter().find(|window| {
            js_to_number(window.get("durationSeconds").unwrap_or(&Value::Null)) == duration
        });
        if let Some(quota) = window_quota(found.copied()) {
            quotas.insert(name.to_string(), quota);
        }
    }
    Value::Object(quotas)
}

/// `balanceQuota(body)` — the wallet row; `used` is always 0.
pub fn balance_quota(body: Option<&Value>) -> Option<Value> {
    let raw = body.and_then(|b| b.get("balanceUsd"))?;
    let Value::String(text) = raw else {
        return None;
    };
    if text.trim().is_empty() {
        return None;
    }
    // `toFiniteNumber(raw.trim(), null)`: a numeric string, else `null`.
    let dollars = js_to_number(&Value::String(text.trim().to_string()));
    if !dollars.is_finite() || dollars < 0.0 {
        return None;
    }

    let mut out = Map::new();
    out.insert("used".into(), json!(0));
    out.insert(
        "total".into(),
        number_value(js_round(dollars * 100.0) / 100.0),
    );
    out.insert("remainingPercentage".into(), json!(100));
    out.insert("resetAt".into(), Value::Null);
    out.insert("unlimited".into(), json!(false));
    out.insert("unit".into(), json!("USD"));
    Some(Value::Object(out))
}

/// `workspaceMatches(body, workspaceId)` — the conservative stale-workspace
/// guard. A non-object body or a non-string `workspaceId` is `false`.
pub fn workspace_matches(body: Option<&Value>, workspace_id: &str) -> bool {
    let Some(Value::Object(map)) = body else {
        return false;
    };
    match map.get("workspaceId") {
        Some(Value::String(id)) => id.trim() == workspace_id,
        _ => false,
    }
}

/// `authHeaders(controlKey, workspaceId)` — insertion order preserved.
///
/// The workspace header is added only for a truthy id.
pub fn auth_headers(
    control_key: &str,
    workspace_id: Option<&Value>,
) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("Authorization", format!("Bearer {}", trim(control_key))),
        ("accept", "application/json".to_string()),
    ];
    if workspace_id.is_some_and(js_truthy) {
        headers.push((
            "x-vela-workspace-id",
            js_string(workspace_id.unwrap_or(&Value::Null)),
        ));
    }
    headers
}

/// `describeFailure(label, error)` — `` `${label}: ${error}` ``.
pub fn describe_failure(label: &str, error: &str) -> String {
    format!("{label}: {error}")
}

pub(crate) fn trim(s: &str) -> String {
    s.trim_matches(is_js_whitespace).to_string()
}

fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// One upstream reply reduced to what the post-fetch envelopes read.
///
/// Shared by every handler envelope so the transport layer can hand over a
/// status/body pair without inventing a crate-private type per provider.
#[derive(Debug, Clone, Copy, Default)]
pub struct Fetched<'a> {
    pub ok: bool,
    pub status: i64,
    pub json: Option<&'a Value>,
}

pub(crate) fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub(crate) fn js_string(value: &Value) -> String {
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

// ---------------------------------------------------------------------------
// antigravity-weekly.js
// ---------------------------------------------------------------------------

/// One `GROUP_CONFIGS` entry. Regexes are evaluated in order, and the first
/// match wins, so `argon` must precede the broader `gemini`.
struct GroupConfig {
    pattern: Pattern,
    weekly: (&'static str, &'static str),
    session: (&'static str, &'static str),
}

enum Pattern {
    Argon,
    Gemini,
    ClaudeOrGpt,
}

impl Pattern {
    fn matches(&self, text: &str) -> bool {
        let lowered = js_to_lower(text);
        match self {
            Pattern::Argon => lowered.contains("argon"),
            Pattern::Gemini => lowered.contains("gemini"),
            // `/claude|gpt/i`
            Pattern::ClaudeOrGpt => lowered.contains("claude") || lowered.contains("gpt"),
        }
    }
}

fn js_to_lower(text: &str) -> String {
    // `String.prototype.toLowerCase` is locale-independent by default; Rust's
    // `to_lowercase` matches for the ASCII names these patterns see.
    text.to_lowercase()
}

static GROUP_CONFIGS: [GroupConfig; 3] = [
    GroupConfig {
        pattern: Pattern::Argon,
        weekly: ("gemini_argon_weekly", "Gemini 4 Argon (Weekly)"),
        session: ("gemini_argon_session", "Gemini 4 Argon (5h)"),
    },
    GroupConfig {
        pattern: Pattern::Gemini,
        weekly: ("gemini_weekly", "Gemini (Weekly)"),
        session: ("gemini_session", "Gemini (5h)"),
    },
    GroupConfig {
        pattern: Pattern::ClaudeOrGpt,
        weekly: ("claude_gpt_weekly", "Claude & GPT (Weekly)"),
        session: ("claude_gpt_session", "Claude & GPT (5h)"),
    },
];

/// `parseWeeklyQuotaSummary(data)` — documented pure in the source.
///
/// Groups live at `data.groups` or, failing a real array there, at
/// `data.quotaSummary.groups`. A bucket is weekly when its `window` is exactly
/// `"weekly"` (lowercased) **or** its `bucketId`/`displayName` text contains
/// `weekly`; it is a session bucket when `window` is `5h`/`daily` or the text
/// contains `five hour`/`5h`/`daily`. A disabled **weekly** bucket is dropped; a
/// disabled session bucket is kept at `remainingFraction: 0`. The first bucket
/// per family-and-type wins (`result[key]` short-circuits).
pub fn parse_weekly_quota_summary(data: Option<&Value>) -> Value {
    let Some(data) = data.filter(|v| !v.is_null()) else {
        return json!({});
    };
    if !data.is_object() && !data.is_array() {
        return json!({});
    }

    let groups: Option<Vec<&Value>> = match data.get("groups") {
        Some(Value::Array(items)) => Some(items.iter().collect()),
        _ => match data
            .get("quotaSummary")
            .and_then(|summary| summary.get("groups"))
        {
            Some(Value::Array(items)) => Some(items.iter().collect()),
            _ => None,
        },
    };
    let Some(groups) = groups else {
        return json!({});
    };

    let mut result = Map::new();
    for group in groups {
        if !group.is_object() {
            continue;
        }
        let display_name = group
            .get("displayName")
            .filter(|v| js_truthy(v))
            .map(js_string)
            .unwrap_or_default();
        let buckets: Vec<&Value> = group
            .get("buckets")
            .and_then(Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default();

        for bucket in buckets {
            if !bucket.is_object() {
                continue;
            }
            let window_type = bucket
                .get("window")
                .map(|w| js_string(w).to_lowercase())
                .unwrap_or_default();
            let bucket_text = format!(
                "{} {}",
                bucket.get("bucketId").map(js_string).unwrap_or_default(),
                bucket.get("displayName").map(js_string).unwrap_or_default()
            )
            .to_lowercase();

            let is_weekly = window_type == "weekly" || bucket_text.contains("weekly");
            let is_session = window_type == "5h"
                || bucket_text.contains("five hour")
                || bucket_text.contains("5h")
                || bucket_text.contains("daily")
                || window_type == "daily";
            if !is_weekly && !is_session {
                continue;
            }

            let disabled = bucket.get("disabled") == Some(&Value::Bool(true));
            if disabled && is_weekly {
                continue;
            }

            let remaining_fraction = if disabled {
                0.0
            } else {
                bucket
                    .get("remainingFraction")
                    .map(js_to_number)
                    .unwrap_or(f64::NAN)
            };
            if !remaining_fraction.is_finite() {
                continue;
            }

            for config in &GROUP_CONFIGS {
                if !config.pattern.matches(&display_name) {
                    continue;
                }
                let (key, name) = if is_weekly {
                    config.weekly
                } else {
                    config.session
                };
                if result.contains_key(key) {
                    break; // first matching bucket per type wins
                }
                let total = 1000.0;
                let remaining = js_round(total * remaining_fraction);
                let used = (total - remaining).max(0.0);

                let mut entry = Map::new();
                entry.insert("used".into(), number_value(used));
                entry.insert("total".into(), json!(1000));
                entry.insert("resetAt".into(), reset_at_value(bucket.get("resetTime")));
                entry.insert(
                    "remainingPercentage".into(),
                    number_value(remaining_fraction * 100.0),
                );
                entry.insert("unlimited".into(), json!(false));
                entry.insert("displayName".into(), json!(name));
                result.insert(key.to_string(), Value::Object(entry));
                break;
            }
        }
    }
    Value::Object(result)
}

// ---------------------------------------------------------------------------
// google.js bucket transforms
// ---------------------------------------------------------------------------

/// The per-bucket Gemini CLI quota transform in `getGeminiUsage`.
///
/// Note the non-symmetric rounding between this and [`antigravity_model_quota`]:
/// here `used = Math.max(0, total - remaining)`; there `used = total - remaining`
/// (which can go negative). Kept apart on purpose.
pub fn gemini_bucket_quota(remaining_fraction_value: Option<&Value>) -> Value {
    // `Number(bucket.remainingFraction) || 0`
    let mut remaining_fraction = remaining_fraction_value.map(js_to_number).unwrap_or(0.0);
    if remaining_fraction == 0.0 || remaining_fraction.is_nan() {
        remaining_fraction = 0.0;
    }
    let total = 1000.0;
    let remaining = js_round(total * remaining_fraction);
    let used = (total - remaining).max(0.0);

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(1000));
    out.insert("remaining".into(), number_value(remaining));
    out.insert(
        "remainingPercentage".into(),
        number_value(remaining_fraction * 100.0),
    );
    Value::Object(out)
}

/// The per-model Antigravity quota transform in `getAntigravityUsage`.
///
/// Unlike [`gemini_bucket_quota`], the source here writes
/// `info.quotaInfo.remainingFraction || 0` with **no** `Number()` wrap: the raw
/// value is truthiness-tested and only then coerced by arithmetic. A truthy
/// non-numeric string (`"abc"`) therefore survives the guard and makes every
/// derived number `NaN`, which serialises as JSON `null`. The oracle pins this.
pub fn antigravity_model_quota(
    remaining_fraction_value: Option<&Value>,
    display_name: Option<&Value>,
    model_key: &str,
) -> Value {
    let raw = remaining_fraction_value.filter(|v| js_truthy(v));
    let remaining_fraction = match raw {
        None => 0.0,
        Some(value) => js_to_number(value),
    };
    let remaining_percentage = remaining_fraction * 100.0;
    let total = 1000.0;
    let remaining = js_round(total * remaining_fraction);
    // No clamp here — the source writes `total - remaining` verbatim.
    let used = total - remaining;

    let name = match display_name {
        Some(value) if js_truthy(value) => js_string(value),
        _ => model_key.to_string(),
    };
    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), json!(1000));
    out.insert(
        "remainingPercentage".into(),
        number_value(remaining_percentage),
    );
    out.insert("displayName".into(), json!(name));
    Value::Object(out)
}

/// `getAntigravityModelFamily(model)` — "claude_gpt", "gemini_argon", or
/// "gemini". The `provider/` prefix and any trailing `(...)` tier note are
/// stripped first, exactly as the source does.
pub fn antigravity_model_family(model: &str) -> Option<&'static str> {
    let clean = model
        .rsplit_once('/')
        .map(|(_, m)| m)
        .unwrap_or(model)
        .to_lowercase();
    if clean.starts_with("claude-") || clean.starts_with("gpt-") || clean == "claude" {
        return Some("claude_gpt");
    }
    if (clean.starts_with("gemini-") && clean.contains("argon")) || clean == "gemini_argon" {
        return Some("gemini_argon");
    }
    if (clean.starts_with("gemini-") && !clean.contains("image")) || clean == "gemini" {
        return Some("gemini");
    }
    None
}

/// `getAntigravityModelQuota(quotas, model)`.
///
/// Looks at the direct entry, a handful of tier aliases, then the shared family
/// buckets. **Any** exhausted bucket (0 % with a future, or absent, `resetAt`)
/// marks the whole model exhausted, reporting the **latest** reset so a second
/// bucket cannot unblock it early. Otherwise the most constrained bucket wins.
///
/// Returns `None` for "no opinion" — the caller then does not skip the account.
pub fn get_antigravity_model_quota(quotas: Option<&Value>, model: Option<&str>) -> Option<Value> {
    let quotas = quotas?.as_object()?;
    let model = model.filter(|m| !m.is_empty())?;
    let clean = model.rsplit_once('/').map(|(_, m)| m).unwrap_or(model);
    // `.replace(/\([^()]+\)\s*$/, "").trim()` — a trailing parenthesised note.
    let clean = strip_trailing_paren_note(clean).trim().to_string();

    let mut candidates: Vec<&Value> = Vec::new();
    if let Some(v) = quotas.get(&clean) {
        candidates.push(v);
    }
    // Direct tier aliases: `<model>-high` / `-medium`, with the Claude pair
    // preferring `-medium` then `-high` and the Gemini ones only `-high` /
    // `-medium`. Written as the source's ladder so a new tier is a one-line add.
    for (base, variants) in [
        ("gemini-4-carbon", &["gemini-4-carbon-high"][..]),
        ("gemini-4-argon", &["gemini-4-argon-high"][..]),
        ("gemini-4-neon", &["gemini-4-neon-high"][..]),
        ("gemini-4-hydrogen", &["gemini-4-hydrogen-high"][..]),
        (
            "claude-sonnet-5-5",
            &["claude-sonnet-5-5-medium", "claude-sonnet-5-5-high"][..],
        ),
        (
            "claude-opus-5-5",
            &["claude-opus-5-5-medium", "claude-opus-5-5-high"][..],
        ),
        ("gemini-3.8-flash", &["gemini-3.8-flash-medium"][..]),
        ("gemini-3.7-flash", &["gemini-3.7-flash-medium"][..]),
        ("gemini-3.6-flash", &["gemini-3.6-flash-medium"][..]),
    ] {
        if clean != base {
            continue;
        }
        for key in variants {
            if let Some(v) = quotas.get(*key) {
                if js_truthy(v) {
                    candidates.push(v);
                    break;
                }
            }
        }
    }

    match antigravity_model_family(&clean) {
        Some("claude_gpt") => {
            if let Some(v) = quotas.get("claude_gpt_session") {
                candidates.push(v);
            }
            if let Some(v) = quotas.get("claude_gpt_weekly") {
                candidates.push(v);
            }
        }
        Some("gemini_argon") => {
            let session = quotas.get("gemini_argon_session");
            let weekly = quotas.get("gemini_argon_weekly");
            if let Some(v) = session {
                candidates.push(v);
            }
            if let Some(v) = weekly {
                candidates.push(v);
            }
            if session.is_none() && weekly.is_none() {
                if let Some(v) = quotas.get("gemini_session") {
                    candidates.push(v);
                }
                if let Some(v) = quotas.get("gemini_weekly") {
                    candidates.push(v);
                }
            }
        }
        Some("gemini") => {
            if let Some(v) = quotas.get("gemini_session") {
                candidates.push(v);
            }
            if let Some(v) = quotas.get("gemini_weekly") {
                candidates.push(v);
            }
        }
        _ => {}
    }

    if candidates.is_empty() {
        return None;
    }

    let now_ms = now_millis();
    let mut exhausted: Vec<(i64, &Value)> = Vec::new();
    for c in &candidates {
        let Some(obj) = c.as_object() else { continue };
        let pct = obj.get("remainingPercentage").and_then(Value::as_f64);
        if !pct.is_some_and(|p| p <= 0.0) {
            continue;
        }
        let reset_ms = match obj.get("resetAt").filter(|v| js_truthy(v)) {
            Some(reset) => js_date_value_to_millis(reset)
                .map(|m| m as i64)
                .unwrap_or(0),
            None => 0,
        };
        if reset_ms > now_ms || reset_ms == 0 {
            exhausted.push((reset_ms, c));
        }
    }

    if !exhausted.is_empty() {
        // Latest reset wins (`sort((a,b)=>b.resetMs-a.resetMs)[0]`).
        exhausted.sort_by_key(|(ms, _)| -(*ms));
        let primary = exhausted[0].1;
        let mut out = Map::new();
        out.insert(
            "used".into(),
            primary.get("used").cloned().unwrap_or(json!(1000)),
        );
        out.insert(
            "total".into(),
            primary.get("total").cloned().unwrap_or(json!(1000)),
        );
        out.insert("remainingPercentage".into(), json!(0));
        // The source spreads the bucket (`{...c}`) and drops `resetAt` only when
        // it was absent; `resetMs: 0` is added for the no-reset case.
        if let Some(reset) = primary.get("resetAt").filter(|v| js_truthy(v)) {
            out.insert("resetAt".into(), reset.clone());
        }
        let display = primary
            .get("displayName")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(clean));
        out.insert("displayName".into(), display);
        return Some(Value::Object(out));
    }

    // `valid.sort((a,b) => a.remainingPercentage - b.remainingPercentage)`.
    let mut valid: Vec<&Value> = candidates
        .iter()
        .copied()
        .filter(|c| c.get("remainingPercentage").is_some_and(|v| v.is_number()))
        .collect();
    if valid.is_empty() {
        return None;
    }
    valid.sort_by(|a, b| {
        let pa = a
            .get("remainingPercentage")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let pb = b
            .get("remainingPercentage")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        pa.partial_cmp(&pb).unwrap_or(std::cmp::Ordering::Equal)
    });
    Some(valid[0].clone())
}

/// `.replace(/[()]+\s*$/, "").trim()` restricted to the source's regex: a
/// trailing `(...)` group and the whitespace after it.
fn strip_trailing_paren_note(s: &str) -> String {
    let trimmed = s.trim_end();
    if !trimmed.ends_with(')') {
        return s.to_string();
    }
    let Some(open) = trimmed.rfind('(') else {
        return s.to_string();
    };
    // The group must not contain another pair (`[^()]+`).
    if trimmed[open..].contains('(') && trimmed[open + 1..].contains('(') {
        return s.to_string();
    }
    s[..open].to_string()
}

/// `Date.now()` as milliseconds.
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `getAntigravityModelQuota` — pinned from `tests/compat/usage-report-crosscheck.mjs`
    /// (20 quota + 12 family cases against the live
    /// `src/sse/services/antigravityQuota.js`).
    #[test]
    fn the_antigravity_family_strips_prefix_and_notes() {
        assert_eq!(
            antigravity_model_family("claude-opus-5-5"),
            Some("claude_gpt")
        );
        assert_eq!(
            antigravity_model_family("antigravity/gpt-5"),
            Some("claude_gpt")
        );
        assert_eq!(
            antigravity_model_family("gemini-4-argon"),
            Some("gemini_argon")
        );
        assert_eq!(antigravity_model_family("gemini-4-carbon"), Some("gemini"));
        assert_eq!(antigravity_model_family("gemini-image-1"), None);
        assert_eq!(antigravity_model_family("foo"), None);
    }

    #[test]
    fn an_exhausted_bucket_wins_and_reports_the_latest_reset() {
        let quotas = json!({
            "claude_gpt_session": { "remainingPercentage": 0, "resetAt": "2999-01-01T00:00:00.000Z" },
            "claude_gpt_weekly": { "remainingPercentage": 0, "resetAt": "2998-01-01T00:00:00.000Z" }
        });
        let out = get_antigravity_model_quota(Some(&quotas), Some("claude-x")).unwrap();
        assert_eq!(out["remainingPercentage"], json!(0));
        // The later reset, so an earlier bucket cannot unblock the model early.
        assert_eq!(out["resetAt"], json!("2999-01-01T00:00:00.000Z"));
    }

    #[test]
    fn the_most_constrained_bucket_wins_when_none_is_exhausted() {
        let quotas = json!({
            "claude_gpt_session": { "remainingPercentage": 80 },
            "claude_gpt_weekly": { "remainingPercentage": 15 }
        });
        let out = get_antigravity_model_quota(Some(&quotas), Some("claude-x")).unwrap();
        assert_eq!(out["remainingPercentage"], json!(15));
    }

    #[test]
    fn no_quota_reading_means_no_opinion() {
        assert_eq!(get_antigravity_model_quota(None, Some("gemini-x")), None);
        assert_eq!(
            get_antigravity_model_quota(Some(&json!({})), Some("gemini-x")),
            None
        );
        assert_eq!(
            get_antigravity_model_quota(Some(&json!({ "x": 1 })), None),
            None
        );
    }

    /// Every expected value below came from the live source via
    /// `tests/compat/usage-report-crosscheck.mjs`.
    #[test]
    fn credits_accept_only_plain_non_negative_integers() {
        assert_eq!(parse_credits(Some(&json!("12"))), Some(BigInt::from(12)));
        assert_eq!(parse_credits(Some(&json!(" 12 "))), Some(BigInt::from(12)));
        assert_eq!(parse_credits(Some(&json!(5))), Some(BigInt::from(5)));
        for rejected in [
            json!(""),
            json!("  "),
            json!("12.5"),
            json!("-1"),
            json!("1e3"),
            json!("0x10"),
            json!(5.5),
            json!(-5),
            json!(true),
            json!([]),
            json!({}),
        ] {
            assert_eq!(parse_credits(Some(&rejected)), None, "{rejected}");
        }
        // `Number.MAX_SAFE_INTEGER + 2` is not a safe integer.
        assert_eq!(parse_credits(Some(&json!(9_007_199_254_740_993.0))), None);
        assert_eq!(
            parse_credits(Some(&json!("999999999999999999999999"))),
            Some("999999999999999999999999".parse().unwrap())
        );
    }

    #[test]
    fn remaining_percent_clamps_and_uses_integer_math() {
        let pct = |used: &str, limit: &str| {
            remaining_percent_of(&used.parse().unwrap(), &limit.parse().unwrap())
        };
        assert_eq!(pct("0", "100"), Some(100.0));
        assert_eq!(pct("50", "100"), Some(50.0));
        assert_eq!(pct("100", "100"), Some(0.0));
        assert_eq!(pct("150", "100"), Some(0.0));
        assert_eq!(pct("0", "0"), None);
        assert_eq!(pct("5", "-1"), None);
        assert_eq!(pct("1", "9007199254740992"), Some(99.9999999));
        assert_eq!(pct("3", "7"), Some(57.1428571));
    }

    #[test]
    fn window_quota_needs_parseable_credits_and_a_positive_limit() {
        let w = |used: Value, limit: Value, resets: Value| {
            window_quota(Some(&json!({
                "usedCredits": used, "limitCredits": limit, "resetsAt": resets
            })))
        };
        assert!(window_quota(None).is_none());
        assert!(window_quota(Some(&json!("not an object"))).is_none());
        assert!(w(json!("0"), json!("0"), Value::Null).is_none());
        let quota = w(json!("1"), json!("3"), Value::Null).unwrap();
        assert_eq!(quota["used"], json!(1));
        assert_eq!(quota["total"], json!(3));
        assert_eq!(quota["remainingPercentage"], json!(66.67));
        assert_eq!(quota["resetAt"], json!(null));
        assert_eq!(quota["unlimited"], json!(false));
    }

    #[test]
    fn plan_quotas_maps_only_the_two_named_windows() {
        let preflight = json!({"codingPlan": {"windows": [
            {"durationSeconds": 18000, "usedCredits": "50", "limitCredits": "100"},
            {"durationSeconds": 604800, "usedCredits": "10", "limitCredits": "100"},
            {"durationSeconds": 3600, "usedCredits": "1", "limitCredits": "2"},
        ]}});
        let quotas = plan_quotas(Some(&preflight));
        assert_eq!(quotas["Session (5h)"]["remainingPercentage"], json!(50));
        assert_eq!(quotas["Weekly (7d)"]["remainingPercentage"], json!(90));
        assert_eq!(quotas.as_object().unwrap().len(), 2);
        // Ineligible or empty planner yields no rows.
        assert_eq!(
            plan_quotas(Some(&json!({"codingPlan": {"eligible": false, "windows": [
                {"durationSeconds": 18000, "usedCredits": "1", "limitCredits": "2"}
            ]}}))),
            json!({})
        );
        assert_eq!(plan_quotas(None), json!({}));
    }

    #[test]
    fn balance_quota_inverts_the_wallet() {
        let balance = |raw: Value| balance_quota(Some(&json!({"balanceUsd": raw})));
        assert_eq!(balance(json!("95.50")).unwrap()["total"], json!(95.5));
        assert_eq!(balance(json!("95.50")).unwrap()["used"], json!(0));
        assert_eq!(balance(json!(" 12.345 ")).unwrap()["total"], json!(12.35));
        for rejected in [json!(""), json!("  "), json!("-1"), json!(5), json!("abc")] {
            assert!(balance(rejected.clone()).is_none(), "{rejected}");
        }
    }

    #[test]
    fn workspace_match_trims_and_rejects_non_strings() {
        assert!(workspace_matches(Some(&json!({"workspaceId": " w "})), "w"));
        assert!(!workspace_matches(Some(&json!({"workspaceId": "x"})), "w"));
        assert!(!workspace_matches(Some(&json!({"workspaceId": 5})), "w"));
        assert!(!workspace_matches(Some(&json!("not an object")), "w"));
        assert!(!workspace_matches(None, "w"));
    }

    #[test]
    fn auth_headers_add_the_workspace_only_when_truthy() {
        let headers = auth_headers(" key ", Some(&json!("w")));
        assert_eq!(
            headers,
            vec![
                ("Authorization", "Bearer key".to_string()),
                ("accept", "application/json".to_string()),
                ("x-vela-workspace-id", "w".to_string()),
            ]
        );
        assert_eq!(auth_headers("k", Some(&json!(""))).len(), 2);
        assert_eq!(auth_headers("k", None).len(), 2);
        assert_eq!(describe_failure("L", "E"), "L: E");
    }

    #[test]
    fn weekly_summary_maps_groups_to_families() {
        let summary = parse_weekly_quota_summary(Some(&json!({"groups": [
            {"displayName": "Gemini 4 Argon", "buckets": [
                {"window": "weekly", "remainingFraction": 0.5, "resetTime": 1700000000}
            ]},
            {"displayName": "Claude", "buckets": [
                {"window": "weekly", "remainingFraction": 0.9}
            ]},
        ]})));
        assert_eq!(summary["gemini_argon_weekly"]["used"], json!(500));
        assert_eq!(
            summary["gemini_argon_weekly"]["resetAt"],
            json!("2023-11-14T22:13:20.000Z")
        );
        assert_eq!(
            summary["gemini_argon_weekly"]["displayName"],
            json!("Gemini 4 Argon (Weekly)")
        );
        assert_eq!(
            summary["claude_gpt_weekly"]["remainingPercentage"],
            json!(90)
        );
    }

    #[test]
    fn weekly_summary_drops_disabled_weekly_but_keeps_disabled_session_at_zero() {
        let disabled_weekly = parse_weekly_quota_summary(Some(&json!({"groups": [
            {"displayName": "Gemini", "buckets": [{"window": "weekly", "disabled": true, "remainingFraction": 1}]}
        ]})));
        assert_eq!(disabled_weekly, json!({}));

        let disabled_session = parse_weekly_quota_summary(Some(&json!({"groups": [
            {"displayName": "Gemini", "buckets": [{"window": "5h", "disabled": true, "remainingFraction": 1}]}
        ]})));
        assert_eq!(
            disabled_session["gemini_session"]["remainingPercentage"],
            json!(0)
        );
        assert_eq!(disabled_session["gemini_session"]["used"], json!(1000));
    }

    #[test]
    fn weekly_summary_keeps_the_first_bucket_per_family_and_type() {
        let summary = parse_weekly_quota_summary(Some(&json!({"groups": [
            {"displayName": "Gemini", "buckets": [
                {"window": "weekly", "remainingFraction": 0.5},
                {"window": "weekly", "remainingFraction": 0.9},
            ]}
        ]})));
        assert_eq!(summary["gemini_weekly"]["remainingPercentage"], json!(50));
    }

    #[test]
    fn weekly_summary_reads_the_nested_shape_and_ignores_junk() {
        let nested = parse_weekly_quota_summary(Some(&json!({"quotaSummary": {"groups": [
            {"displayName": "Gemini", "buckets": [{"window": "5h", "remainingFraction": 0.75}]}
        ]}})));
        assert_eq!(nested["gemini_session"]["remainingPercentage"], json!(75));

        for junk in [
            json!(null),
            json!(5),
            json!("x"),
            json!({}),
            json!({"groups": "x"}),
        ] {
            assert_eq!(parse_weekly_quota_summary(Some(&junk)), json!({}), "{junk}");
        }
    }

    #[test]
    fn the_two_google_transforms_round_differently() {
        // Robot bucket: `Number(f) || 0` then a clamped subtraction.
        assert_eq!(
            gemini_bucket_quota(Some(&json!("0.25")))["used"],
            json!(750)
        );
        assert_eq!(
            gemini_bucket_quota(Some(&json!("abc")))["remainingPercentage"],
            json!(0)
        );
        // Antigravity: raw `|| 0`, so `"abc"` survives and poisons to NaN/null.
        let anti = antigravity_model_quota(Some(&json!("abc")), None, "m");
        assert_eq!(anti["remainingPercentage"], json!(null));
        assert_eq!(anti["used"], json!(null));
        assert_eq!(anti["displayName"], json!("m"));
        // A fraction above 1 makes `used` negative here but is clamped to 0 in
        // the Gemini transform.
        assert_eq!(
            antigravity_model_quota(Some(&json!(1.5)), None, "m")["used"],
            json!(-500)
        );
        assert_eq!(gemini_bucket_quota(Some(&json!(1.5)))["used"], json!(0));
        // The display-name fallback.
        assert_eq!(
            antigravity_model_quota(Some(&json!(0.5)), Some(&json!("Shown")), "m")["displayName"],
            json!("Shown")
        );
    }
}
