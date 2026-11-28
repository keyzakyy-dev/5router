//! `open-sse/services/accountFallback.js` — the account-rotation bookkeeping.
//!
//! The classification itself (`checkFallbackError`, `getQuotaCooldown`) lives in
//! `config_core::error_rules`, which is the port of `config/errorConfig.js` +
//! `checkFallbackError`. This module adds the timestamp helpers, the flat
//! `modelLock_*` fields and the account-state transitions built on top of it.
//!
//! # Model locks are per **model**, not per account
//!
//! Every upstream error locks `modelLock_${model}` on the connection, so a 429 on
//! one model does not evict the connection from rotation for the others. The
//! `modelLock___all` key is the account-level lock (used when no model is known
//! and by GitHub's monthly reset).

use serde_json::{json, Map, Value};

use config_core::error_rules::check_fallback_error;

/// Prefix for model lock flat fields on a connection record.
pub const MODEL_LOCK_PREFIX: &str = "modelLock_";

/// Special key used when no model is known (account-level lock).
pub const MODEL_LOCK_ALL: &str = "modelLock___all";

/// `getModelLockKey(model)`.
pub fn get_model_lock_key(model: Option<&str>) -> String {
    match model.filter(|m| !m.is_empty()) {
        Some(model) => format!("{MODEL_LOCK_PREFIX}{model}"),
        None => MODEL_LOCK_ALL.to_string(),
    }
}

/// `new Date(nowMs).toISOString()`.
///
/// Truncated to milliseconds; UTC with a trailing `Z` and three fractional
/// digits, which is what every comparison in the source parses back.
pub fn iso_from_ms(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000);
    let millis = now_ms.rem_euclid(1000);
    let (y, mo, d, h, mi, s) = civil_time(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

fn civil_time(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        y,
        m,
        d,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
        (rem % 60) as u32,
    )
}

/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `new Date(x).getTime()` for an ISO instant; `None` when unparseable (`NaN`).
fn parse_ms(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => error_core_parse(s),
        Value::Number(n) => n.as_f64().map(|f| f as i64),
        _ => None,
    }
}

fn error_core_parse(s: &str) -> Option<i64> {
    // `Date.parse` for the shapes this module stores (`toISOString`); anything
    // else is NaN and treated as "no lock".
    error_core::parse_iso8601_ms(s.trim())
}

/// `getUnavailableUntil(cooldownMs)` — `now + cooldown` as an ISO instant.
pub fn get_unavailable_until(cooldown_ms: i64, now_ms: i64) -> String {
    iso_from_ms(now_ms + cooldown_ms)
}

/// `isAccountUnavailable(unavailableUntil)` — no value means available.
pub fn is_account_unavailable(unavailable_until: Option<&Value>, now_ms: i64) -> bool {
    match unavailable_until {
        None | Some(Value::Null) => false,
        Some(v) => parse_ms(v).is_some_and(|t| t > now_ms),
    }
}

/// `formatRetryAfter(rateLimitedUntil)` — `"reset after 2m 30s"`.
///
/// An empty input is `""`; an expired one is `"reset after 0s"`. The seconds are
/// **ceiled**, so a sub-second remainder still reads as `1s`.
pub fn format_retry_after(rate_limited_until: Option<&Value>, now_ms: i64) -> String {
    let Some(value) = rate_limited_until.filter(|v| !v.is_null()) else {
        return String::new();
    };
    let Some(target) = parse_ms(value) else {
        return String::new();
    };
    let diff = target - now_ms;
    if diff <= 0 {
        return "reset after 0s".to_string();
    }
    let total_sec = (diff + 999) / 1000;
    let h = total_sec / 3600;
    let m = (total_sec % 3600) / 60;
    let s = total_sec % 60;
    let mut parts: Vec<String> = Vec::new();
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s}s"));
    }
    format!("reset after {}", parts.join(" "))
}

/// `getEarliestRateLimitedUntil(accounts)` — earliest future `rateLimitedUntil`.
pub fn get_earliest_rate_limited_until(accounts: &[Value], now_ms: i64) -> Option<String> {
    let mut earliest: Option<i64> = None;
    for acc in accounts {
        let Some(raw) = acc
            .get("rateLimitedUntil")
            .filter(|v| config_core_js_truthy(v))
        else {
            continue;
        };
        let Some(until) = parse_ms(raw) else { continue };
        if until <= now_ms {
            continue;
        }
        if earliest.is_none_or(|e| until < e) {
            earliest = Some(until);
        }
    }
    earliest.map(iso_from_ms)
}

fn config_core_js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `isModelLockActive(connection, model)`.
///
/// The model's own key wins; otherwise the account-level lock applies.
pub fn is_model_lock_active(connection: &Value, model: Option<&str>, now_ms: i64) -> bool {
    let key = get_model_lock_key(model);
    let expiry = connection
        .get(&key)
        .filter(|v| config_core_js_truthy(v))
        .or_else(|| {
            connection
                .get(MODEL_LOCK_ALL)
                .filter(|v| config_core_js_truthy(v))
        });
    match expiry {
        Some(v) => parse_ms(v).is_some_and(|t| t > now_ms),
        None => false,
    }
}

/// `getEarliestModelLockUntil(connection)` — earliest still-active lock.
pub fn get_earliest_model_lock_until(connection: &Value, now_ms: i64) -> Option<String> {
    let obj = connection.as_object()?;
    let mut earliest: Option<i64> = None;
    for (key, val) in obj {
        if !key.starts_with(MODEL_LOCK_PREFIX) || !config_core_js_truthy(val) {
            continue;
        }
        let Some(t) = parse_ms(val) else { continue };
        if t <= now_ms {
            continue;
        }
        if earliest.is_none_or(|e| t < e) {
            earliest = Some(t);
        }
    }
    earliest.map(iso_from_ms)
}

/// `buildModelLockUpdate(model, cooldownMs)` — `{modelLock_x: iso}`.
pub fn build_model_lock_update(
    model: Option<&str>,
    cooldown_ms: i64,
    now_ms: i64,
) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert(
        get_model_lock_key(model),
        Value::String(get_unavailable_until(cooldown_ms, now_ms)),
    );
    out
}

/// `buildClearModelLocksUpdate(connection)` — every lock key set to `null`.
pub fn build_clear_model_locks_update(connection: &Value) -> Map<String, Value> {
    let mut cleared = Map::new();
    if let Some(obj) = connection.as_object() {
        for key in obj.keys() {
            if key.starts_with(MODEL_LOCK_PREFIX) {
                cleared.insert(key.clone(), Value::Null);
            }
        }
    }
    cleared
}

/// `filterAvailableAccounts(accounts, excludeId)` — drops the excluded id and
/// any account whose cooldown has not expired.
pub fn filter_available_accounts(
    accounts: &[Value],
    exclude_id: Option<&str>,
    now_ms: i64,
) -> Vec<Value> {
    accounts
        .iter()
        .filter(|acc| {
            if let Some(exclude) = exclude_id {
                if acc.get("id").and_then(Value::as_str) == Some(exclude) {
                    return false;
                }
            }
            if let Some(until) = acc
                .get("rateLimitedUntil")
                .filter(|v| config_core_js_truthy(v))
            {
                if parse_ms(until).is_some_and(|t| t > now_ms) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
}

/// `resetAccountState(account)` — clears cooldown, backoff and error state.
pub fn reset_account_state(account: &Value) -> Value {
    let mut obj = account.as_object().cloned().unwrap_or_default();
    obj.insert("rateLimitedUntil".into(), Value::Null);
    obj.insert("backoffLevel".into(), json!(0));
    obj.insert("lastError".into(), Value::Null);
    obj.insert("status".into(), Value::String("active".into()));
    Value::Object(obj)
}

/// `applyErrorState(account, status, errorText)` — cooldown from the rule table.
///
/// The classification is provider-agnostic here because the source's
/// `applyErrorState` passes no provider; `markAccountUnavailable` is the call
/// site that does, and it lives with the DB writes.
pub fn apply_error_state(
    account: &Value,
    status: u16,
    error_text: Option<&str>,
    now_ms: i64,
) -> Value {
    // `if (!account) return account;` — a missing record stays missing.
    if !account.is_object() {
        return account.clone();
    }
    let backoff_level = account
        .get("backoffLevel")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n as u32)
        .unwrap_or(0);
    let decision = check_fallback_error(status, error_text, backoff_level, None);

    let mut obj = account.as_object().cloned().unwrap_or_default();
    obj.insert(
        "rateLimitedUntil".into(),
        if decision.cooldown_ms > 0 {
            Value::String(get_unavailable_until(decision.cooldown_ms, now_ms))
        } else {
            Value::Null
        },
    );
    obj.insert(
        "backoffLevel".into(),
        json!(decision.new_backoff_level.unwrap_or(backoff_level)),
    );
    // `message: errorText` — an absent text is dropped by `JSON.stringify`, so the
    // key is omitted rather than written as `""`.
    let mut last_error = Map::new();
    last_error.insert("status".into(), json!(status));
    if let Some(text) = error_text {
        last_error.insert("message".into(), Value::String(text.to_string()));
    }
    last_error.insert("timestamp".into(), Value::String(iso_from_ms(now_ms)));
    obj.insert("lastError".into(), Value::Object(last_error));
    obj.insert("status".into(), Value::String("error".into()));
    Value::Object(obj)
}

/// Convenience: the flat `modelLock_*` keys a connection currently carries that
/// are **not** active any more. `clearAccountError` uses this to lazy-clean.
pub fn expired_model_locks(connection: &Value, now_ms: i64) -> Vec<String> {
    let Some(obj) = connection.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter(|(k, _)| k.starts_with(MODEL_LOCK_PREFIX))
        .filter(|(_, v)| match parse_ms(v) {
            Some(t) => t <= now_ms,
            None => true,
        })
        .map(|(k, _)| k.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips_through_the_parser() {
        let iso = iso_from_ms(1_700_000_000_123);
        assert_eq!(iso, "2023-11-14T22:13:20.123Z");
        assert_eq!(parse_ms(&Value::String(iso)), Some(1_700_000_000_123));
    }

    #[test]
    fn retry_after_formats_hours_minutes_seconds() {
        let now = 0;
        let target = iso_from_ms(2 * 3_600_000 + 30 * 60_000 + 5_000);
        assert_eq!(
            format_retry_after(Some(&Value::String(target)), now),
            "reset after 2h 30m 5s"
        );
    }

    #[test]
    fn retry_after_ceils_and_handles_expiry() {
        let now = 1_000_000;
        let target = iso_from_ms(now + 1);
        assert_eq!(
            format_retry_after(Some(&Value::String(target)), now),
            "reset after 1s"
        );
        let past = iso_from_ms(now - 5_000);
        assert_eq!(
            format_retry_after(Some(&Value::String(past)), now),
            "reset after 0s"
        );
        assert_eq!(format_retry_after(None, now), "");
        assert_eq!(format_retry_after(Some(&Value::Null), now), "");
    }

    #[test]
    fn retry_after_zero_seconds_still_prints() {
        let now = 1_000_000;
        let target = iso_from_ms(now + 1_000);
        assert_eq!(
            format_retry_after(Some(&Value::String(target)), now),
            "reset after 1s"
        );
    }

    #[test]
    fn model_lock_key_shape() {
        assert_eq!(get_model_lock_key(Some("gpt-5")), "modelLock_gpt-5");
        assert_eq!(get_model_lock_key(None), "modelLock___all");
        assert_eq!(get_model_lock_key(Some("")), "modelLock___all");
    }

    #[test]
    fn model_lock_active_reads_own_key_then_account_level() {
        let now = 10_000;
        let conn = json!({"modelLock_gpt-5": iso_from_ms(now + 5_000)});
        assert!(is_model_lock_active(&conn, Some("gpt-5"), now));
        assert!(!is_model_lock_active(&conn, Some("other"), now));

        let conn = json!({"modelLock___all": iso_from_ms(now + 5_000)});
        assert!(is_model_lock_active(&conn, Some("anything"), now));

        let expired = json!({"modelLock_gpt-5": iso_from_ms(now - 1)});
        assert!(!is_model_lock_active(&expired, Some("gpt-5"), now));
    }

    #[test]
    fn earliest_lock_ignores_expired_and_null() {
        let now = 10_000;
        let conn = json!({
            "modelLock_a": iso_from_ms(now + 9_000),
            "modelLock_b": iso_from_ms(now + 3_000),
            "modelLock_c": Value::Null,
            "modelLock_d": iso_from_ms(now - 1),
        });
        assert_eq!(
            get_earliest_model_lock_until(&conn, now),
            Some(iso_from_ms(now + 3_000))
        );
    }

    #[test]
    fn reset_state_clears_every_field() {
        let acc = json!({"id": "x", "rateLimitedUntil": "2023-01-01T00:00:00.000Z", "backoffLevel": 4, "lastError": "e", "status": "error"});
        let out = reset_account_state(&acc);
        assert_eq!(out["rateLimitedUntil"], Value::Null);
        assert_eq!(out["backoffLevel"], 0);
        assert_eq!(out["lastError"], Value::Null);
        assert_eq!(out["status"], "active");
        assert_eq!(out["id"], "x");
    }

    #[test]
    fn apply_error_state_uses_backoff_for_429() {
        let acc = json!({"id": "x", "backoffLevel": 1});
        let out = apply_error_state(&acc, 429, None, 0);
        // level 1 → level 2 → base * 2^(2-1) = 4000 ms
        assert_eq!(out["rateLimitedUntil"], iso_from_ms(4_000));
        assert_eq!(out["backoffLevel"], 2);
        assert_eq!(out["status"], "error");
        assert_eq!(out["lastError"]["status"], 429);
        // `message: undefined` is dropped, as `JSON.stringify` would.
        assert!(!out["lastError"]
            .as_object()
            .unwrap()
            .contains_key("message"));
    }

    #[test]
    fn apply_error_state_401_uses_the_long_cooldown() {
        let acc = json!({"id": "x"});
        let out = apply_error_state(&acc, 401, None, 0);
        assert_eq!(out["rateLimitedUntil"], iso_from_ms(120_000));
    }

    #[test]
    fn request_scoped_4xx_gets_no_cooldown() {
        let acc = json!({"id": "x"});
        let out = apply_error_state(&acc, 400, Some("bad body"), 0);
        assert_eq!(out["rateLimitedUntil"], Value::Null);
    }

    #[test]
    fn filter_available_respects_exclusion_and_cooldown() {
        let now = 10_000;
        let accounts = vec![
            json!({"id": "a"}),
            json!({"id": "b", "rateLimitedUntil": iso_from_ms(now + 1_000)}),
            json!({"id": "c", "rateLimitedUntil": iso_from_ms(now - 1_000)}),
        ];
        let filtered = filter_available_accounts(&accounts, Some("a"), now);
        let ids: Vec<&str> = filtered.iter().map(|a| a["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["c"]);
    }

    #[test]
    fn earliest_rate_limited_picks_the_soonest_future() {
        let now = 10_000;
        let accounts = vec![
            json!({"rateLimitedUntil": iso_from_ms(now + 9_000)}),
            json!({"rateLimitedUntil": iso_from_ms(now + 2_000)}),
            json!({"rateLimitedUntil": iso_from_ms(now - 2_000)}),
            json!({}),
        ];
        assert_eq!(
            get_earliest_rate_limited_until(&accounts, now),
            Some(iso_from_ms(now + 2_000))
        );
    }

    #[test]
    fn expired_locks_are_listed_for_lazy_cleanup() {
        let now = 10_000;
        let conn = json!({
            "modelLock_a": iso_from_ms(now - 1),
            "modelLock_b": iso_from_ms(now + 1_000),
            "modelLock_c": Value::Null,
            "testStatus": "active",
        });
        let mut expired = expired_model_locks(&conn, now);
        expired.sort();
        assert_eq!(expired, vec!["modelLock_a", "modelLock_c"]);
    }
}
