//! `usage/misc.js`'s `getOllamaUsage` — three hops:
//!
//! 1. `GET /api/usage` (required).
//! 2. `POST /api/me` (best-effort plan label).
//! 3. `GET /api/balance` — **only** when hop 1 produced no window rows.
//!
//! Shaping: [`usage_report_core::ollama_envelope::ollama_usage_envelope`].

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;

use super::{credential, fetch, js_truthy, RequestSpec};

const USAGE_URL: &str = "https://ollama.com/api/usage";
const ME_URL: &str = "https://ollama.com/api/me";
const BALANCE_URL: &str = "https://ollama.com/api/balance";

/// `getOllamaUsage(apiKey, providerSpecificData, proxyOptions)`.
pub async fn get_ollama_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return json!({ "message": "Ollama Cloud API key not available." });
    };

    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(USAGE_URL)
            .bearer(api_key)
            .header("Accept", "application/json"),
    )
    .await;
    let Some(fetched) = fetched else {
        return json!({ "message": "Ollama Cloud error: network error" });
    };
    if fetched.status == 401 || fetched.status == 403 {
        return json!({ "message": "Ollama Cloud API key invalid or expired." });
    }
    if !fetched.ok {
        return json!({
            "message": format!("Ollama Cloud usage API error ({}).", fetched.status)
        });
    }
    let Some(usage_data) = fetched.body.clone() else {
        return json!({ "message": "Ollama Cloud usage response was not JSON." });
    };

    // Best-effort plan label; a failed `/api/me` leaves the default label.
    let me = fetch(
        state,
        proxy,
        RequestSpec::post(ME_URL)
            .bearer(api_key)
            .header("Accept", "application/json")
            .header("Content-Length", "0"),
    )
    .await
    .filter(|f| f.ok)
    .and_then(|f| f.body);

    let plan_raw = me
        .as_ref()
        .and_then(|m| m.get("Plan"))
        .filter(|v| js_truthy(v))
        .cloned();
    let monthly_reset_at = usage_report_core::ollama_envelope::ollama_monthly_reset_at(
        plan_raw.as_ref(),
        me.as_ref().and_then(|m| m.get("CreatedAt")),
        me.as_ref()
            .and_then(|m| m.get("CreatedAt"))
            .and_then(|v| v.as_str())
            .and_then(parse_rfc3339_ms),
        super::now_ms_i64(),
    );
    let monthly_reset_at = monthly_reset_at.map(Value::String).unwrap_or(Value::Null);

    // Hop 3 only when the usage body carried no window rows.
    let has_windows = usage_report_core::ollama_envelope::ollama_window_quotas(
        usage_data
            .get("limits")
            .filter(|limits| js_truthy(limits) && limits.is_object()),
        Some(&monthly_reset_at),
    )
    .is_empty();
    let balance = if has_windows {
        fetch(
            state,
            proxy,
            RequestSpec::get(BALANCE_URL)
                .bearer(api_key)
                .header("Accept", "application/json"),
        )
        .await
        .filter(|f| f.ok)
        .and_then(|f| f.body)
    } else {
        None
    };

    usage_report_core::ollama_envelope::ollama_usage_envelope(
        Some(&usage_data),
        me.as_ref(),
        balance.as_ref(),
        Some(&monthly_reset_at),
    )
}

/// `new Date(iso).getTime()` for the `CreatedAt` the signup-month loop needs.
///
/// `parseResetTime` normalises the value to a `toISOString` string first, and
/// that shape is what [`error_core::parse_iso8601_ms`] reads.
fn parse_rfc3339_ms(value: &str) -> Option<i64> {
    let iso = usage_models_core::parse_reset_time(Some(&json!(value)))?;
    error_core::parse_iso8601_ms(&iso)
}

#[cfg(test)]
mod tests {
    #[test]
    fn reset_instant_parsing_is_available() {
        // The helper exists and is total; the shape is exercised end-to-end by
        // the loopback test.
        assert!(super::parse_rfc3339_ms("2026-01-02T03:04:05Z").is_some());
        assert!(super::parse_rfc3339_ms("not a date").is_none());
    }
}
