//! `open-sse/services/usage/google.js` — the Gemini CLI and Antigravity lanes.
//!
//! | handler | hops |
//! |---|---|
//! | `getGeminiUsage` | (loadCodeAssist, when no stored project id) → `retrieveUserQuota` |
//! | `getAntigravityUsage` | `loadCodeAssist` → `fetchAvailableModels` → weekly summary (best-effort) |
//!
//! Shaping: [`usage_report_core::gemini_bucket_quota`],
//! [`usage_report_core::antigravity_model_quota`],
//! [`usage_report_core::parse_weekly_quota_summary`].
//!
//! # Security note
//!
//! Every endpoint is the fixed `cloudcode-pa.googleapis.com` host with the
//! connection's own OAuth token, and the project id is a vendor identifier, not
//! a URL. No request target comes from the request body.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::state::AppState;

use super::{credential, fetch, js_truthy, RequestSpec};

/// `fetchWithTimeout(..., 10000)`.
const TIMEOUT_MS: u64 = 10_000;
/// `WEEKLY_CACHE_TTL_MS`.
const WEEKLY_CACHE_TTL_MS: Duration = Duration::from_secs(180);

/// `weeklyCache` of `antigravity-weekly.js`, keyed by `token::project`.
#[derive(Default)]
pub struct WeeklyCache {
    entries: std::sync::Mutex<HashMap<String, (Value, Instant)>>,
}

impl WeeklyCache {
    fn get(&self, key: &str) -> Option<Value> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.get(key) {
            Some((value, expires_at)) if *expires_at > Instant::now() => Some(value.clone()),
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    fn put(&self, key: &str, value: Value) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key.to_string(),
                (value, Instant::now() + WEEKLY_CACHE_TTL_MS),
            );
    }
}

/// `CLIENT_METADATA` from `config/appConstants.js`.
fn client_metadata() -> Value {
    json!({
        "ideType": 9,
        "platform": platform_enum(),
        "pluginType": 2,
    })
}

/// `clientMetadata.platform` — the numeric host enum the vendor expects.
fn platform_enum() -> i64 {
    if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            2
        } else {
            1
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "aarch64") {
            4
        } else {
            3
        }
    } else if cfg!(windows) {
        5
    } else {
        0
    }
}

/// `ANTIGRAVITY_IDE_USER_AGENT` / `ANTIGRAVITY_IDE_VERSION`.
fn antigravity_user_agent() -> String {
    provider_registry::provider_config("antigravity")
        .and_then(|cfg| {
            cfg.pointer("/headers/User-Agent")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "antigravity/hub/2.33.0 darwin/arm64".to_string())
}

/// `ANTIGRAVITY_IDE_VERSION` — the `2.33.0` in the user agent.
fn antigravity_version() -> String {
    antigravity_user_agent()
        .strip_prefix("antigravity/hub/")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or("2.33.0")
        .to_string()
}

/// `normalizeCloudCodeProjectId(project)`.
fn normalize_project_id(project: Option<&Value>) -> Option<String> {
    match project {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Some(Value::Object(_)) => project
            .and_then(|p| p.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// `getGeminiUsage(accessToken, providerDataWithProjectId, proxyOptions)`.
pub async fn get_gemini_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(token) = credential(connection, "accessToken") else {
        return json!({
            "plan": "Free",
            "message": "Gemini CLI access token not available."
        });
    };
    // The route hands this handler `providerDataWithProjectId`.
    let project_from_connection = connection.get("projectId").filter(|v| js_truthy(v));
    let mut project_id = normalize_project_id(
        super::psd(connection)
            .get("projectId")
            .or(project_from_connection),
    );
    let mut plan = "Free".to_string();

    if project_id.is_none() {
        let sub_info = gemini_subscription_info(state, proxy, token).await;
        project_id = normalize_project_id(
            sub_info
                .as_ref()
                .and_then(|info| info.get("cloudaicompanionProject")),
        );
        if let Some(name) = sub_info
            .as_ref()
            .and_then(|info| info.pointer("/currentTier/name"))
            .filter(|v| js_truthy(v))
        {
            plan = super::js_string(name);
        }
    }

    let Some(project_id) = project_id else {
        return json!({
            "plan": plan,
            "message": "Gemini CLI project ID not available. Reconnect Gemini CLI, or configure a Google Cloud project with Gemini Code Assist access before checking quota.",
        });
    };

    let Some(url) = super::usage_url("gemini-cli", "quotaUrl") else {
        return json!({
            "plan": plan,
            "message": "Gemini CLI error: quota endpoint is not configured",
        });
    };
    let Some(fetched) = fetch(
        state,
        proxy,
        RequestSpec::post(url)
            .bearer(token)
            .header("Content-Type", "application/json")
            .json_body(&json!({ "project": project_id }))
            .timeout_ms(TIMEOUT_MS),
    )
    .await
    else {
        return json!({ "message": "Gemini CLI error: network error" });
    };
    if !fetched.ok {
        return json!({
            "plan": plan,
            "message": format!("Gemini CLI quota error ({}).", fetched.status),
        });
    }

    let mut quotas = Map::new();
    if let Some(buckets) = fetched
        .body
        .as_ref()
        .and_then(|b| b.get("buckets"))
        .and_then(Value::as_array)
    {
        for bucket in buckets {
            let Some(model_id) = bucket.get("modelId").filter(|v| js_truthy(v)) else {
                continue;
            };
            if bucket
                .get("remainingFraction")
                .filter(|v| !v.is_null())
                .is_none()
            {
                continue;
            }
            let mut row = usage_report_core::gemini_bucket_quota(bucket.get("remainingFraction"));
            if let Some(object) = row.as_object_mut() {
                object.insert(
                    "resetAt".into(),
                    usage_models_core::parse_reset_time(bucket.get("resetTime"))
                        .map(Value::String)
                        .unwrap_or(Value::Null),
                );
            }
            quotas.insert(super::js_string(model_id), row);
        }
    }

    json!({ "plan": plan, "quotas": Value::Object(quotas) })
}

/// `getGeminiSubscriptionInfo` — `loadCodeAssist`, fail-open.
async fn gemini_subscription_info(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    token: &str,
) -> Option<Value> {
    let url = super::usage_url("gemini-cli", "loadCodeAssistUrl")?;
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::post(url)
            .bearer(token)
            .header("Content-Type", "application/json")
            .json_body(&json!({ "metadata": client_metadata() }))
            .timeout_ms(TIMEOUT_MS),
    )
    .await?;
    if !fetched.ok {
        return None;
    }
    fetched.body
}

/// `getAntigravityUsage(accessToken, providerSpecificData, proxyOptions)`.
pub async fn get_antigravity_usage(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    connection: &Value,
) -> Value {
    let Some(token) = credential(connection, "accessToken") else {
        return json!({ "message": "Antigravity error: no access token" });
    };
    let subscription_info = antigravity_subscription_info(state, proxy, token).await;
    let project_id = subscription_info
        .as_ref()
        .and_then(|info| info.get("cloudaicompanionProject"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let Some(url) = super::usage_url("antigravity", "quotaApiUrl") else {
        return json!({
            "message": "Antigravity error: quota endpoint is not configured"
        });
    };
    let body = match &project_id {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    let Some(fetched) = fetch(
        state,
        proxy,
        RequestSpec::post(url)
            .bearer(token)
            .header("User-Agent", antigravity_user_agent())
            .header("Content-Type", "application/json")
            .header("X-Client-Name", "antigravity")
            .header("X-Client-Version", antigravity_version())
            .json_body(&body)
            .timeout_ms(TIMEOUT_MS),
    )
    .await
    else {
        return json!({ "message": "Antigravity error: network error" });
    };

    if fetched.status == 403 {
        return json!({
            "message": "Antigravity quota API access forbidden. Chat may still work.",
            "quotas": {},
        });
    }
    if fetched.status == 401 {
        return json!({
            "message": "Antigravity quota API authentication expired. Chat may still work.",
            "quotas": {},
        });
    }
    if !fetched.ok {
        return json!({
            "message": format!("Antigravity error: Antigravity API error: {}", fetched.status)
        });
    }

    let mut quotas = Map::new();
    // Free-tier accounts only get the weekly overlay; their per-model rows are
    // misleading (`fetchAvailableModels` reports the weekly window per model).
    let paid_tier = subscription_info
        .as_ref()
        .and_then(|info| info.pointer("/paidTier/id"))
        .and_then(Value::as_str);
    let is_free_tier = paid_tier.is_none() || paid_tier == Some("free-tier");

    if !is_free_tier {
        if let Some(models) = fetched.body.as_ref().and_then(|b| b.get("models")) {
            if let Some(models) = models.as_object() {
                for (model_key, info) in models {
                    let Some(quota_info) = info.get("quotaInfo") else {
                        continue;
                    };
                    if info.get("isInternal").and_then(Value::as_bool) == Some(true) {
                        continue;
                    }
                    if !IMPORTANT_MODELS.contains(&model_key.as_str()) {
                        continue;
                    }
                    let mut row = usage_report_core::antigravity_model_quota(
                        quota_info.get("remainingFraction"),
                        info.get("displayName"),
                        model_key,
                    );
                    if let Some(object) = row.as_object_mut() {
                        object.insert(
                            "resetAt".into(),
                            usage_models_core::parse_reset_time(quota_info.get("resetTime"))
                                .map(Value::String)
                                .unwrap_or(Value::Null),
                        );
                        object.insert("unlimited".into(), json!(false));
                    }
                    quotas.insert(model_key.clone(), row);
                }
            }
        }
    }

    // Best-effort weekly overlay — never blocks or breaks per-model results.
    let mut weekly = fetch_weekly_quota(state, proxy, token, project_id.as_deref()).await;
    reconcile_exhausted_sessions(&mut weekly, &quotas);
    if let Value::Object(weekly_map) = weekly {
        for (key, value) in weekly_map {
            quotas.insert(key, value);
        }
    }

    let plan = subscription_info
        .as_ref()
        .and_then(|info| info.pointer("/currentTier/name"))
        .filter(|v| js_truthy(v))
        .map(super::js_string)
        .unwrap_or_else(|| "Unknown".to_string());

    json!({
        "plan": plan,
        "quotas": Value::Object(quotas),
        "subscriptionInfo": subscription_info.unwrap_or(Value::Null),
    })
}

/// The per-model ids the dashboard renders, in the source's order.
const IMPORTANT_MODELS: &[&str] = &[
    "gemini-4-hydrogen-xhigh",
    "gemini-4-hydrogen-high",
    "gemini-4-hydrogen-medium",
    "gemini-4-hydrogen-low",
    "gemini-4-carbon-high",
    "gemini-4-carbon-medium",
    "gemini-4-carbon-low",
    "gemini-4-argon-high",
    "gemini-4-argon-medium",
    "gemini-4-argon-low",
    "gemini-4-neon-xhigh",
    "gemini-4-neon-high",
    "gemini-4-neon-medium",
    "gemini-4-neon-low",
    "gemini-3.8-flash-high",
    "gemini-3.8-flash-medium",
    "gemini-3.8-flash-low",
    "gemini-3.7-flash-high",
    "gemini-3.7-flash-medium",
    "gemini-3.7-flash-low",
    "gemini-3.6-flash-high",
    "gemini-3.6-flash-medium",
    "gemini-3.6-flash-low",
    "gemini-3.1-pro-high",
    "gemini-pro-agent",
    "gemini-3.1-pro-low",
    "claude-sonnet-5-5-max",
    "claude-sonnet-5-5-high",
    "claude-sonnet-5-5-medium",
    "claude-sonnet-5-5-low",
    "claude-sonnet-5-5",
    "claude-opus-5-5-max",
    "claude-opus-5-5-high",
    "claude-opus-5-5-medium",
    "claude-opus-5-5-low",
    "claude-opus-5-5",
    "claude-sonnet-4-6",
    "claude-opus-4-6-thinking",
    "gpt-oss-120b-medium",
    "gemini-3.1-flash-image",
];

/// `getAntigravitySubscriptionInfo`.
async fn antigravity_subscription_info(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    token: &str,
) -> Option<Value> {
    let url = super::usage_url("antigravity", "loadProjectApiUrl")?;
    let fetched = fetch(
        state,
        proxy,
        RequestSpec::post(url)
            .bearer(token)
            .header("User-Agent", antigravity_user_agent())
            .header("Content-Type", "application/json")
            .json_body(&json!({ "metadata": client_metadata(), "mode": 1 }))
            .timeout_ms(TIMEOUT_MS),
    )
    .await?;
    if !fetched.ok {
        return None;
    }
    fetched.body
}

/// `fetchAntigravityWeeklyQuota` — cached per `token::project`, fail-open.
async fn fetch_weekly_quota(
    state: &Arc<AppState>,
    proxy: &super::proxy::ProxyOptions,
    token: &str,
    project_id: Option<&str>,
) -> Value {
    let key = format!("{token}::{}", project_id.unwrap_or(""));
    if let Some(hit) = state.antigravity_weekly_cache.get(&key) {
        return hit;
    }
    let Some(url) = super::usage_url("antigravity", "quotaSummaryApiUrl") else {
        return json!({});
    };
    let body = match project_id {
        Some(project) => json!({ "project": project }),
        None => json!({}),
    };
    let Some(fetched) = fetch(
        state,
        proxy,
        RequestSpec::post(url)
            .bearer(token)
            .header("User-Agent", antigravity_user_agent())
            .header("Content-Type", "application/json")
            .header("X-Client-Name", "antigravity")
            .header("X-Client-Version", antigravity_version())
            .json_body(&body)
            .timeout_ms(TIMEOUT_MS),
    )
    .await
    else {
        return json!({});
    };
    if !fetched.ok {
        return json!({});
    }
    let parsed = usage_report_core::parse_weekly_quota_summary(fetched.body.as_ref());
    // Only a non-empty answer is cached, matching the source.
    if parsed.as_object().is_some_and(|map| !map.is_empty()) {
        state.antigravity_weekly_cache.put(&key, parsed.clone());
    }
    parsed
}

/// The overlay reconciliation: when every model of a family is exhausted, the
/// 5 h session row is forced to exhausted with the family's latest reset.
fn reconcile_exhausted_sessions(weekly: &mut Value, quotas: &Map<String, Value>) {
    let Some(weekly_map) = weekly.as_object_mut() else {
        return;
    };
    for (session_key, prefix_filter) in [
        ("gemini_argon_session", FamilyFilter::Argon),
        ("gemini_session", FamilyFilter::Gemini),
        ("claude_gpt_session", FamilyFilter::Claude),
    ] {
        let family: Vec<&Value> = quotas
            .iter()
            .filter(|(key, _)| prefix_filter.matches(key))
            .map(|(_, value)| value)
            .collect();
        if family.is_empty() {
            continue;
        }
        let Some(session) = weekly_map.get_mut(session_key) else {
            continue;
        };
        let session_remaining = session
            .get("remainingPercentage")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if session_remaining <= 0.0 {
            continue;
        }
        let all_exhausted = family.iter().all(|row| {
            row.get("remainingPercentage")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                == 0.0
        });
        if !all_exhausted {
            continue;
        }
        let max_reset = family
            .iter()
            .filter_map(|row| row.get("resetAt").and_then(Value::as_str))
            .max()
            .map(str::to_string);
        if let Some(object) = session.as_object_mut() {
            object.insert(
                "used".into(),
                object.get("total").cloned().unwrap_or(json!(0)),
            );
            object.insert("remainingPercentage".into(), json!(0));
            if let Some(reset) = max_reset {
                object.insert("resetAt".into(), json!(reset));
            }
        }
    }
}

/// Which model family a quota key belongs to.
enum FamilyFilter {
    Argon,
    Gemini,
    Claude,
}

impl FamilyFilter {
    fn matches(&self, key: &str) -> bool {
        match self {
            FamilyFilter::Argon => key.starts_with("gemini-") && key.contains("argon"),
            FamilyFilter::Gemini => {
                key.starts_with("gemini-") && !key.contains("image") && !key.contains("argon")
            }
            FamilyFilter::Claude => key.starts_with("claude-"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekly_overlay_forces_an_exhausted_family_session() {
        let mut weekly = json!({
            "gemini_session": {"used": 10, "total": 100, "remainingPercentage": 90.0, "resetAt": null}
        });
        let mut quotas = Map::new();
        quotas.insert(
            "gemini-4-neon-high".to_string(),
            json!({"remainingPercentage": 0.0, "resetAt": "2026-01-01T00:00:00.000Z"}),
        );
        reconcile_exhausted_sessions(&mut weekly, &quotas);
        assert_eq!(weekly["gemini_session"]["remainingPercentage"], json!(0));
        assert_eq!(
            weekly["gemini_session"]["resetAt"],
            json!("2026-01-01T00:00:00.000Z")
        );
    }

    #[test]
    fn a_partially_available_family_leaves_the_session_row_alone() {
        let mut weekly = json!({
            "gemini_session": {"used": 10, "total": 100, "remainingPercentage": 90.0}
        });
        let mut quotas = Map::new();
        quotas.insert(
            "gemini-4-neon-high".to_string(),
            json!({"remainingPercentage": 0.0}),
        );
        quotas.insert(
            "gemini-4-neon-low".to_string(),
            json!({"remainingPercentage": 40.0}),
        );
        reconcile_exhausted_sessions(&mut weekly, &quotas);
        assert_eq!(weekly["gemini_session"]["remainingPercentage"], json!(90.0));
    }
}
