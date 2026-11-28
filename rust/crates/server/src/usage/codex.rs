//! `open-sse/services/usage/codex.js` — `getCodexUsage` transport.
//!
//! One GET to `usage.url` (`chatgpt.com/backend-api/wham/usage`). The shaping is
//! [`usage_report_core::codex_usage::codex_usage_envelope`].

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;
use usage_report_core::codex_usage::codex_usage_envelope;

use super::{credential, fetch, RequestSpec};

/// `getCodexUsage(accessToken, proxyOptions)`.
pub async fn get_codex_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(url) = super::usage_url("codex", "url") else {
        return serde_json::json!({
            "message": "Codex connected. Usage API temporarily unavailable (unconfigured)."
        });
    };
    let token = credential(connection, "accessToken");
    let fetched = match token {
        Some(token) => {
            fetch(
                state,
                proxy,
                RequestSpec::get(url)
                    .bearer(token.trim())
                    .header("Accept", "application/json"),
            )
            .await
        }
        None => None,
    };
    match fetched {
        Some(f) => codex_usage_envelope(f.ok, f.status, f.body.as_ref()),
        // The source's `catch` re-throws a wrapped message; the route turns any
        // handler error into `{ error }` with a 500. No token is the common
        // realistic cause, and the transport error is the other.
        None if token.is_none() => serde_json::json!({
            "message": "Codex connected. Usage API temporarily unavailable (no access token)."
        }),
        None => serde_json::json!({
            "message": "Failed to fetch Codex usage: network error"
        }),
    }
}
