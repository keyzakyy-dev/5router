//! `open-sse/services/projectId.js` — real Cloud Code project IDs for
//! gemini-cli/antigravity connections.
//!
//! | JS | Rust |
//! |---|---|
//! | `getProjectIdForConnection` | [`get_project_id_for_connection`] |
//! | `fetchProjectId` (loadCodeAssist → onboardUser) | [`fetch_project_id`] |
//! | `extractProjectId` / `extractProjectIdFromOnboard` | [`extract_project_id`] |
//! | `projectIdCache` (1h TTL) + `_pendingFetches` dedup | [`ProjectIdCache`] |
//!
//! # Security notes
//!
//! * Requests go only to the fixed `cloudcode-pa.googleapis.com` endpoints with
//!   the connection's own OAuth token; no user-controlled URL is fetched.
//! * Tokens are never logged; failures surface only status codes.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use serde_json::{json, Value};

/// `CACHE_TTL_MS` — one hour.
const CACHE_TTL_MS: u64 = 60 * 60 * 1000;
/// `PENDING_TTL_MS` — two minutes.
const PENDING_TTL_MS: u64 = 2 * 60 * 1000;
/// `ONBOARD_MAX_ATTEMPTS` default.
const MAX_ATTEMPTS: u32 = 2;
/// `ONBOARD_RETRY_DELAY_MS` default.
const BASE_RETRY_DELAY_MS: u64 = 12_000;

/// `LOAD_CODE_ASSIST_METADATA` with the source's constant values
/// (ideType ANTIGRAVITY=9, platform per host OS, pluginType GEMINI=2).
pub fn load_code_assist_metadata() -> Value {
    json!({
        "ideType": 9,
        "platform": platform_enum(),
        "pluginType": 2,
    })
}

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

/// `LOAD_CODE_ASSIST_HEADERS` vs `ANTIGRAVITY_LOAD_CODE_ASSIST_HEADERS`: the
/// real Antigravity IDE omits `X-Goog-Api-Client`/`Client-Metadata`.
fn load_code_assist_headers(provider: &str) -> Vec<(String, String)> {
    if provider == "antigravity" {
        return vec![(
            "User-Agent".into(),
            "antigravity/hub/2.33.0 darwin/arm64".into(),
        )];
    }
    vec![
        (
            "User-Agent".into(),
            "google-api-nodejs-client/9.15.1".into(),
        ),
        (
            "X-Goog-Api-Client".into(),
            "google-cloud-sdk vscode_cloudshelleditor/0.1".into(),
        ),
        (
            "Client-Metadata".into(),
            json!({
                "ideType": 9,
                "platform": platform_enum(),
                "pluginType": 2,
            })
            .to_string(),
        ),
    ]
}

/// Cache + pending-fetch dedup, keyed by connectionId.
#[derive(Default)]
pub struct ProjectIdCache {
    cache: Mutex<HashMap<String, (String, u64)>>,
    pending: Mutex<HashMap<String, u64>>,
}

impl ProjectIdCache {
    /// `cleanupNow` — evict stale cache entries and orphaned pending fetches.
    pub fn cleanup_now(&self, now_ms: u64) {
        {
            let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, (_, fetched_at)| now_ms.saturating_sub(*fetched_at) < CACHE_TTL_MS);
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|_, started_at| now_ms.saturating_sub(*started_at) <= PENDING_TTL_MS);
    }

    /// `invalidateProjectId`.
    pub fn invalidate(&self, connection_id: &str) {
        self.cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(connection_id);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(connection_id);
    }

    /// `removeConnection`.
    pub fn remove_connection(&self, connection_id: &str) {
        self.invalidate(connection_id);
    }

    /// `getProjectIdForConnection` — cached value if fresh, else one fetch per
    /// connection (concurrent callers share the in-flight attempt's outcome).
    pub async fn get_project_id_for_connection(
        self: &Arc<Self>,
        client: &reqwest::Client,
        connection_id: Option<&str>,
        access_token: Option<&str>,
        provider: &str,
    ) -> Option<String> {
        let (connection_id, access_token) = match (connection_id, access_token) {
            (Some(id), Some(tok)) if !id.is_empty() && !tok.is_empty() => (id, tok),
            _ => return None,
        };
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((project_id, fetched_at)) = cache.get(connection_id) {
                if now().saturating_sub(*fetched_at) < CACHE_TTL_MS {
                    return Some(project_id.clone());
                }
            }
        }
        // Deduplicate concurrent fetches: wait for the in-flight attempt. No
        // lock guard is ever held across an await point.
        loop {
            let in_flight = {
                let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                pending.contains_key(connection_id)
            };
            if in_flight {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                let cached = {
                    let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                    cache
                        .get(connection_id)
                        .filter(|(_, fetched_at)| now().saturating_sub(*fetched_at) < CACHE_TTL_MS)
                        .map(|(p, _)| p.clone())
                };
                if let Some(project_id) = cached {
                    return Some(project_id);
                }
                continue;
            }
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.contains_key(connection_id) {
                continue;
            }
            pending.insert(connection_id.to_string(), now());
            break;
        }

        let result = fetch_project_id(client, access_token, provider).await;
        {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.remove(connection_id);
        }
        match result {
            Some(project_id) => {
                self.cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(connection_id.to_string(), (project_id.clone(), now()));
                Some(project_id)
            }
            None => None,
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `fetchProjectId` — loadCodeAssist, then onboardUser when no project exists.
async fn fetch_project_id(
    client: &reqwest::Client,
    access_token: &str,
    provider: &str,
) -> Option<String> {
    let headers = load_code_assist_headers(provider);
    let res = client
        .post("https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist")
        .timeout(std::time::Duration::from_secs(30))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {access_token}"),
        )
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .headers(to_header_map(&headers))
        .body(json!({ "metadata": load_code_assist_metadata() }).to_string())
        .send()
        .await
        .ok()?;
    if !res.status().is_success() {
        return None;
    }
    let data: Value = res.json().await.ok()?;
    if let Some(project_id) = extract_project_id(&data) {
        return Some(project_id);
    }
    // Determine the tier to use for onboarding.
    let mut tier_id = "legacy-tier";
    if let Some(tiers) = data.get("allowedTiers").and_then(Value::as_array) {
        for tier in tiers {
            if tier.get("isDefault").and_then(Value::as_bool) == Some(true) {
                if let Some(id) = tier
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    tier_id = id;
                    break;
                }
            }
        }
    }
    onboard_user(client, access_token, tier_id, &headers).await
}

/// `onboardUser` — polls until done, bounded retries with jitter.
async fn onboard_user(
    client: &reqwest::Client,
    access_token: &str,
    tier_id: &str,
    headers: &[(String, String)],
) -> Option<String> {
    let req_body = json!({ "tierId": tier_id, "metadata": load_code_assist_metadata() });
    for attempt in 1..=MAX_ATTEMPTS {
        let res = client
            .post("https://cloudcode-pa.googleapis.com/v1internal:onboardUser")
            .timeout(std::time::Duration::from_secs(30))
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Bearer {access_token}"),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .headers(to_header_map(headers))
            .body(req_body.to_string())
            .send()
            .await;
        let res = match res {
            Ok(r) => r,
            Err(_) => {
                if attempt == MAX_ATTEMPTS {
                    return None;
                }
                jitter_sleep().await;
                continue;
            }
        };
        if !res.status().is_success() {
            if attempt == MAX_ATTEMPTS {
                return None;
            }
            jitter_sleep().await;
            continue;
        }
        let data: Value = res.json().await.unwrap_or(Value::Null);
        if data.get("done").and_then(Value::as_bool) == Some(true) {
            return extract_project_id_from_onboard(&data);
        }
        if attempt == MAX_ATTEMPTS {
            return None;
        }
        jitter_sleep().await;
    }
    None
}

async fn jitter_sleep() {
    // `Math.random()*5000` jitter on top of the base retry delay.
    use rand::Rng;
    let jitter: u64 = rand::thread_rng().gen_range(0..5000);
    tokio::time::sleep(std::time::Duration::from_millis(
        BASE_RETRY_DELAY_MS + jitter,
    ))
    .await;
}

fn to_header_map(headers: &[(String, String)]) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
            v.parse::<reqwest::header::HeaderValue>(),
        ) {
            map.insert(name, val);
        }
    }
    map
}

/// `extractProjectId(data)`.
pub fn extract_project_id(data: &Value) -> Option<String> {
    let project = data.get("cloudaicompanionProject")?;
    match project {
        Value::String(s) => {
            let id = s.trim();
            if id.is_empty() {
                None
            } else {
                Some(id.to_string())
            }
        }
        Value::Object(_) => project
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// `extractProjectIdFromOnboard(data)`.
pub fn extract_project_id_from_onboard(data: &Value) -> Option<String> {
    let project = data.get("response")?.get("cloudaicompanionProject")?;
    match project {
        Value::String(s) => {
            let id = s.trim();
            if id.is_empty() {
                None
            } else {
                Some(id.to_string())
            }
        }
        Value::Object(_) => project
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_project_id_handles_both_shapes() {
        assert_eq!(
            extract_project_id(&json!({"cloudaicompanionProject": " proj "})),
            Some("proj".to_string())
        );
        assert_eq!(
            extract_project_id(&json!({"cloudaicompanionProject": {"id": " p "}})),
            Some("p".to_string())
        );
        assert_eq!(
            extract_project_id(&json!({"cloudaicompanionProject": {"id": "  "}})),
            None
        );
        assert_eq!(extract_project_id(&json!({})), None);
        assert_eq!(
            extract_project_id(&json!({"cloudaicompanionProject": 5})),
            None
        );
    }

    #[test]
    fn onboard_extraction_reads_response_wrapper() {
        assert_eq!(
            extract_project_id_from_onboard(&json!({
                "done": true,
                "response": {"cloudaicompanionProject": {"id": "p9"}}
            })),
            Some("p9".to_string())
        );
        assert_eq!(
            extract_project_id_from_onboard(&json!({"done": true, "response": {}})),
            None
        );
        assert_eq!(
            extract_project_id_from_onboard(&json!({"done": false})),
            None
        );
    }

    #[test]
    fn metadata_matches_the_source_constants() {
        let m = load_code_assist_metadata();
        assert_eq!(m["ideType"], 9);
        assert_eq!(m["pluginType"], 2);
        assert!(m["platform"].is_i64());
    }

    #[test]
    fn antigravity_headers_omit_api_client() {
        let ag = load_code_assist_headers("antigravity");
        assert_eq!(ag.len(), 1);
        assert!(ag[0].1.contains("antigravity/hub"));
        let cli = load_code_assist_headers("gemini-cli");
        assert_eq!(cli.len(), 3);
        assert!(cli.iter().any(|(k, _)| k == "X-Goog-Api-Client"));
    }
}
