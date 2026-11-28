//! `open-sse/services/usage/cursor.js` — `getCursorUsage` transport.
//!
//! Three DashboardService calls, in the source's order:
//!
//! 1. `POST GetCurrentPeriodUsage` (always) — plan spend + on-demand rows.
//! 2. `GET /auth/usage` — **only** when step 1 produced no row.
//! 3. `POST GetPlanInfo` — only when a row exists, and fail-open.
//!
//! The headers come from [`cursor_checksum_core::build_cursor_headers`], the
//! same builder the chat executor uses, so the usage call carries the identical
//! IDE identity.

use std::sync::Arc;

use serde_json::Value;

use crate::state::AppState;
use cursor_checksum_core::{build_cursor_headers, CursorHeaderEnv};
use usage_report_core::cursor_quota::{cursor_usage_envelope, period_quotas};

use super::{credential, fetch, psd, RequestSpec};

/// `getCursorUsage(accessToken, providerSpecificData, proxyOptions)`.
pub async fn get_cursor_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(token) = credential(connection, "accessToken") else {
        return serde_json::json!({
            "message": "Cursor access token not available. Reconnect Cursor to view quota."
        });
    };
    let token = token.trim();
    let psd = psd(connection);
    let machine_id = psd
        .get("machineId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());

    let Some(period_url) = super::usage_url("cursor", "url") else {
        return serde_json::json!({
            "message": "Cursor usage endpoint is not configured."
        });
    };
    let headers = connect_json_headers(token, machine_id);

    let Some(period) = fetch(
        state,
        proxy,
        RequestSpec::post(period_url)
            .with_headers(headers)
            .json_body(&serde_json::json!({})),
    )
    .await
    else {
        return serde_json::json!({
            "message": "Cursor error: network error"
        });
    };

    if period.status == 401 || period.status == 403 {
        return cursor_usage_envelope(period.view(), None, None, Some(&period.text));
    }

    // Step 2 runs only when the period reply produced no rows — decided before
    // the call so the transport does not fetch a body it will discard.
    let needs_auth = period_quotas(period.view()).is_empty();
    let auth = match (needs_auth, super::usage_url("cursor", "authUsageUrl")) {
        (true, Some(url)) => {
            let bearer = match token.split_once("::") {
                Some((_, tail)) => tail,
                None => token,
            };
            fetch(
                state,
                proxy,
                RequestSpec::get(url)
                    .bearer(bearer)
                    .header("Accept", "application/json"),
            )
            .await
        }
        _ => None,
    };

    // Step 3: the plan label, fail-open, and only when a row exists.
    let plan_name = if period_quotas(period.view()).is_empty() {
        None
    } else {
        match super::usage_url("cursor", "planInfoUrl") {
            Some(url) => match fetch(
                state,
                proxy,
                RequestSpec::post(url)
                    .with_headers(connect_json_headers(token, machine_id))
                    .json_body(&serde_json::json!({})),
            )
            .await
            {
                Some(reply) if reply.ok => reply
                    .body
                    .as_ref()
                    .and_then(|body| body.pointer("/planInfo/planName").cloned()),
                _ => None,
            },
            None => None,
        }
    };

    cursor_usage_envelope(
        period.view(),
        auth.as_ref().map(|reply| reply.view()),
        plan_name.as_ref(),
        Some(&period.text),
    )
}

/// `connectJsonHeaders(accessToken, machineId)`.
fn connect_json_headers(token: &str, machine_id: Option<&str>) -> Vec<(String, String)> {
    let mut headers = build_cursor_headers(
        token,
        machine_id,
        true,
        CursorHeaderEnv {
            platform: platform::OS_RAW,
            arch: std::env::consts::ARCH,
            timezone: "",
            now_ms: super::now_ms_i64(),
            uuids: [db_repos::new_id(), db_repos::new_id(), db_repos::new_id()],
        },
    );
    // The source spreads `buildCursorHeaders` then overrides both content
    // headers (`content-type` is already there; the value changes).
    headers.retain(|(name, _)| name != "content-type" && name != "accept");
    headers.push(("content-type".into(), "application/json".into()));
    headers.push(("accept".into(), "application/json".into()));
    headers
}

/// `process.platform` as the header builder sees it.
mod platform {
    pub const OS_RAW: &str = if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
}
