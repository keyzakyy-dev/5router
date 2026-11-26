//! Port of the pure helpers in `open-sse/services/usage/minimax.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `getMiniMaxField(model, snake, camel)` | [`get_field`] |
//! | `getMiniMaxModelName(model)` | [`model_name`] |
//! | `formatMiniMaxQuotaName(model)` | [`format_quota_name`] |
//! | `getMiniMaxProvidedPercent(...)` | [`provided_percent`] |
//! | `getMiniMaxSessionTotal` / `getMiniMaxWeeklyTotal` | [`session_total`] / [`weekly_total`] |
//! | `hasMiniMaxQuota(model)` | [`has_quota`] |
//! | `getMiniMaxResetAt(...)` | [`reset_at`] |
//! | `buildMiniMaxQuota(...)` | [`build_quota`] |
//! | `providedPercentage(...)` | [`provided_percentage`] |
//! | `addMiniMaxQuota(...)` | [`add_quota`] |
//!
//! **Not ported:** `getMiniMaxUsage` — `proxyAwareFetch` and the URL table.
//!
//! # Fidelity
//!
//! - `getMiniMaxField` reads `snake ?? camel ?? null`, so `0` and `""` win.
//! - `getMiniMaxModelName` is `String(x || "").trim()`: a non-string field is
//!   stringified (`5` → `"5"`), a falsy one becomes `""`.
//! - `formatMiniMaxQuotaName` returns `"M-series"` for the two wildcard names,
//!   otherwise hyphen/underscore runs become spaces, runs of spaces collapse,
//!   every word is capitalised, then `to`/`TTS`/`HD` are fixed up.
//! - `getMiniMaxResetAt` reads `capturedAtMs` from the caller (never the clock);
//!   a positive `remains_ms` wins over the parsed `ends_at`.
//! - `buildMiniMaxQuota` keeps `used`/`total`/`remaining` exact: with
//!   `countMeansRemaining` the count is *remaining*, otherwise it is *used*.

use serde_json::{json, Map, Value};

use js_number_core::js_to_number;

use crate::reset_at_value;

/// `getMiniMaxField(model, snakeKey, camelKey)` — the first non-nullish value.
pub fn get_field<'a>(model: Option<&'a Value>, snake: &str, camel: &str) -> Option<&'a Value> {
    let model = model?;
    if !model.is_object() {
        return None;
    }
    model
        .get(snake)
        .filter(|value| !value.is_null())
        .or_else(|| model.get(camel).filter(|value| !value.is_null()))
}

/// `getMiniMaxModelName(model)`.
pub fn model_name(model: Option<&Value>) -> String {
    let raw = get_field(model, "model_name", "modelName");
    let text = match raw {
        Some(value) if js_truthy(value) => js_string(value),
        _ => String::new(),
    };
    text.trim().to_string()
}

/// `formatMiniMaxQuotaName(model)`.
pub fn format_quota_name(model: Option<&Value>) -> String {
    let raw = model_name(model);
    if raw.is_empty() {
        return "MiniMax".to_string();
    }
    if raw == "MiniMax-M*" || raw == "general" {
        return "M-series".to_string();
    }
    // `/[_-]+/g` → " ", then `/\s+/g` → " ", trim, capitalise, fix ups.
    let spaced: String = {
        let mut out = String::with_capacity(raw.len());
        let mut in_separator = false;
        for ch in raw.chars() {
            if ch == '-' || ch == '_' {
                in_separator = true;
                continue;
            }
            if in_separator {
                out.push(' ');
                in_separator = false;
            }
            out.push(ch);
        }
        if in_separator {
            out.push(' ');
        }
        out
    };
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let titled = title_case(&collapsed);
    // `\bTo\b` / `\bTts\b` / `\bHd\b` — word-bounded, so a leading or
    // trailing word matches too.
    replace_word(
        &replace_word(&replace_word(&titled, "To", "to"), "Tts", "TTS"),
        "Hd",
        "HD",
    )
}

/// `\b\w` upper-casing; the fix-ups below are word-bounded, so a leading or
/// trailing match matters too.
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

/// Replace `from` only where it sits on word boundaries.
fn replace_word(text: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(from) {
        let before_ok = index == 0
            || !rest[..index]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = index + from.len();
        let after_ok = after == rest.len()
            || !rest[after..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if before_ok && after_ok {
            out.push_str(&rest[..index]);
            out.push_str(to);
            rest = &rest[after..];
        } else {
            out.push_str(&rest[..after]);
            rest = &rest[after..];
        }
    }
    out.push_str(rest);
    out
}

/// `getMiniMaxProvidedPercent(model, snake, camel)` — clamped to `0..=100`.
pub fn provided_percent(model: Option<&Value>, snake: &str, camel: &str) -> Option<f64> {
    let raw = get_field(model, snake, camel)?;
    let number = js_to_number(raw);
    if !number.is_finite() {
        return None;
    }
    Some(number.clamp(0.0, 100.0))
}

/// `getMiniMaxSessionTotal(model)`.
pub fn session_total(model: Option<&Value>) -> f64 {
    total_of(
        model,
        "current_interval_total_count",
        "currentIntervalTotalCount",
    )
}

/// `getMiniMaxWeeklyTotal(model)`.
pub fn weekly_total(model: Option<&Value>) -> f64 {
    total_of(
        model,
        "current_weekly_total_count",
        "currentWeeklyTotalCount",
    )
}

fn total_of(model: Option<&Value>, snake: &str, camel: &str) -> f64 {
    let raw = get_field(model, snake, camel);
    // `Number(x) || 0`, then `Math.max(0, …)`.
    let number = match raw {
        Some(value) => js_to_number(value),
        None => 0.0,
    };
    let number = if number == 0.0 || number.is_nan() {
        0.0
    } else {
        number
    };
    number.max(0.0)
}

/// `hasMiniMaxQuota(model)`.
pub fn has_quota(model: Option<&Value>) -> bool {
    if session_total(model) > 0.0 || weekly_total(model) > 0.0 {
        return true;
    }
    provided_percent(
        model,
        "current_interval_remaining_percent",
        "currentIntervalRemainingPercent",
    )
    .is_some()
        || provided_percent(
            model,
            "current_weekly_remaining_percent",
            "currentWeeklyRemainingPercent",
        )
        .is_some()
}

/// `getMiniMaxResetAt(model, capturedAtMs, …)`.
///
/// A positive `remains_ms` is added to the caller-supplied `captured_at_ms`.
pub fn reset_at(
    model: Option<&Value>,
    captured_at_ms: i64,
    remains_snake: &str,
    remains_camel: &str,
    end_snake: &str,
    end_camel: &str,
) -> Value {
    let remains = get_field(model, remains_snake, remains_camel);
    let remains_ms = match remains {
        Some(value) => {
            let number = js_to_number(value);
            if number == 0.0 || number.is_nan() {
                0.0
            } else {
                number
            }
        }
        None => 0.0,
    };
    if remains_ms > 0.0 {
        // `new Date(capturedAtMs + remainsMs).toISOString()`
        return js_date_core::iso_from_millis(captured_at_ms as f64 + remains_ms)
            .map(Value::String)
            .unwrap_or(Value::Null);
    }
    reset_at_value(get_field(model, end_snake, end_camel))
}

/// `providedPercentage(provided, remaining, total)`.
pub fn provided_percentage(provided: Option<f64>, remaining: f64, total: f64) -> f64 {
    if let Some(provided) = provided.filter(|v| v.is_finite()) {
        return provided.clamp(0.0, 100.0);
    }
    if total > 0.0 {
        ((remaining / total) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    }
}

/// `buildMiniMaxQuota(total, count, resetAt, countMeansRemaining, providedPercent)`.
pub fn build_quota(
    total: f64,
    count: f64,
    reset_at: Option<&Value>,
    count_means_remaining: bool,
    provided_percent: Option<f64>,
) -> Value {
    let safe_total = total.max(0.0);
    let used = if count_means_remaining {
        (safe_total - count).max(0.0)
    } else {
        count.max(0.0).min(safe_total)
    };
    let remaining = (safe_total - used).max(0.0);
    let remaining_percentage = provided_percentage(provided_percent, remaining, safe_total);

    let mut out = Map::new();
    out.insert("used".into(), number_value(used));
    out.insert("total".into(), number_value(safe_total));
    out.insert("remaining".into(), number_value(remaining));
    out.insert(
        "remainingPercentage".into(),
        number_value(remaining_percentage),
    );
    out.insert("resetAt".into(), reset_at.cloned().unwrap_or(Value::Null));
    out.insert("unlimited".into(), json!(false));
    Value::Object(out)
}

/// `addMiniMaxQuota(quotas, key, model, getTotal, …)`.
///
/// Mutates `quotas` exactly as the source does; a bucket with neither a total
/// nor a provided percent writes nothing.
#[allow(clippy::too_many_arguments)]
pub fn add_quota(
    quotas: &mut Map<String, Value>,
    key: &str,
    model: Option<&Value>,
    total: f64,
    count_snake: &str,
    count_camel: &str,
    percent_snake: &str,
    percent_camel: &str,
    reset_args: (i64, &str, &str, &str, &str),
    count_means_remaining: bool,
) {
    let provided = provided_percent(model, percent_snake, percent_camel);
    if total <= 0.0 && provided.is_none() {
        return;
    }

    let count = match get_field(model, count_snake, count_camel) {
        Some(value) => {
            let number = js_to_number(value);
            let number = if number == 0.0 || number.is_nan() {
                0.0
            } else {
                number
            };
            number.max(0.0)
        }
        None => 0.0,
    };

    let mut effective_total = total;
    let mut effective_count = count;
    if total <= 0.0 {
        // M-series bucket: percent-only. The synthetic count must match the
        // `countMeansRemaining` semantics or the UI flips the bar.
        effective_total = 100.0;
        let pct = provided.unwrap_or(0.0);
        effective_count = if count_means_remaining {
            js_round(effective_total * (pct / 100.0))
        } else {
            js_round(effective_total * (1.0 - pct / 100.0))
        };
    }

    let (captured_at_ms, remains_snake, remains_camel, end_snake, end_camel) = reset_args;
    let reset = reset_at(
        model,
        captured_at_ms,
        remains_snake,
        remains_camel,
        end_snake,
        end_camel,
    );
    quotas.insert(
        key.to_string(),
        build_quota(
            effective_total,
            effective_count,
            Some(&reset),
            count_means_remaining,
            provided,
        ),
    );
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

/// The pure quota-building loop inside `getMiniMaxUsage`.
///
/// Takes the already-filtered `quotaModels` and the caller's `captured_at_ms`;
/// the fetch, the auth classification and the fallback retry stay in JS.
///
/// Returns `None` where the source returns its "Unable to extract quota usage."
/// message (every key suppressed), else the `quotas` map.
pub fn model_quotas(
    quota_models: &[Value],
    captured_at_ms: i64,
    count_means_remaining: bool,
) -> Option<Map<String, Value>> {
    let mut quotas = Map::new();
    for model in quota_models {
        let display_name = format_quota_name(Some(model));
        add_quota(
            &mut quotas,
            &format!("{display_name} (5h)"),
            Some(model),
            session_total(Some(model)),
            "current_interval_usage_count",
            "currentIntervalUsageCount",
            "current_interval_remaining_percent",
            "currentIntervalRemainingPercent",
            (
                captured_at_ms,
                "remains_time",
                "remainsTime",
                "end_time",
                "endTime",
            ),
            count_means_remaining,
        );
        add_quota(
            &mut quotas,
            &format!("{display_name} (7d)"),
            Some(model),
            weekly_total(Some(model)),
            "current_weekly_usage_count",
            "currentWeeklyUsageCount",
            "current_weekly_remaining_percent",
            "currentWeeklyRemainingPercent",
            (
                captured_at_ms,
                "weekly_remains_time",
                "weeklyRemainsTime",
                "weekly_end_time",
                "weeklyEndTime",
            ),
            count_means_remaining,
        );
    }
    if quotas.is_empty() {
        None
    } else {
        Some(quotas)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values measured from the live source via
    // `tests/compat/usage-report-crosscheck.mjs`.

    #[test]
    fn the_model_loop_builds_both_windows() {
        let models = vec![json!({
            "model_name": "general",
            "current_interval_total_count": 100,
            "current_interval_usage_count": 30,
            "current_weekly_total_count": 100,
            "current_weekly_usage_count": 50
        })];
        let quotas = model_quotas(&models, 1_700_000_000_000, true).unwrap();
        assert_eq!(quotas["M-series (5h)"]["used"], json!(70));
        assert_eq!(quotas["M-series (7d)"]["used"], json!(50));
        // A model that produces no rows at all yields `None`.
        assert!(model_quotas(&[json!({})], 0, false).is_none());
        assert!(model_quotas(&[], 0, false).is_none());
    }

    #[test]
    fn names_become_series_labels_or_title_cased() {
        for model in [
            json!(null),
            json!(5),
            json!("x"),
            json!({}),
            json!({"model_name": "  "}),
        ] {
            assert_eq!(format_quota_name(Some(&model)), "MiniMax", "{model}");
        }
        assert_eq!(
            format_quota_name(Some(&json!({"model_name": "MiniMax-M*"}))),
            "M-series"
        );
        assert_eq!(
            format_quota_name(Some(&json!({"modelName": "general"}))),
            "M-series"
        );
        assert_eq!(
            format_quota_name(Some(&json!({"model_name": "minimax_tts-hd"}))),
            "Minimax TTS HD"
        );
        assert_eq!(model_name(Some(&json!({"model_name": 5}))), "5");
    }

    #[test]
    fn provided_percent_clamps_and_rejects_non_numbers() {
        let pct = |value: Value| {
            provided_percent(
                Some(&json!({"current_interval_remaining_percent": value})),
                "current_interval_remaining_percent",
                "currentIntervalRemainingPercent",
            )
        };
        assert_eq!(pct(json!(75)), Some(75.0));
        assert_eq!(pct(json!(150)), Some(100.0));
        assert_eq!(pct(json!(-5)), Some(0.0));
        assert_eq!(pct(json!("60")), Some(60.0));
        assert_eq!(pct(json!("abc")), None);
        assert_eq!(pct(json!(null)), None);
    }

    #[test]
    fn quota_presence_needs_a_total_or_a_percent() {
        assert!(has_quota(Some(
            &json!({"current_interval_total_count": 100})
        )));
        assert!(has_quota(Some(&json!({"currentIntervalTotalCount": 100}))));
        assert!(has_quota(Some(
            &json!({"current_interval_remaining_percent": 75})
        )));
        assert!(!has_quota(Some(
            &json!({"current_interval_total_count": 0})
        )));
        assert!(!has_quota(None));
    }

    #[test]
    fn the_reset_prefers_remains_ms_and_injects_the_capture_time() {
        let captured = 1_700_000_000_000i64;
        assert_eq!(
            reset_at(
                Some(&json!({"remains_ms": 60_000})),
                captured,
                "remains_ms",
                "remainsMs",
                "ends_at",
                "endsAt"
            ),
            json!("2023-11-14T22:14:20.000Z")
        );
        assert_eq!(
            reset_at(
                Some(&json!({"ends_at": 1_800_000_000})),
                captured,
                "remains_ms",
                "remainsMs",
                "ends_at",
                "endsAt"
            ),
            json!("2027-01-15T08:00:00.000Z")
        );
    }

    #[test]
    fn build_quota_honours_count_means_remaining() {
        let quota = |total: f64, count: f64, cmr: bool, pct: Option<f64>| {
            build_quota(total, count, None, cmr, pct)
        };
        // Count as used.
        let used = quota(100.0, 30.0, false, None);
        assert_eq!(used["used"], json!(30));
        assert_eq!(used["remaining"], json!(70));
        assert_eq!(used["remainingPercentage"], json!(70));
        // Count as remaining.
        let remaining = quota(100.0, 30.0, true, None);
        assert_eq!(remaining["used"], json!(70));
        assert_eq!(remaining["remaining"], json!(30));
        // A provided percent wins over the computed one.
        assert_eq!(
            quota(100.0, 0.0, false, Some(75.0))["remainingPercentage"],
            json!(75)
        );
        // Counts are clamped to the total.
        assert_eq!(quota(100.0, 150.0, false, None)["used"], json!(100));
    }

    #[test]
    fn add_quota_normalises_a_percent_only_bucket() {
        let mut quotas = Map::new();
        add_quota(
            &mut quotas,
            "m_series",
            Some(&json!({"current_interval_remaining_percent": 75})),
            0.0,
            "current_interval_used_count",
            "currentIntervalUsedCount",
            "current_interval_remaining_percent",
            "currentIntervalRemainingPercent",
            (1_700_000_000_000, "a", "b", "c", "d"),
            false,
        );
        let row = &quotas["m_series"];
        assert_eq!(row["total"], json!(100));
        assert_eq!(row["remaining"], json!(75));
        assert_eq!(row["remainingPercentage"], json!(75));

        // A bucket with neither total nor percent writes nothing.
        let mut empty = Map::new();
        add_quota(
            &mut empty,
            "none",
            Some(&json!({})),
            0.0,
            "a",
            "b",
            "c",
            "d",
            (0, "e", "f", "g", "h"),
            false,
        );
        assert!(empty.is_empty());
    }
}
