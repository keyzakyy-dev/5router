//! `open-sse/services/usage/codebuddy-cn.js` — one POST to the Tencent billing
//! endpoint, shaped by
//! [`usage_report_core::codebuddy_quota::codebuddy_usage_envelope`].

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;

use super::{credential, fetch, registry_headers, RequestSpec};

/// `getCodeBuddyUsage(providerId, accessToken, apiKey, …)`.
pub async fn get_codebuddy_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
) -> Value {
    let token = credential(connection, "accessToken").or_else(|| credential(connection, "apiKey"));
    let Some(token) = token else {
        return serde_json::json!({
            "message": format!("CodeBuddy ({provider}) credential not available.")
        });
    };
    let Some(url) = super::usage_url(provider, "url") else {
        return serde_json::json!({
            "message": format!("CodeBuddy ({provider}) credential not available.")
        });
    };

    let mut spec = RequestSpec::post(url).bearer(token.trim());
    // `{...PROVIDERS[id].headers, Authorization, Content-Type, Accept}` — the
    // registry headers first so the three below win.
    for (name, value) in registry_headers(provider) {
        if name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("content-type")
            || name.eq_ignore_ascii_case("accept")
        {
            continue;
        }
        spec = spec.header(name, value);
    }
    spec = spec
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    let fetched = fetch(
        state,
        proxy,
        RequestSpec {
            body: Some(b"{}".to_vec()),
            ..spec
        },
    )
    .await;

    match fetched {
        Some(f) => usage_report_core::codebuddy_quota::codebuddy_usage_envelope(
            provider,
            true,
            f.ok,
            f.status,
            f.body.as_ref(),
        ),
        None => serde_json::json!({
            "message": format!("CodeBuddy ({provider}) error: network error")
        }),
    }
}
