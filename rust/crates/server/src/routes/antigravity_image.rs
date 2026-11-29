//! `open-sse/handlers/imageProviders/antigravity.js` +
//! `open-sse/executors/antigravity.js` (image branch).
//!
//! # Security notes
//!
//! * Outbound requests go only to the fixed Antigravity Cloud Code host in
//!   `provider_registry` (`daily-cloudcode-pa.googleapis.com`).
//! * OAuth tokens and project ids come from the stored connection only and are
//!   never echoed in responses, errors, or logs.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::routes::media_v1::{
    format_image_response, size_to_aspect_ratio, upstream_error_message, ImageFailure,
};
use crate::state::AppState;

const DEFAULT_BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";
const DEFAULT_USER_AGENT: &str = "antigravity/hub/2.33.0 darwin/arm64";
const DEFAULT_IMAGE_MODEL: &str = "gemini-3.1-flash-image";
const MAX_REFERENCE_IMAGES: usize = 10;

const PROMPT_REJECTED_MESSAGE: &str = "Antigravity rejected this request (upstream 429 RESOURCE_EXHAUSTED with no quota details, so this is not your quota). \
Antigravity refuses system prompts that carry certain third-party agent text. 9router rewrites the known strings \
(ANTIGRAVITY_PROMPT_REWRITES) and retries a refused prompt once with the system text moved into the first user turn, \
but this request was still refused.";

pub fn is_image_model(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower.contains("image") || lower.contains("imagen")
}

/// `resolveTargetModel`: ensure an image-capable model and append any
/// `aspect_ratio` / `size` suffix (`-16x9`) not already present on the id.
pub fn resolve_target_model(model: &str, body: &Value) -> String {
    let mut target = if is_image_model(model) {
        model.to_string()
    } else {
        DEFAULT_IMAGE_MODEL.to_string()
    };

    let ratio = body
        .get("aspect_ratio")
        .and_then(Value::as_str)
        .filter(|s| is_valid_aspect_ratio(s))
        .map(String::from)
        .or_else(|| {
            body.get("size")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| size_to_aspect_ratio(Some(s)).to_string())
        });

    if let Some(ratio) = ratio {
        let suffix = ratio.replace(':', "x");
        if !target.contains(&suffix) {
            target = format!("{target}-{suffix}");
        }
    }
    target
}

fn is_valid_aspect_ratio(value: &str) -> bool {
    let Some((w, h)) = value.split_once(':') else {
        return false;
    };
    (1..=2).contains(&w.len())
        && w.bytes().all(|b| b.is_ascii_digit())
        && (1..=2).contains(&h.len())
        && h.bytes().all(|b| b.is_ascii_digit())
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// `parseImageConfig(model)` + `cleanModel = model.replace(/-(\d+)x(\d+)$/, "")`.
pub fn parse_image_config(model: &str) -> (String, Value) {
    let mut aspect_ratio = "1:1".to_string();
    let mut clean_model = model.to_string();

    if let Some((left, right)) = model.rsplit_once('x') {
        if !right.is_empty() && right.bytes().all(|b| b.is_ascii_digit()) {
            let digits_start = left
                .char_indices()
                .rev()
                .take_while(|(_, c)| c.is_ascii_digit())
                .last()
                .map(|(idx, _)| idx);
            if let Some(start) = digits_start {
                let w_str = &left[start..];
                if let (Ok(w), Ok(h)) = (w_str.parse::<u64>(), right.parse::<u64>()) {
                    if w > 0 && h > 0 {
                        if w <= 16 && h <= 16 {
                            aspect_ratio = format!("{w}:{h}");
                        } else {
                            let d = gcd(w, h);
                            aspect_ratio = format!("{}:{}", w / d, h / d);
                        }
                    }
                    if start > 0 && left.as_bytes()[start - 1] == b'-' {
                        clean_model = left[..start - 1].to_string();
                    }
                }
            }
        }
    }

    (clean_model, json!({ "aspectRatio": aspect_ratio }))
}

/// `resolveImageInput(input)` — accepts data URI, raw base64, or wrapper
/// objects (`image_url.url` / `url` / `data` / `b64_json`).
pub fn resolve_image_input(input: &Value) -> Option<Value> {
    let raw = if input.is_object() {
        input
            .pointer("/image_url/url")
            .or_else(|| input.get("url"))
            .or_else(|| input.get("data"))
            .or_else(|| input.get("b64_json"))
            .and_then(Value::as_str)?
    } else {
        input.as_str()?
    };

    if let Some(rest) = raw.strip_prefix("data:") {
        if let Some((mime, data)) = rest.split_once(";base64,") {
            if mime.starts_with("image/") && !data.is_empty() {
                return Some(json!({"inlineData": {"mimeType": mime, "data": data}}));
            }
        }
    }

    let first = raw.chars().next()?;
    if (first.is_ascii_alphanumeric() || first == '+' || first == '/')
        && raw.len() > 100
        && !raw.starts_with("http")
    {
        return Some(json!({"inlineData": {"mimeType": "image/png", "data": raw}}));
    }

    None
}

fn collect_image_inputs(body: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for key in ["reference_images", "images", "reference_image", "image"] {
        let Some(val) = body.get(key) else {
            continue;
        };
        if let Some(arr) = val.as_array() {
            for item in arr {
                out.push(item.clone());
                if out.len() >= MAX_REFERENCE_IMAGES {
                    return out;
                }
            }
        } else if db_repos::js_truthy(val) {
            out.push(val.clone());
            if out.len() >= MAX_REFERENCE_IMAGES {
                return out;
            }
        }
    }
    out
}

fn uuid_from_seed(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = hex::encode(bytes);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn build_ide_request_id(
    session_id: &str,
    model: &str,
    content_count: usize,
    now_ms: i64,
) -> String {
    let conversation_id = uuid_from_seed(&format!("antigravity:conversation:{session_id}"));
    let trajectory_id = uuid_from_seed(&format!(
        "antigravity:trajectory:{session_id}:{model}:image_gen"
    ));
    let step = (content_count * 2).saturating_sub(1).max(1);
    format!("agent/{conversation_id}/{now_ms}/{trajectory_id}/{step}")
}

fn generate_fallback_project_id() -> String {
    let id = db_repos::new_id();
    let suffix: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(5)
        .collect();
    format!("ag-project-{suffix}")
}

/// Ensure the Antigravity connection has a `projectId`, fetching via
/// `loadCodeAssist`/`onboardUser` and persisting asynchronously when absent.
async fn resolve_project_id(state: &Arc<AppState>, creds: &mut Value) -> String {
    if let Some(existing) = creds
        .get("projectId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return existing.to_string();
    }

    let conn_id = creds
        .get("connectionId")
        .and_then(Value::as_str)
        .map(String::from);
    let access_token = creds
        .get("accessToken")
        .and_then(Value::as_str)
        .map(String::from);
    if let Some(pid) = state
        .project_id_cache
        .get_project_id_for_connection(
            &state.http,
            conn_id.as_deref(),
            access_token.as_deref(),
            "antigravity",
        )
        .await
    {
        creds["projectId"] = json!(pid);
        if let Some(conn_id) = conn_id.as_deref().filter(|s| !s.is_empty()) {
            let db = state.db.clone();
            let conn_id = conn_id.to_string();
            let pid_clone = pid.clone();
            let now_iso = db_repos::now_iso();
            tokio::spawn(async move {
                let _ = db_repos::connections::update_provider_connection(
                    &db,
                    &conn_id,
                    &json!({ "projectId": pid_clone }),
                    &now_iso,
                );
            });
        }
        return pid;
    }

    generate_fallback_project_id()
}

pub fn build_envelope(
    model: &str,
    body: &Value,
    project_id: &str,
    session_id: &str,
    now_ms: i64,
) -> Value {
    let target_model = resolve_target_model(model, body);
    let (clean_model, image_config) = parse_image_config(&target_model);

    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let prompt_text = match body
        .get("negative_prompt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        Some(neg) => format!("{prompt}\n\nNegative prompt: {neg}"),
        None => prompt.to_string(),
    };

    let mut parts = Vec::new();
    for input in collect_image_inputs(body) {
        if let Some(inline) = resolve_image_input(&input) {
            parts.push(inline);
        }
    }
    parts.push(json!({ "text": prompt_text }));

    let contents = vec![json!({ "role": "user", "parts": parts })];
    let request_id = build_ide_request_id(session_id, &clean_model, contents.len(), now_ms);

    json!({
        "project": project_id,
        "model": clean_model,
        "userAgent": "antigravity",
        "requestType": "image_gen",
        "requestId": request_id,
        "request": {
            "contents": contents,
            "generationConfig": {
                "temperature": 1.0,
                "topP": 0.95,
                "topK": 40,
                "maxOutputTokens": 8192,
                "imageConfig": image_config,
            },
            "sessionId": session_id,
        },
    })
}

fn resolve_url() -> String {
    let base = provider_registry::provider_config("antigravity")
        .and_then(|cfg| {
            cfg.get("baseUrls")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());
    format!("{}/v1internal:generateContent", base.trim_end_matches('/'))
}

fn resolve_user_agent() -> String {
    provider_registry::provider_config("antigravity")
        .and_then(|cfg| {
            cfg.pointer("/headers/User-Agent")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| DEFAULT_USER_AGENT.to_string())
}

fn is_bare_prompt_rejection(status: u16, body_text: &str) -> bool {
    if status != 429 || body_text.is_empty() {
        return false;
    }
    let Ok(json) = serde_json::from_str::<Value>(body_text) else {
        return false;
    };
    let Some(err) = json.get("error") else {
        return false;
    };
    if err.get("status").and_then(Value::as_str) != Some("RESOURCE_EXHAUSTED") {
        return false;
    }
    let msg = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let matches_bare = msg == "Resource has been exhausted (e.g. check quota)."
        || msg == "Resource has been exhausted (e.g. check quota)";
    let has_details = err
        .get("details")
        .and_then(Value::as_array)
        .is_some_and(|d| !d.is_empty());
    matches_bare && !has_details
}

/// Extract `quotaResetTimeStamp` or `retryDelay` from an Antigravity 409/429
/// error response.
pub fn parse_resets_at_ms(status: u16, body_text: &str, now_ms: i64) -> Option<i64> {
    if !matches!(status, 409 | 429) || body_text.is_empty() {
        return None;
    }
    let json: Value = serde_json::from_str(body_text).ok()?;
    let details = json.pointer("/error/details").and_then(Value::as_array)?;
    for d in details {
        if let Some(ts) = d
            .pointer("/metadata/quotaResetTimeStamp")
            .and_then(Value::as_str)
        {
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(ts) {
                let ms = dt.timestamp_millis();
                if ms > now_ms {
                    return Some(ms);
                }
            } else if let Some(ms) = error_core::parse_iso8601_ms(ts) {
                if ms > now_ms {
                    return Some(ms);
                }
            }
        }
        if let Some(delay) = d.get("retryDelay").and_then(Value::as_str) {
            let trimmed = delay.trim().trim_end_matches('s');
            if let Ok(sec) = trimmed.parse::<f64>() {
                if sec.is_finite() && sec > 0.0 {
                    let ms = now_ms + (sec * 1000.0).round() as i64;
                    if ms > now_ms {
                        return Some(ms);
                    }
                }
            }
        }
    }
    None
}

pub fn normalize_response(parsed: &Value, prompt: &str) -> Value {
    let candidates = parsed
        .get("candidates")
        .or_else(|| parsed.pointer("/response/candidates"))
        .and_then(Value::as_array);
    let mut images = Vec::new();
    if let Some(parts) = candidates
        .and_then(|c| c.first())
        .and_then(|c| c.pointer("/content/parts"))
        .and_then(Value::as_array)
    {
        for p in parts {
            if let Some(data) = p.pointer("/inlineData/data").and_then(Value::as_str) {
                if !data.is_empty() {
                    images.push(json!({"b64_json": data}));
                }
            }
        }
    }
    let now_sec = chrono::Utc::now().timestamp();
    json!({
        "created": now_sec,
        "data": if !images.is_empty() {
            images
        } else {
            vec![json!({"b64_json": "", "revised_prompt": prompt})]
        },
    })
}

fn make_session_id(state: &AppState, creds: &Value, body: &Value, now_ms: i64) -> String {
    let conn_ref = creds
        .get("email")
        .or_else(|| creds.get("connectionId"))
        .and_then(Value::as_str);
    let uuid = db_repos::new_id();
    let mut store = state
        .session_store
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    store
        .resolve_session_identity(
            creds.get("rawHeaders"),
            body,
            conn_ref,
            None,
            "antigravity",
            now_ms,
            &uuid,
        )
        .session_id
}

pub async fn attempt(
    state: &Arc<AppState>,
    model: &str,
    body: &Value,
    creds: &Value,
    binary_output: bool,
) -> Result<Response, ImageFailure> {
    let mut creds = creds.clone();
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let project_id = resolve_project_id(state, &mut creds).await;
    let url = resolve_url();
    let ua = resolve_user_agent();
    let now_ms = chrono::Utc::now().timestamp_millis();
    let session_id = make_session_id(state, &creds, body, now_ms);
    let envelope = build_envelope(model, body, &project_id, &session_id, now_ms);

    let send_once = |access_token: &str| {
        state
            .http
            .post(&url)
            .timeout(std::time::Duration::from_secs(300))
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Bearer {access_token}"))
            .header("User-Agent", &ua)
            .json(&envelope)
            .send()
    };

    let token = creds
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut res = match send_once(&token).await {
        Ok(r) => r,
        Err(e) => {
            let msg = error_core::format_provider_error(
                &error_core::JsError::new(e.to_string()),
                Some("502"),
            );
            return Err(ImageFailure {
                status: 502,
                message: msg,
                raw_response: None,
                resets_at_ms: None,
            });
        }
    };

    if matches!(res.status().as_u16(), 401 | 403) {
        let (fresh, refreshed) = crate::services::token_refresh::ensure_fresh_credentials(
            state,
            "antigravity",
            &creds,
            true,
        )
        .await;
        if refreshed {
            creds = fresh;
            let new_token = creds
                .get("accessToken")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Ok(retried) = send_once(&new_token).await {
                res = retried;
            }
        }
    }

    let status = res.status().as_u16();
    if !(200..300).contains(&status) {
        let retry_after = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let text = res.text().await.unwrap_or_default();
        let now_ms = chrono::Utc::now().timestamp_millis();

        let (eff_status, message, resets_at_ms) = if is_bare_prompt_rejection(status, &text) {
            (400u16, PROMPT_REJECTED_MESSAGE.to_string(), None)
        } else {
            (
                status,
                upstream_error_message(&text, status),
                parse_resets_at_ms(status, &text, now_ms),
            )
        };

        let formatted = error_core::format_provider_error(
            &error_core::JsError::new(message),
            Some(&eff_status.to_string()),
        );
        let error_json = error_core::build_error_body(eff_status, Some(&formatted));
        let mut builder = Response::builder()
            .status(StatusCode::from_u16(eff_status).unwrap_or(StatusCode::BAD_GATEWAY))
            .header(header::CONTENT_TYPE, "application/json")
            .header("Access-Control-Allow-Origin", "*");
        if let Some(ref ra) = retry_after {
            if let Ok(val) = HeaderValue::from_str(ra) {
                builder = builder.header("retry-after", val);
            }
        }
        let raw_res = builder.body(Body::from(error_json.to_string())).ok();
        return Err(ImageFailure {
            status: eff_status,
            message: formatted,
            raw_response: raw_res.map(Box::new),
            resets_at_ms,
        });
    }

    let text = res.text().await.unwrap_or_default();
    let parsed: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            let msg = error_core::format_provider_error(
                &error_core::JsError::new(format!("Invalid response from antigravity: {e}")),
                Some("502"),
            );
            return Err(ImageFailure {
                status: 502,
                message: msg,
                raw_response: None,
                resets_at_ms: None,
            });
        }
    };

    if let Some(id) = creds.get("connectionId").and_then(Value::as_str) {
        let conn = crate::chat::accounts::connection_for(&state.db, id).unwrap_or(Value::Null);
        let _ = crate::chat::accounts::clear_account_error(state, Some(id), &conn, Some(model));
        state.antigravity_quota.clear_strikes(id, model);
    }

    let normalized = normalize_response(&parsed, prompt);
    let output_format = body.get("output_format").and_then(Value::as_str);
    Ok(format_image_response(&state.http, &normalized, binary_output, output_format).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_model_picks_default_or_appends_aspect_suffix() {
        assert_eq!(
            resolve_target_model("gemini-2.5-flash", &json!({"prompt": "x"})),
            "gemini-3.1-flash-image"
        );
        assert_eq!(
            resolve_target_model(
                "gemini-3.1-flash-image",
                &json!({"prompt": "x", "aspect_ratio": "16:9"})
            ),
            "gemini-3.1-flash-image-16x9"
        );
        assert_eq!(
            resolve_target_model(
                "gemini-3.1-flash-image-16x9",
                &json!({"prompt": "x", "aspect_ratio": "16:9"})
            ),
            "gemini-3.1-flash-image-16x9"
        );
        assert_eq!(
            resolve_target_model(
                "gemini-3.1-flash-image",
                &json!({"prompt": "x", "size": "1024x1792"})
            ),
            "gemini-3.1-flash-image-9x16"
        );
    }

    #[test]
    fn parse_image_config_handles_ratios_and_resolutions() {
        let (clean, cfg) = parse_image_config("gemini-3.1-flash-image-16x9");
        assert_eq!(clean, "gemini-3.1-flash-image");
        assert_eq!(cfg, json!({"aspectRatio": "16:9"}));

        let (clean, cfg) = parse_image_config("gemini-3.1-flash-image-1024x768");
        assert_eq!(clean, "gemini-3.1-flash-image");
        assert_eq!(cfg, json!({"aspectRatio": "4:3"}));

        let (clean, cfg) = parse_image_config("gemini-3.1-flash-image");
        assert_eq!(clean, "gemini-3.1-flash-image");
        assert_eq!(cfg, json!({"aspectRatio": "1:1"}));
    }

    #[test]
    fn build_envelope_folds_negative_prompt_and_limits_refs() {
        let b64 = "A".repeat(120);
        let refs: Vec<Value> = (0..12)
            .map(|i| json!(format!("data:image/png;base64,{b64}{i}")))
            .collect();
        let body = json!({
            "prompt": "a skyline",
            "negative_prompt": "blurry",
            "aspect_ratio": "16:9",
            "reference_images": refs,
        });
        let env = build_envelope(
            "gemini-3.1-flash-image",
            &body,
            "proj-1",
            "sess-1",
            1_700_000_000_000,
        );
        assert_eq!(env["project"], json!("proj-1"));
        assert_eq!(env["model"], json!("gemini-3.1-flash-image"));
        assert_eq!(env["userAgent"], json!("antigravity"));
        assert_eq!(env["requestType"], json!("image_gen"));
        assert_eq!(
            env["request"]["generationConfig"]["imageConfig"]["aspectRatio"],
            json!("16:9")
        );
        let parts = env["request"]["contents"][0]["parts"].as_array().unwrap();
        // 10 reference images + 1 text prompt = 11 parts
        assert_eq!(parts.len(), 11);
        assert!(parts[0].get("inlineData").is_some());
        assert_eq!(
            parts[10]["text"],
            json!("a skyline\n\nNegative prompt: blurry")
        );
    }

    #[test]
    fn parse_resets_at_ms_extracts_timestamp_and_retry_delay() {
        let now = 1_700_000_000_000;
        let ts = json!({
            "error": {
                "details": [{"metadata": {"quotaResetTimeStamp": "2030-01-01T00:00:00Z"}}]
            }
        });
        let ms = parse_resets_at_ms(429, &ts.to_string(), now).expect("timestamp parses");
        assert!(ms > now);

        let delay = json!({
            "error": {
                "details": [{"retryDelay": "42.5s"}]
            }
        });
        assert_eq!(
            parse_resets_at_ms(429, &delay.to_string(), now),
            Some(now + 42_500)
        );
    }

    #[test]
    fn normalize_reads_response_wrapped_candidates() {
        let parsed = json!({
            "response": {
                "candidates": [{
                    "content": {"parts": [{"inlineData": {"data": "IMG_B64"}}]}
                }]
            }
        });
        let norm = normalize_response(&parsed, "cat");
        assert_eq!(norm["data"], json!([{"b64_json": "IMG_B64"}]));
        let empty = normalize_response(&json!({}), "cat");
        assert_eq!(
            empty["data"],
            json!([{"b64_json": "", "revised_prompt": "cat"}])
        );
    }
}
