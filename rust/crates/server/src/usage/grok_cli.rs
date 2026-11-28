//! `open-sse/services/usage/grok-cli.js` — billing + user profile in parallel,
//! with the gRPC-web weekly-pool fallback when REST reports no allotment.
//!
//! Shaping: [`usage_report_core::grok_cli_billing::parse_grok_cli_billing`].
//!
//! The gRPC hop is a `POST` of a 5-byte empty frame to
//! `GetGrokCreditsConfig`; its reply is decoded by the protobuf frame reader in
//! [`usage_report_core::grok_cli_billing`]'s companion decoder.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;
use usage_report_core::grok_cli_billing::parse_grok_cli_billing;

use super::{credential, fetch, psd, registry_headers, RequestSpec};

/// The gRPC-web weekly-pool endpoint (fixed vendor constant).
const GRPC_CREDITS_URL: &str = "https://grok.com/grok_api_v2.GrokBuildBilling/GetGrokCreditsConfig";
/// Empty gRPC-web request frame (flag 0 + length 0).
const GRPC_WEB_EMPTY_REQUEST_FRAME: [u8; 5] = [0, 0, 0, 0, 0];

/// `buildGrokCliHeaders(accessToken, psd)`.
fn build_headers(token: &str, psd: &Value) -> RequestSpec<'static> {
    let mut spec = RequestSpec {
        method: reqwest::Method::GET,
        url: String::new(),
        headers: Vec::new(),
        body: None,
        timeout: None,
        _marker: std::marker::PhantomData,
    };
    let mut pairs = vec![
        ("Authorization".to_string(), format!("Bearer {token}")),
        ("Accept".to_string(), "application/json".to_string()),
        ("x-xai-token-auth".to_string(), "xai-grok-cli".to_string()),
    ];
    for (name, value) in registry_headers("grok-cli") {
        // The registry's `x-grok-client-identifier`/`-version` are the CLI
        // build the transport advertises; the source re-adds the same values
        // from its config module.
        if pairs.iter().any(|(existing, _)| existing == &name) {
            continue;
        }
        pairs.push((name, value));
    }
    pairs.push(("x-grok-client-mode".into(), "headless".into()));
    if let Some(email) = psd
        .get("email")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        pairs.push(("x-email".into(), email.to_string()));
    }
    if let Some(user_id) = psd
        .get("userId")
        .or_else(|| psd.get("principalId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        pairs.push(("x-userid".into(), user_id.to_string()));
    }
    spec.headers = pairs;
    spec
}

/// `planFromAccessToken(accessToken)` — the JWT `tier` claim as a label.
fn plan_from_access_token(token: &str) -> String {
    let Some(payload) = token.split('.').nth(1) else {
        return String::new();
    };
    let Some(decoded) = base64_url_decode(payload) else {
        return String::new();
    };
    let Ok(value) = serde_json::from_slice::<Value>(&decoded) else {
        return String::new();
    };
    match value.get("tier").and_then(Value::as_i64) {
        Some(0) => "Free".into(),
        Some(1) => "SuperGrok".into(),
        Some(2) => "X Basic".into(),
        Some(3) => "X Premium".into(),
        Some(4) => "X Premium Plus".into(),
        Some(5) => "SuperGrok Heavy".into(),
        Some(6) => "SuperGrok Lite".into(),
        _ => String::new(),
    }
}

/// `Buffer.from(value, "base64url")` for the JWT payload segment.
fn base64_url_decode(input: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(input)
        .ok()
}

/// `getGrokCliUsage(accessToken, psd, proxyOptions)`.
pub async fn get_grok_cli_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(token) = credential(connection, "accessToken") else {
        return json!({ "message": "Grok CLI access token not available." });
    };
    let psd = psd(connection);
    let usage = super::usage_block("grok-cli");
    let billing_url = usage
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("https://cli-chat-proxy.grok.com/v1/billing?format=credits");
    let user_url = usage
        .get("userUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://cli-chat-proxy.grok.com/v1/user?include=subscription");

    let headers = build_headers(token, &psd);
    let billing_future = fetch(
        state,
        proxy,
        RequestSpec {
            url: billing_url.to_string(),
            ..headers.clone()
        },
    );
    let user_future = fetch(
        state,
        proxy,
        RequestSpec {
            url: user_url.to_string(),
            ..headers
        },
    );
    let (billing, user) = tokio::join!(billing_future, user_future);

    let Some(billing) = billing else {
        return json!({ "message": "Grok CLI usage error: network error" });
    };
    if billing.status == 401 || billing.status == 403 {
        return json!({ "message": "Grok CLI authentication expired. Please re-authorize." });
    }
    if !billing.ok {
        let suffix = if billing.text.is_empty() {
            String::new()
        } else {
            format!(": {}", billing.text.chars().take(200).collect::<String>())
        };
        return json!({
            "message": format!("Grok CLI billing API error ({}){suffix}", billing.status),
        });
    }
    let Some(billing_body) = billing.body.as_ref() else {
        return json!({ "message": "Grok CLI billing response was not JSON." });
    };
    let user_body = user.filter(|f| f.ok).and_then(|f| f.body);

    let mut parsed = parse_grok_cli_billing(Some(billing_body), user_body.as_ref());
    let from_token = plan_from_access_token(token);
    if !from_token.is_empty() {
        if let Some(object) = parsed.as_object_mut() {
            object.insert("plan".into(), json!(from_token));
        }
    }

    let empty_quotas = parsed
        .get("quotas")
        .and_then(Value::as_object)
        .is_none_or(|map| map.is_empty());
    if empty_quotas {
        // Paid SuperGrok often reports cap=0 over REST; the shared weekly pool
        // is only visible on the gRPC-web endpoint.
        if let Some(quotas) = grpc_weekly_quota(state, token).await {
            return json!({
                "plan": parsed.get("plan").cloned().unwrap_or(json!("Grok Build")),
                "quotas": quotas,
            });
        }
        let subscription_access =
            parsed.get("subscriptionAccess").and_then(Value::as_bool) == Some(true);
        return json!({
            "plan": parsed.get("plan").cloned().unwrap_or(json!("Grok Build")),
            "message": if subscription_access {
                "Subscription access is active; Grok does not expose a numeric included quota."
            } else {
                "Grok Build connected, but no credit allotment was returned. Free promo may be exhausted."
            },
            "quotas": {},
        });
    }

    json!({
        "plan": parsed.get("plan").cloned().unwrap_or(json!("Grok Build")),
        "quotas": parsed.get("quotas").cloned().unwrap_or(json!({})),
    })
}

/// `fetchGrokCliCreditsConfig` + `quotasFromGrpcCredits`, fail-open.
///
/// The reply is a binary gRPC-web frame, so it must be fetched as bytes — the
/// shared text transport would mangle it.
async fn grpc_weekly_quota(state: &Arc<AppState>, token: &str) -> Option<Value> {
    let mut spec = RequestSpec::post(GRPC_CREDITS_URL)
        .bearer(token)
        .header("Content-Type", "application/grpc-web+proto")
        .header("X-Grpc-Web", "1")
        .header("Accept", "application/grpc-web+proto");
    spec.body = Some(GRPC_WEB_EMPTY_REQUEST_FRAME.to_vec());
    let url = super::resolve_host_override(&spec.url);
    let mut req = state
        .http
        .request(spec.method, &url)
        .timeout(std::time::Duration::from_secs(20));
    for (name, value) in &spec.headers {
        req = req.header(name.as_str(), value.as_str());
    }
    let res = req.body(spec.body.unwrap_or_default()).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let bytes = res.bytes().await.ok()?;
    let decoded = grok_quota_frame_core::decode_grok_credits_frame(&bytes)?;
    // `quotasFromGrpcCredits`: a finite `percentUsed` is required.
    let percent_used = decoded.get("percentUsed").and_then(Value::as_f64)?;
    if !percent_used.is_finite() {
        return None;
    }
    // `Math.round(Math.max(0, Math.min(100, percentUsed)))`
    let used = (percent_used.clamp(0.0, 100.0) + 0.5).floor();
    let reset_at = decoded
        .get("resetAt")
        .filter(|v| super::js_truthy(v))
        .cloned();
    let mut quotas = serde_json::Map::new();
    quotas.insert(
        "Weekly SuperGrok".into(),
        usage_report_core::grok_cli_billing::make_quota(
            Some(&json!(used)),
            Some(&json!(100)),
            reset_at.as_ref(),
            false,
        ),
    );
    Some(Value::Object(quotas))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_tier_labels_match_the_source_table() {
        let make = |tier: i64| {
            let payload = serde_json::json!({ "tier": tier }).to_string();
            use base64::Engine;
            let encoded =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
            plan_from_access_token(&format!("x.{encoded}.y"))
        };
        assert_eq!(make(0), "Free");
        assert_eq!(make(1), "SuperGrok");
        assert_eq!(make(5), "SuperGrok Heavy");
        assert_eq!(make(9), "");
        assert_eq!(plan_from_access_token("not-a-jwt"), "");
    }
}
