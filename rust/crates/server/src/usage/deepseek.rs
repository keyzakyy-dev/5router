//! `open-sse/services/usage/deepseek.js` — `GET api.deepseek.com/user/balance`.
//!
//! The endpoint is a fixed vendor constant (the registry has no `usage` block for
//! deepseek); the shaping is
//! [`usage_report_core::codebuddy_quota::deepseek_usage_envelope`].

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;

use super::{credential, fetch, RequestSpec};

const BALANCE_URL: &str = "https://api.deepseek.com/user/balance";

/// `getDeepseekUsage(apiKey, proxyOptions)`.
pub async fn get_deepseek_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return serde_json::json!({
            "message": "DeepSeek API key not available. Add a key to view usage."
        });
    };
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(BALANCE_URL)
            .bearer(api_key.trim())
            .header("Content-Type", "application/json")
            .header("Accept", "application/json"),
    )
    .await;

    match fetched {
        Some(f) => usage_report_core::codebuddy_quota::deepseek_usage_envelope(
            true,
            f.ok,
            f.status,
            f.body.as_ref(),
            Some(&f.text),
        ),
        None => serde_json::json!({
            "message": "DeepSeek error: network error"
        }),
    }
}
