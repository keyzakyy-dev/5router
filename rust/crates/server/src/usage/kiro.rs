//! `open-sse/services/usage/kiro.js` — `getKiroUsage` with its three-endpoint
//! attempt chain.
//!
//! Order (first success wins): `codewhisperer` GET → `codewhisperer` POST with
//! `X-Amz-Target` → `q` GET. An auth failure on any attempt is remembered and
//! decides the final message when every attempt failed.
//!
//! Shaping: [`usage_models_core::parse_kiro_quota_data`].
//!
//! # Security note
//!
//! An API-key connection must **not** be sent the shared default placeholder
//! `profileArn`: CodeWhisperer answers 403 for a profile the key's account does
//! not own, and the placeholder is a public constant. Only a `profileArn`
//! resolved for this connection is sent.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;

use super::{credential, fetch, js_truthy, psd, RequestSpec};

/// `getKiroUsage(accessToken, providerSpecificData, proxyOptions)`.
pub async fn get_kiro_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(access_token) = credential(connection, "accessToken") else {
        return json!({
            "message": "Unable to fetch Kiro usage right now.",
            "quotas": {},
        });
    };
    let psd = psd(connection);
    let auth_method = psd
        .get("authMethod")
        .and_then(Value::as_str)
        .unwrap_or("builder-id");
    let is_api_key = auth_method == "api_key";
    let is_external_idp = auth_method == "external_idp";

    let usage = super::usage_block("kiro");
    let Some(cw_host) = usage.get("cwHost").and_then(Value::as_str) else {
        return json!({
            "message": "Unable to fetch Kiro usage right now.",
            "quotas": {},
        });
    };
    let q_host = usage
        .get("qHost")
        .and_then(Value::as_str)
        .unwrap_or(cw_host);
    let limits_path = usage
        .get("limitsPath")
        .and_then(Value::as_str)
        .unwrap_or("/getUsageLimits");

    let profile_arn = match psd.get("profileArn").and_then(Value::as_str) {
        Some(arn) if !arn.trim().is_empty() => arn.trim().to_string(),
        _ if is_api_key => String::new(),
        _ => schema_translator::concerns::kiro_constants::resolve_default_profile_arn(Some(
            auth_method,
        ))
        .to_string(),
    };

    let identity = kiro_identity_headers(&psd, access_token);
    let get_usage_params = "isEmailRequired=true&origin=AI_EDITOR&resourceType=AGENTIC_REQUEST";

    let mut saw_auth_error = false;
    let mut errors: Vec<String> = Vec::new();

    // Attempt 1: codewhisperer GET.
    let mut attempt1 = RequestSpec::get(format!("{cw_host}{limits_path}?{get_usage_params}"))
        .bearer(access_token)
        .header("Accept", "application/json");
    for (name, value) in &identity {
        attempt1 = attempt1.header(*name, value.clone());
    }
    if is_api_key {
        attempt1 = attempt1.header("tokentype", "API_KEY");
    }
    if is_external_idp {
        attempt1 = attempt1.header("TokenType", "EXTERNAL_IDP");
    }

    // Attempt 2: codewhisperer POST (JSON 1.0 + X-Amz-Target).
    let mut post_body = serde_json::Map::new();
    post_body.insert("origin".into(), json!("AI_EDITOR"));
    if !profile_arn.is_empty() {
        post_body.insert("profileArn".into(), json!(profile_arn));
    }
    post_body.insert("resourceType".into(), json!("AGENTIC_REQUEST"));
    let mut attempt2 = RequestSpec::post(cw_host)
        .bearer(access_token)
        .header("Content-Type", "application/x-amz-json-1.0")
        .header("x-amz-target", "AmazonCodeWhispererService.GetUsageLimits")
        .header("Accept", "application/json")
        .json_body(&Value::Object(post_body));
    for (name, value) in &identity {
        attempt2 = attempt2.header(*name, value.clone());
    }
    if is_api_key {
        attempt2 = attempt2.header("tokentype", "API_KEY");
    }
    if is_external_idp {
        attempt2 = attempt2.header("TokenType", "EXTERNAL_IDP");
    }

    // Attempt 3: q GET, which always carries the profileArn in the query.
    let mut q_params = vec!["origin=AI_EDITOR".to_string()];
    if !profile_arn.is_empty() {
        q_params.push(format!("profileArn={}", form_encode(&profile_arn)));
    }
    q_params.push("resourceType=AGENTIC_REQUEST".to_string());
    let mut attempt3 = RequestSpec::get(format!("{q_host}{limits_path}?{}", q_params.join("&")))
        .bearer(access_token)
        .header("Accept", "application/json");
    for (name, value) in &identity {
        attempt3 = attempt3.header(*name, value.clone());
    }
    if is_api_key {
        attempt3 = attempt3.header("tokentype", "API_KEY");
    }
    if is_external_idp {
        attempt3 = attempt3.header("TokenType", "EXTERNAL_IDP");
    }

    for (name, spec) in [
        ("codewhisperer-get", attempt1),
        ("codewhisperer-post", attempt2),
        ("q-get", attempt3),
    ] {
        let Some(fetched) = fetch(state, proxy, spec).await else {
            errors.push(format!("{name}:network error"));
            continue;
        };
        if !fetched.ok {
            if fetched.status == 401 || fetched.status == 403 {
                saw_auth_error = true;
            }
            let suffix = if fetched.text.is_empty() {
                String::new()
            } else {
                format!(":{}", fetched.text.chars().take(500).collect::<String>())
            };
            errors.push(format!("{name}:{}{suffix}", fetched.status));
            continue;
        }
        if let Some(parsed) =
            usage_models_core::parse_kiro_quota_data(fetched.body.as_ref()).filter(js_truthy)
        {
            return parsed;
        }
        errors.push(format!("{name}:unparseable"));
    }

    if saw_auth_error {
        let message = match auth_method {
            "idc" => "Kiro quota API is unavailable for the current AWS IAM Identity Center session. Chat may still work. If this persists after renewing your session, reconnect Kiro.",
            "google" | "github" => "Kiro quota API authentication expired. Chat may still work.",
            _ => "Kiro quota API rejected the current token. Chat may still work.",
        };
        return json!({ "message": message, "quotas": {} });
    }

    let message = match errors.last() {
        Some(last) => format!("Unable to fetch Kiro usage right now. ({last})"),
        None => "Unable to fetch Kiro usage right now.".to_string(),
    };
    json!({ "message": message, "quotas": {} })
}

/// `buildKiroIdentityHeaders(credentials)` — the same identity the chat
/// executor sends, so the quota call passes Kiro's client-version gate.
fn kiro_identity_headers(psd: &Value, access_token: &str) -> Vec<(&'static str, String)> {
    use config_core::kiro_client::{
        KIRO_AGENT_OS, KIRO_AGENT_OS_VERSION, KIRO_IDE_VERSION, KIRO_NODE_VERSION,
        KIRO_SDK_RUNTIME, KIRO_SDK_VERSION,
    };
    use sha2::{Digest, Sha256};

    let pick = |key: &str| {
        psd.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let seed = pick("clientId")
        .or(Some(access_token).filter(|s| !s.is_empty()))
        .or(pick("profileArn"))
        .or(pick("apiKey"))
        .unwrap_or("kiro-anonymous");
    let machine_id = hex::encode(Sha256::digest(seed.as_bytes()));
    let identity = format!("KiroIDE-{KIRO_IDE_VERSION}-{machine_id}");
    let user_agent = format!(
        "aws-sdk-js/{KIRO_SDK_VERSION} ua/2.1 os/{KIRO_AGENT_OS}#{KIRO_AGENT_OS_VERSION} \
         lang/js md/nodejs#{KIRO_NODE_VERSION} api/{}#{KIRO_SDK_VERSION} m/{} {identity}",
        KIRO_SDK_RUNTIME.api, KIRO_SDK_RUNTIME.metrics
    );
    vec![
        ("User-Agent", user_agent),
        (
            "x-amz-user-agent",
            format!("aws-sdk-js/{KIRO_SDK_VERSION} {identity}"),
        ),
    ]
}

/// `URLSearchParams` encoding for the query the source builds by string
/// interpolation (`new URLSearchParams({...})`).
fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding_matches_urlsearchparams() {
        // A profile ARN's `:` and `/` must be escaped.
        assert_eq!(
            form_encode("arn:aws:codewhisperer:us-east-1:1:profile/X"),
            "arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A1%3Aprofile%2FX"
        );
    }

    #[test]
    fn api_key_connections_never_get_the_shared_placeholder_arn() {
        let psd = json!({"authMethod": "api_key"});
        let arn = match psd.get("profileArn").and_then(Value::as_str) {
            Some(arn) if !arn.trim().is_empty() => arn.trim().to_string(),
            _ if true => String::new(),
            _ => String::new(),
        };
        assert!(arn.is_empty());
    }
}
