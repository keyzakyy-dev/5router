//! `open-sse/services/usage/zed.js` — one GET to `cloud.zed.dev/client/users/me`
//! with the `"{userId} {accessToken}"` authorization form, shaped by
//! [`usage_report_core::zed_quota::parse_authenticated_user_usage`].

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;

use super::{credential, fetch, psd, RequestSpec};

/// `getZedUsage(accessToken, providerSpecificData, proxyOptions)`.
pub async fn get_zed_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(token) = credential(connection, "accessToken") else {
        return serde_json::json!({
            "message": "Zed access token not available. Re-connect Zed to view quota."
        });
    };
    let token = token.trim();
    let psd = psd(connection);
    let Some(user_id) = psd
        .get("userId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return serde_json::json!({
            "message": "Zed credential is missing user id. Re-connect Zed to view quota."
        });
    };
    let Some(url) = super::usage_url("zed", "url") else {
        return serde_json::json!({
            "message": "Zed error: usage endpoint is not configured"
        });
    };

    // `buildZedUserAuthHeader` — the scheme-less `"{userId} {token}"` form.
    let mut spec = RequestSpec::get(url)
        .header("Accept", "application/json")
        .header("Authorization", format!("{user_id} {token}"));
    if let Some(system_id) = psd
        .get("systemId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        spec = spec.header("x-zed-system-id", system_id);
    }

    let Some(fetched) = fetch(state, proxy, spec).await else {
        return serde_json::json!({
            "message": "Zed error: Failed to fetch quota"
        });
    };

    if fetched.status == 401 || fetched.status == 403 {
        return serde_json::json!({
            "message": "Zed authentication failed. Sign in again from the dashboard or Zed editor."
        });
    }
    if !fetched.ok {
        // `fetchJson` throws with the vendor's own error text.
        let message = fetched
            .body
            .as_ref()
            .and_then(|body| {
                body.get("message")
                    .filter(|v| super::js_truthy(v))
                    .or_else(|| {
                        body.pointer("/error/message")
                            .filter(|v| super::js_truthy(v))
                    })
                    .or_else(|| body.get("error").filter(|v| super::js_truthy(v)))
            })
            .map(super::js_string)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| {
                if fetched.text.is_empty() {
                    format!("HTTP {}", fetched.status)
                } else {
                    fetched.text.clone()
                }
            });
        return serde_json::json!({ "message": format!("Zed error: {message}") });
    }

    usage_report_core::zed_quota::parse_authenticated_user_usage(fetched.body.as_ref())
}
