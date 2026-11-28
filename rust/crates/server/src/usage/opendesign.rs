//! `open-sse/services/usage/opendesign.js` — `getOpenDesignUsage`.
//!
//! The control-plane key lives in `providerSpecificData.opendesignControlKey`;
//! the connection's `apiKey` stays the runtime `sk-amr` key the chat lane sends.
//!
//! Hops: (workspace list, unless pinned) → `billing/preflight` ‖
//! `wallet/balance`.
//!
//! # Security notes
//!
//! * A Control Key can see several workspaces (a team key). The source refuses
//!   to guess rather than render another account's spend, and this port keeps
//!   that refusal: more than one visible workspace without a pinned
//!   `opendesignWorkspaceId` is an error, never `items[0]`.
//! * Every reply's `workspaceId` is compared against the one in the header; a
//!   mismatch is treated as a failure, so a stale header cannot show another
//!   workspace's numbers.
//! * The control key is never logged or returned.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::state::AppState;

use super::{fetch, psd, RequestSpec};
use usage_report_core::workspace_matches;

const API_BASE: &str = "https://amr-api.open-design.ai/api/v1";
const PLAN: &str = "OpenDesign Go";
const REQUEST_TIMEOUT_MS: u64 = 10_000;
const MISSING_CONTROL_KEY_MESSAGE: &str = "OpenDesign Go: control key not configured. Paste the Control Key (vela_ctrl_...) into the OpenDesign provider settings; the runtime key sk-amr cannot read quota.";

/// `authHeaders(controlKey, workspaceId)`.
fn auth_headers(control_key: &str) -> Vec<(String, String)> {
    vec![
        (
            "Authorization".into(),
            format!("Bearer {}", control_key.trim()),
        ),
        ("accept".into(), "application/json".into()),
    ]
}

/// One GET with the 10 s deadline, reduced to an outcome instead of a throw.
struct Hop {
    ok: bool,
    body: Option<Value>,
    error: Option<String>,
}

async fn get_json(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    url: &str,
    control_key: &str,
    workspace_id: Option<&str>,
) -> Hop {
    let mut spec = RequestSpec::get(url).timeout_ms(REQUEST_TIMEOUT_MS);
    for (name, value) in auth_headers(control_key) {
        spec = spec.header(name, value);
    }
    if let Some(workspace_id) = workspace_id {
        spec = spec.header("x-vela-workspace-id", workspace_id);
    }
    let Some(fetched) = fetch(state, proxy, spec).await else {
        return Hop {
            ok: false,
            body: None,
            error: Some("request failed".into()),
        };
    };
    if !fetched.ok {
        let suffix = if fetched.text.is_empty() {
            String::new()
        } else {
            format!(": {}", fetched.text.chars().take(120).collect::<String>())
        };
        return Hop {
            ok: false,
            body: None,
            error: Some(format!("HTTP {}{suffix}", fetched.status)),
        };
    }
    match fetched.body.filter(|v| v.is_object()) {
        Some(body) => Hop {
            ok: true,
            body: Some(body),
            error: None,
        },
        None => Hop {
            ok: false,
            body: None,
            error: Some("response was not JSON".into()),
        },
    }
}

/// `resolveWorkspaceId(controlKey, psd)`.
async fn resolve_workspace_id(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    control_key: &str,
    psd: &Value,
) -> Result<String, String> {
    if let Some(pinned) = psd
        .get("opendesignWorkspaceId")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(pinned.trim().to_string());
    }
    let hop = get_json(
        state,
        proxy,
        &format!("{API_BASE}/workspaces"),
        control_key,
        None,
    )
    .await;
    if !hop.ok {
        return Err(hop.error.unwrap_or_else(|| "request failed".into()));
    }
    let ids: Vec<String> = hop
        .body
        .as_ref()
        .and_then(|body| body.get("items"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("workspaceId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default();
    match ids.len() {
        0 => Err("no workspace found for this Control Key".to_string()),
        1 => Ok(ids.into_iter().next().unwrap()),
        count => Err(format!(
            "This Control Key sees {count} workspaces ({}). Pick the account's workspace in the provider settings (providerSpecificData.opendesignWorkspaceId) so another workspace's quota is not shown here.",
            ids.join(", ")
        )),
    }
}

/// `getOpenDesignUsage(ctx)`.
pub async fn get_opendesign_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let psd = psd(connection);
    let Some(control_key) = psd
        .get("opendesignControlKey")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return json!({ "plan": PLAN, "message": MISSING_CONTROL_KEY_MESSAGE });
    };
    let control_key = control_key.trim();

    let workspace_id = match resolve_workspace_id(state, proxy, control_key, &psd).await {
        Ok(id) => id,
        Err(error) => {
            return json!({
                "plan": PLAN,
                "message": format!(
                    "Unable to resolve the OpenDesign workspace: {error}. Check the Control Key (vela_ctrl_...) or set workspaceId manually."
                ),
            })
        }
    };

    let encoded: String = {
        // `encodeURIComponent(workspaceId)`
        let mut out = String::with_capacity(workspace_id.len());
        for byte in workspace_id.bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'!'
                | b'~'
                | b'*'
                | b'\''
                | b'('
                | b')' => out.push(byte as char),
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
        out
    };
    let preflight_url = format!("{API_BASE}/workspaces/{encoded}/billing/preflight");
    let balance_url = format!("{API_BASE}/workspaces/{encoded}/wallet/balance");

    // Two independent reads: one service being down must not hide the other.
    let (preflight, balance) = tokio::join!(
        get_json(
            state,
            proxy,
            &preflight_url,
            control_key,
            Some(&workspace_id)
        ),
        get_json(state, proxy, &balance_url, control_key, Some(&workspace_id)),
    );

    let mut quotas = Map::new();
    let mut errors: Vec<String> = Vec::new();

    if !preflight.ok {
        errors.push(format!(
            "preflight: {}",
            preflight.error.unwrap_or_default()
        ));
    } else if !workspace_matches(preflight.body.as_ref(), &workspace_id) {
        errors.push("preflight: workspaceId mismatch".into());
    } else if let Some(map) = usage_report_core::plan_quotas(preflight.body.as_ref())
        .as_object()
        .cloned()
    {
        for (key, value) in map {
            quotas.insert(key, value);
        }
    }

    if !balance.ok {
        errors.push(format!("wallet: {}", balance.error.unwrap_or_default()));
    } else if !workspace_matches(balance.body.as_ref(), &workspace_id) {
        errors.push("wallet: workspaceId mismatch".into());
    } else if let Some(quota) = usage_report_core::balance_quota(balance.body.as_ref()) {
        quotas.insert("Balance ($)".into(), quota);
    }

    let row_count = quotas.len();
    if row_count == 0 && errors.len() >= 2 {
        return json!({
            "plan": PLAN,
            "message": format!("Could not read OpenDesign Go quota — {}", errors.join("; ")),
        });
    }
    if row_count == 0 {
        let tail = if errors.is_empty() {
            String::new()
        } else {
            format!(" ({})", errors.join("; "))
        };
        return json!({
            "plan": PLAN,
            "message": format!(
                "OpenDesign Go is connected but this account reports no quota{tail}."
            ),
            "quotas": {},
        });
    }
    json!({ "plan": PLAN, "quotas": Value::Object(quotas) })
}
