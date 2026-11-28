//! `open-sse/services/usage/kimi.js` — `GET api.kimi.com/coding/v1/usages`, with
//! the API key preferred over the OAuth token (`x-api-key` vs bearer).
//!
//! Shaping: [`usage_report_core::kimi_quota::usage_envelope`].

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;

use super::{credential, fetch, RequestSpec};

/// The vendor endpoint the handler pins (the registry has no `usage` block).
const USAGE_URL: &str = "https://api.kimi.com/coding/v1/usages";

/// `getKimiUsage(accessToken, apiKey, proxyOptions, psd)`.
pub async fn get_kimi_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let api_key = credential(connection, "apiKey");
    let token = credential(connection, "accessToken");
    let (header_name, header_value) = match (api_key, token) {
        (Some(key), _) => ("x-api-key", key.trim().to_string()),
        (None, Some(token)) => ("Authorization", format!("Bearer {}", token.trim())),
        (None, None) => {
            return json!({ "message": "Kimi access token or API key not available." });
        }
    };

    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(USAGE_URL)
            .header(header_name, header_value)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json"),
    )
    .await;
    let Some(fetched) = fetched else {
        // The source's `catch` reports a connected account, not a plan row.
        return json!({
            "message": "Kimi Coding connected. Unable to fetch usage: network error"
        });
    };
    usage_report_core::kimi_quota::usage_envelope(fetched.ok, fetched.status, &fetched.text)
}
