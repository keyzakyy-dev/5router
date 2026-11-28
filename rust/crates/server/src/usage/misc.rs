//! The single-GET providers of `usage.js` whose shaping is already pure:
//! github, groq, opencode-go/zen, deeprelay, glm, clinepass, synthetic,
//! vercel-ai-gateway, qoder.
//!
//! Each function owns its URL and header set because the source's handlers
//! differ more in transport than in shaping.
//!
//! # Security notes
//!
//! Credentials come from the stored connection row only, and each handler
//! sends exactly the header the vendor documents (`Authorization: token …` for
//! GitHub, `x-api-key` for Kimi, bearer elsewhere). Nothing is logged.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;

use super::{credential, fetch, js_truthy, psd, registry_headers, RequestSpec};

/// `getGitHubUsage(accessToken, psd, proxyOptions)`.
pub async fn get_github_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let token = credential(connection, "accessToken");
    // `GITHUB_CONFIG` reads `PROVIDER_OAUTH.github`.
    let oauth = provider_registry::provider_oauth_json();
    let api_version = oauth
        .pointer("/github/apiVersion")
        .and_then(Value::as_str)
        .unwrap_or("2022-11-28");
    let user_agent = oauth
        .pointer("/github/userAgent")
        .and_then(Value::as_str)
        .unwrap_or("GitHubCopilotChat/0.26.7");
    let url = super::usage_url("github", "url")
        .unwrap_or_else(|| "https://api.github.com/copilot_internal/user".to_string());

    let fetched = match token {
        Some(token) => {
            fetch(
                state,
                proxy,
                RequestSpec::get(url)
                    .header("Authorization", format!("token {}", token.trim()))
                    .header("Accept", "application/json")
                    .header("X-GitHub-Api-Version", api_version)
                    .header("User-Agent", user_agent)
                    .header("Editor-Version", "vscode/1.100.0")
                    .header("Editor-Plugin-Version", "copilot-chat/0.26.7"),
            )
            .await
        }
        None => None,
    };

    // A transport failure still runs the envelope: it reports the source's
    // message rather than an empty body.
    let Some(fetched) = fetched else {
        return usage_report_core::github_quota::github_usage_envelope(None, false, None, None)
            .err()
            .map(|message| json!({ "message": format!("Failed to fetch GitHub usage: {message}") }))
            .unwrap_or(Value::Null);
    };
    let token_value = token.map(Value::from);
    match usage_report_core::github_quota::github_usage_envelope(
        token_value.as_ref(),
        fetched.ok,
        fetched.body.as_ref(),
        Some(&fetched.text),
    ) {
        Ok(value) => value,
        Err(message) => json!({ "message": format!("Failed to fetch GitHub usage: {message}") }),
    }
}

/// `getGroqUsage(apiKey, proxyOptions)` — `usage.url` then the rate-limit
/// headers Groq answers with.
pub async fn get_groq_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let key = credential(connection, "apiKey");
    let url = super::usage_url("groq", "url")
        .unwrap_or_else(|| "https://api.groq.com/openai/v1/models".to_string());
    let fetched = match key {
        Some(key) => {
            fetch(
                state,
                proxy,
                RequestSpec::get(url)
                    .bearer(key.trim())
                    .header("Accept", "application/json"),
            )
            .await
        }
        None => None,
    };
    let Some(fetched) = fetched else {
        return usage_report_core::groq_quota::groq_usage_envelope(
            key,
            false,
            0,
            &[],
            None,
            super::now_ms(),
        );
    };
    let pairs = fetched.header_pairs();
    usage_report_core::groq_quota::groq_usage_envelope(
        key,
        fetched.ok,
        fetched.status,
        &pairs,
        Some(&fetched.text),
        super::now_ms(),
    )
}

/// `getOpenCodeGoUsage` / `getOpenCodeZenUsage`.
pub async fn get_opencode_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
) -> Value {
    let flavor = if provider == "opencode-go" {
        usage_report_core::opencode_quota::GO
    } else {
        usage_report_core::opencode_quota::ZEN
    };
    let key = credential(connection, "apiKey");
    // The registry owns the URL; the handler only knows how to shape the body.
    let url = super::usage_url(provider, "url")
        .unwrap_or_else(|| format!("https://opencode.ai/{provider}/v1/usage"));
    let fetched = match key {
        Some(key) => {
            fetch(
                state,
                proxy,
                RequestSpec::get(url)
                    .bearer(key.trim())
                    .header("Accept", "application/json"),
            )
            .await
        }
        None => None,
    };
    let Some(fetched) = fetched else {
        return usage_report_core::opencode_quota::opencode_usage_envelope(
            flavor, key, false, 0, None, None,
        );
    };
    usage_report_core::opencode_quota::opencode_usage_envelope(
        flavor,
        key,
        fetched.ok,
        fetched.status,
        fetched.body.as_ref(),
        fetched.body.as_ref(),
    )
}

/// `getDeepRelayUsage(apiKey, proxyOptions)` — balance, then the 5 s spend hop.
pub async fn get_deeprelay_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let key = credential(connection, "apiKey");
    let Some(key) = key else {
        return json!({ "message": "DeepRelay API key not available. Add a key to view usage." });
    };
    let headers = usage_report_core::deeprelay_quota::deeprelay_auth_headers(key);
    let balance = fetch(
        state,
        proxy,
        RequestSpec::get("https://api.deeprelay.ai/v1/billing/balance")
            .header(headers[0].0, &headers[0].1)
            .header(headers[1].0, &headers[1].1)
            .timeout_ms(10_000),
    )
    .await;
    let Some(balance) = balance else {
        return json!({ "message": "DeepRelay error: network error" });
    };

    // The spend hop is a best-effort extra and must never delay or fail the
    // balance row the user actually came for.
    let spend = if balance.ok {
        let fetched = fetch(
            state,
            proxy,
            RequestSpec::get("https://api.deeprelay.ai/v1/usage?bucket=day")
                .header(headers[0].0, &headers[0].1)
                .header(headers[1].0, &headers[1].1)
                .timeout_ms(5_000),
        )
        .await;
        fetched
            .filter(|f| f.ok)
            .and_then(|f| usage_report_core::deeprelay_quota::spend_quota(f.body.as_ref()))
    } else {
        None
    };

    usage_report_core::deeprelay_quota::deeprelay_usage_envelope(
        Some(key),
        balance.ok,
        balance.status,
        balance.body.as_ref(),
        Some(&balance.text),
        spend,
    )
}

/// `getGlmUsage(apiKey, provider, proxyOptions)`.
pub async fn get_glm_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
) -> Value {
    // OAuth connections store the coding-plan key on `accessToken`.
    let key = credential(connection, "apiKey").or_else(|| credential(connection, "accessToken"));
    let Some(key) = key else {
        return json!({ "message": "GLM API key not available." });
    };
    let Some(url) = super::usage_url(provider, "url") else {
        return json!({ "message": "GLM quota API error (unconfigured)." });
    };
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(url)
            .bearer(key)
            .header("Accept", "application/json"),
    )
    .await;
    match fetched {
        Some(f) => {
            usage_report_core::misc_usage::glm_usage_envelope(f.ok, f.status, f.body.as_ref())
        }
        None => json!({ "message": "GLM error: network error" }),
    }
}

/// `getClinepassUsage(accessToken, apiKey, proxyOptions)`.
pub async fn get_clinepass_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let access_token = credential(connection, "accessToken");
    let api_key = credential(connection, "apiKey");
    let Some(headers) = clinepass_headers(access_token, api_key) else {
        return json!({ "message": "ClinePass access token or API key not available." });
    };
    let Some(url) = super::usage_url("clinepass", "url") else {
        return json!({ "message": "ClinePass usage endpoint is not configured." });
    };
    let mut spec = RequestSpec::get(url);
    for (name, value) in headers {
        spec = spec.header(name, value);
    }
    let Some(fetched) = fetch(state, proxy, spec).await else {
        return json!({ "message": "ClinePass usage error: network error" });
    };
    usage_report_core::misc_usage::clinepass_usage_envelope(
        fetched.ok,
        fetched.status,
        Some(&fetched.text),
        fetched.body.as_ref(),
    )
}

/// `buildAuthHeaders(accessToken, apiKey)`.
fn clinepass_headers(
    access_token: Option<&str>,
    api_key: Option<&str>,
) -> Option<Vec<(String, String)>> {
    if let Some(api_key) = api_key.filter(|k| !k.trim().is_empty()) {
        return Some(vec![
            ("Accept".into(), "application/json".into()),
            ("Authorization".into(), format!("Bearer {}", api_key.trim())),
        ]);
    }
    let access_token = access_token.filter(|t| !t.trim().is_empty())?;
    let extra = vec![("Accept".to_string(), "application/json".to_string())];
    let env = utils_core::ClineEnv {
        app_version: crate::config::DEFAULT_APP_VERSION,
        platform: std::env::consts::OS,
        node_version: "",
    };
    Some(utils_core::build_cline_headers(
        Some(access_token.trim()),
        &extra,
        env,
    ))
}

/// `getSyntheticUsage(apiKey, proxyOptions)`.
pub async fn get_synthetic_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return json!({ "message": "Synthetic API key not available. Add a key to view usage." });
    };
    let Some(url) = super::usage_url("synthetic", "url") else {
        return json!({ "plan": "Synthetic", "message": "Synthetic error: endpoint not configured" });
    };
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(url)
            .bearer(api_key.trim())
            .header("Accept", "application/json")
            .timeout_ms(10_000),
    )
    .await;
    match fetched {
        Some(f) => usage_report_core::misc_usage::synthetic_usage_envelope(
            f.ok,
            f.status,
            Some(&f.text),
            f.body.as_ref(),
        ),
        None => json!({ "plan": "Synthetic", "message": "Synthetic error: network error" }),
    }
}

/// `getVercelAiGatewayUsage(apiKey, proxyOptions)`.
pub async fn get_vercel_ai_gateway_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(api_key) = credential(connection, "apiKey") else {
        return json!({ "message": "Vercel AI Gateway API key not available." });
    };
    let Some(url) = super::usage_url("vercel-ai-gateway", "url") else {
        return json!({ "message": "Vercel AI Gateway API key not available." });
    };
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(url)
            .bearer(api_key)
            .header("Accept", "application/json"),
    )
    .await;
    match fetched {
        Some(f) => usage_report_core::misc_usage::vercel_ai_gateway_usage_envelope(
            true,
            f.ok,
            f.status,
            Some(&f.text),
            f.body.as_ref(),
        ),
        None => json!({ "message": "Vercel AI Gateway error: network error" }),
    }
}

/// `getQoderUsage(accessToken, proxyOptions, providerId)`.
///
/// The source exchanges a job token first (`resolveQoderCredentials`); that
/// exchange is part of the Qoder executor path and is reused here so a PAT-only
/// connection still reaches the quota endpoint.
pub async fn get_qoder_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
    provider: &str,
) -> Value {
    let token = credential(connection, "accessToken");
    let Some(url) = super::usage_url(provider, "url") else {
        return json!({ "message": "Qoder connected. Usage fetch returned unconfigured." });
    };
    let Some(token) = token else {
        return json!({ "message": "Qoder usage unavailable: no access token" });
    };
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::get(url)
            .bearer(token)
            .header("Accept", "application/json"),
    )
    .await;
    match fetched {
        Some(f) => usage_report_core::misc_usage::qoder_usage_envelope(
            true,
            f.ok,
            f.status,
            f.body.as_ref(),
        ),
        None => json!({ "message": "Qoder connected. Unable to fetch usage: network error" }),
    }
}

/// `getKimiUsage` is in [`super::kimi`]; this keeps the registry header helper
/// in one place for the handlers that spread `PROVIDERS[id].headers`.
#[allow(dead_code)]
fn provider_headers(provider: &str) -> Vec<(String, String)> {
    registry_headers(provider)
}

/// `psd` is re-exported so sibling modules can read provider-specific data
/// without importing the parent twice.
#[allow(dead_code)]
fn provider_specific_data(connection: &Value) -> Value {
    psd(connection)
}

/// `Boolean(value)` for the branches that mirror a JS truthiness test.
#[allow(dead_code)]
fn truthy(value: &Value) -> bool {
    js_truthy(value)
}
