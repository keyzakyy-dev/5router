//! `open-sse/executors/uc-web.js` — uncensored.com's image/video API.
//!
//! Three hops, in the source's order:
//!
//! 1. **Clerk session** — the durable `__client` cookie is exchanged for a 60 s
//!    `__session` JWT. A legacy `__client` carries `sid` as a claim; the current
//!    shape does not, so the session id is read from `GET /v1/client` instead.
//!    Clerk rotates `__client` on every call and the rotated value is returned so
//!    the caller can persist it — otherwise the rotation chain drifts away from
//!    the stored cookie.
//! 2. **Generate** — `POST /v2/image-gen`, or `POST /image_to_video` (with an
//!    uploaded blob name when an input image is given).
//! 3. **Fetch the result** — HEAD-poll the pre-determined URL, then download it.
//!
//! # No browser
//!
//! Unlike the other web executors this one is plain HTTP: the credential is a
//! cookie header, and the only "session" is a JWT minted by Clerk.
//!
//! # Security notes
//!
//! * The cookie header is read from the stored connection and never logged.
//! * Both the JWT and the `__client` value stay inside this module.
//! * `uc-web` is a media provider: the chat entry point answers 400 and points at
//!   the media routes, matching the source's own `execute()`.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use crate::state::AppState;
use executor_runtime::ExecuteOptions;
use uc_web_core as uc;

/// A minted Clerk session.
struct ClerkSession {
    jwt: String,
    uid: String,
    /// The rotated `__client` value, when Clerk issued one.
    rotated_client: String,
}

/// `mintSession(cookieHeader, signal)`.
async fn mint_session(
    state: &Arc<AppState>,
    cookie_header: &str,
) -> Result<ClerkSession, (u16, String)> {
    let jar = utils_core::web_identity::cookie_jar(Some(cookie_header));
    let client = jar
        .iter()
        .find(|(name, _)| name == "__client")
        .map(|(_, value)| value.clone());
    let Some(client) = client else {
        return Err((
            401,
            "UC credential missing the __client cookie — paste the full uncensored.com Cookie \
             header from a logged-in session"
                .into(),
        ));
    };

    // A legacy `__client` JWT carries the session id directly.
    let mut rotated_client = String::new();
    let mut sid = uc::legacy_sid(&client).unwrap_or_default();
    if sid.is_empty() {
        let url = format!(
            "{}/v1/client?_clerk_js_version={}",
            uc::UC_CLERK_FAPI,
            uc::UC_CLERK_JS_VERSION
        );
        let mut request = state.http.get(&url).timeout(Duration::from_secs(30));
        for (name, value) in uc::clerk_headers(&jar) {
            request = request.header(name, value);
        }
        let Ok(response) = request.send().await else {
            return Err((502, "UC Clerk client lookup failed".into()));
        };
        if !response.status().is_success() {
            return Err((
                502,
                format!("UC Clerk client lookup failed (HTTP {})", response.status()),
            ));
        }
        let set_cookie: Vec<String> = response
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok().map(str::to_string))
            .collect();
        rotated_client = uc::set_cookie_value(&set_cookie, "__client");
        let body: Value = response.json().await.unwrap_or(Value::Null);
        sid = uc::active_session_id(&body);
    }
    if sid.is_empty() {
        return Err((
            401,
            "UC Clerk session not found — the __client cookie has no active session. Log in \
             again via Login via Browser"
                .into(),
        ));
    }

    let url = format!(
        "{}/v1/client/sessions/{}/tokens?_clerk_js_version={}",
        uc::UC_CLERK_FAPI,
        url_escape(&sid),
        uc::UC_CLERK_JS_VERSION
    );
    let response = state
        .http
        .post(&url)
        .timeout(Duration::from_secs(30))
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Origin", uc::UC_ORIGIN)
        .header("Referer", format!("{}/", uc::UC_ORIGIN))
        .header("Cookie", uc::build_cookie_header(&jar))
        .body("")
        .send()
        .await
        .map_err(|error| (502u16, format!("UC Clerk token mint failed: {error}")))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let detail = response.text().await.unwrap_or_default();
        return Err((
            status,
            format!(
                "UC Clerk token mint failed (HTTP {status}) {}",
                detail.chars().take(200).collect::<String>()
            ),
        ));
    }
    let minted_cookie: Vec<String> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|value| value.to_str().ok().map(str::to_string))
        .collect();
    let from_mint = uc::set_cookie_value(&minted_cookie, "__client");
    if !from_mint.is_empty() {
        rotated_client = from_mint;
    }
    let body: Value = response.json().await.unwrap_or(Value::Null);
    let jwt = body
        .get("jwt")
        .and_then(Value::as_str)
        .filter(|jwt| !jwt.is_empty())
        .map(str::to_string)
        .ok_or((502u16, "UC Clerk token mint returned no jwt".to_string()))?;
    let uid = uc::uid_from_jwt(&jwt);
    Ok(ClerkSession {
        jwt,
        uid,
        rotated_client,
    })
}

/// `encodeURIComponent(sid)`.
fn url_escape(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
                )
            {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

/// `pollResultUrl(url, {intervalMs, timeoutMs})` — HEAD until 200.
async fn poll_result_url(state: &Arc<AppState>, url: &str, timeout_ms: u64) -> Result<(), String> {
    let started = tokio::time::Instant::now();
    while started.elapsed() < Duration::from_millis(timeout_ms) {
        tokio::time::sleep(Duration::from_millis(uc::POLL_INTERVAL_MS)).await;
        let status = state
            .http
            .head(url)
            .timeout(Duration::from_secs(30))
            .header("Referer", format!("{}/", uc::UC_ORIGIN))
            .send()
            .await
            .map(|response| response.status().as_u16())
            // A transient network failure keeps polling.
            .unwrap_or(0);
        if status == 200 {
            return Ok(());
        }
        // 4xx (other than the rate-limit status) means the asset will never
        // appear, but the source keeps polling until the deadline regardless.
    }
    Err("UC result did not become available in time".into())
}

/// `downloadBinary(url)`.
async fn download_binary(state: &Arc<AppState>, url: &str) -> Result<(String, String), String> {
    use base64::Engine as _;
    let response = state
        .http
        .get(url)
        .timeout(Duration::from_secs(180))
        .header("Referer", format!("{}/", uc::UC_ORIGIN))
        .send()
        .await
        .map_err(|error| format!("UC result download failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "UC result download failed (HTTP {})",
            response.status()
        ));
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("UC result download failed: {error}"))?;
    Ok((
        base64::engine::general_purpose::STANDARD.encode(bytes),
        mime,
    ))
}

/// `resolveImageBytes(ref)` — local shapes here, a fetch for a remote one.
async fn resolve_image_bytes(state: &Arc<AppState>, reference: &str) -> Result<Vec<u8>, String> {
    match uc::decode_image_ref(reference) {
        Some(uc::ImageBytes::Bytes(bytes)) => Ok(bytes),
        Some(uc::ImageBytes::Remote(url)) => {
            let response = state
                .http
                .get(&url)
                .timeout(Duration::from_secs(60))
                .header("Accept", "image/*")
                .header("User-Agent", uc::IMAGE_FETCH_USER_AGENT)
                .send()
                .await
                .map_err(|error| format!("input image download failed: {error}"))?;
            if !response.status().is_success() {
                return Err(format!(
                    "input image download failed (HTTP {})",
                    response.status()
                ));
            }
            response
                .bytes()
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(|error| format!("input image download failed: {error}"))
        }
        None => Err("UC image-to-video could not decode the input image".into()),
    }
}

/// Write the rotated `__client` back to the stored connection.
///
/// Best-effort: a failed write only means the next request starts from the old
/// value, which Clerk still accepts for one rotation. The cookie itself is never
/// logged.
fn persist_rotated_client(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    current: &str,
    rotated: &str,
) {
    let next = uc::with_rotated_client(current, rotated);
    if next.is_empty() {
        return;
    }
    let Some(connection_id) = opts
        .credentials
        .get("connectionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let now = chrono::Utc::now().to_rfc3339();
    let update = json!({"apiKey": next});
    let _ =
        db_repos::connections::update_provider_connection(&state.db, connection_id, &update, &now);
}

/// `execute()` — before the first hop here, so it never runs.
pub fn attempt_uc_web_chat() -> Attempt {
    failure(
        400,
        "uc-web is a media provider — use /v1/images/generations or /v1/videos/generations",
    )
}

/// `generateMedia({prompt, kind, size, model, duration, resolution, images})`.
pub struct MediaRequest<'a> {
    pub prompt: &'a str,
    pub kind: &'a str,
    pub size: Option<&'a str>,
    pub model: Option<&'a str>,
    pub duration: Option<f64>,
    pub resolution: Option<&'a str>,
    pub images: &'a [String],
}

pub async fn generate_media(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    request: &MediaRequest<'_>,
) -> Result<Vec<(String, String)>, (u16, String)> {
    let MediaRequest {
        prompt,
        kind,
        size,
        model,
        duration,
        resolution,
        images,
    } = *request;
    if kind != "image" && kind != "video" {
        return Err((
            400,
            "uc-web supports image and video generation only".into(),
        ));
    }
    if prompt.trim().is_empty() {
        return Err((400, "prompt is required".into()));
    }
    let cookie_header = opts
        .credentials
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let session = mint_session(state, &cookie_header).await?;
    // Clerk rotates `__client` per call; persist the new value or the rotation
    // chain drifts away from the stored cookie and the next mint fails.
    persist_rotated_client(state, opts, &cookie_header, &session.rotated_client);
    let headers = uc::auth_headers(&session.jwt);

    if kind == "image" {
        let image_model = model.unwrap_or(uc::UC_DEFAULT_IMAGE_MODEL);
        if uc::image_model(image_model).is_none() {
            return Err((
                400,
                format!("Unknown UC image model \"{image_model}\" — see the provider's model list"),
            ));
        }
        let body = uc::image_body(prompt, image_model, size, resolution);
        let mut request = state
            .http
            .post(uc::UC_IMAGE_URL)
            .timeout(Duration::from_secs(120))
            .header("Content-Type", "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request
            .body(body.to_string())
            .send()
            .await
            .map_err(|error| (502u16, format!("UC image request failed: {error}")))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let detail = response.text().await.unwrap_or_default();
            return Err((
                status,
                format!(
                    "UC image request failed (HTTP {status}) {}",
                    detail.chars().take(200).collect::<String>()
                ),
            ));
        }
        let json: Value = response
            .json()
            .await
            .map_err(|_| (502u16, "UC image response was not JSON".to_string()))?;
        let result_url = json
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .ok_or((
                502u16,
                "UC image response carried no result url".to_string(),
            ))?;
        poll_result_url(state, result_url, uc::POLL_TIMEOUT_MS)
            .await
            .map_err(|message| (502u16, message))?;
        return download_binary(state, result_url)
            .await
            .map(|item| vec![item])
            .map_err(|message| (502u16, message));
    }

    let video_model = model.unwrap_or(uc::UC_DEFAULT_VIDEO_MODEL);
    let Some(spec) = uc::video_model(video_model) else {
        return Err((
            400,
            format!("Unknown UC video model \"{video_model}\" — see the provider's model list"),
        ));
    };
    let input_image = images.first();
    if input_image.is_some() && !spec.image_to_video {
        return Err((
            400,
            format!("UC video model \"{video_model}\" does not accept an input image"),
        ));
    }
    if input_image.is_none() && !spec.text_to_video {
        return Err((
            400,
            format!("UC video model \"{video_model}\" requires an input image"),
        ));
    }

    let mut blob_name: Option<String> = None;
    if let Some(reference) = input_image {
        if session.uid.is_empty() {
            return Err((
                401,
                "Could not derive the account uid — re-paste the full Cookie header".into(),
            ));
        }
        let bytes = resolve_image_bytes(state, reference)
            .await
            .map_err(|message| (502u16, message))?;
        let mut signed_request = state
            .http
            .post(uc::UC_SIGNED_URL)
            .timeout(Duration::from_secs(60))
            .header("Content-Type", "application/json");
        for (name, value) in uc::auth_headers(&session.jwt) {
            signed_request = signed_request.header(name, value);
        }
        let signed_response = signed_request
            .body(json!({"content_type": "image/png", "user_identifier": session.uid}).to_string())
            .send()
            .await
            .map_err(|error| (502u16, format!("UC signed-url request failed: {error}")))?;
        if !signed_response.status().is_success() {
            let status = signed_response.status().as_u16();
            let detail = signed_response.text().await.unwrap_or_default();
            return Err((
                status,
                format!(
                    "UC signed-url request failed (HTTP {status}) {}",
                    detail.chars().take(200).collect::<String>()
                ),
            ));
        }
        let signed: Value = signed_response
            .json()
            .await
            .map_err(|_| (502u16, "UC signed-url response was not JSON".to_string()))?;
        let signed_url = signed
            .get("signed_url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty());
        let blob = signed
            .get("blob_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let (Some(signed_url), Some(blob)) = (signed_url, blob) else {
            return Err((
                502,
                "UC signed-url response missing signed_url or blob_name".into(),
            ));
        };
        let upload = state
            .http
            .put(signed_url)
            .timeout(Duration::from_secs(120))
            .header("Content-Type", "image/png")
            .body(bytes)
            .send()
            .await
            .map_err(|error| (502u16, format!("UC input-image upload failed: {error}")))?;
        if !upload.status().is_success() {
            return Err((
                upload.status().as_u16(),
                format!("UC input-image upload failed (HTTP {})", upload.status()),
            ));
        }
        blob_name = Some(blob.to_string());
    }

    let body = uc::video_body(
        prompt,
        video_model,
        duration,
        resolution,
        blob_name.as_deref(),
    );
    let mut request = state
        .http
        .post(uc::UC_VIDEO_URL)
        .timeout(Duration::from_secs(120))
        .header("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| (502u16, format!("UC video request failed: {error}")))?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let detail = response.text().await.unwrap_or_default();
        return Err((
            status,
            format!(
                "UC video request failed (HTTP {status}) {}",
                detail.chars().take(200).collect::<String>()
            ),
        ));
    }
    let json: Value = response
        .json()
        .await
        .map_err(|_| (502u16, "UC video response was not JSON".to_string()))?;
    let result_url = json
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .ok_or((
            502u16,
            "UC video response carried no result url".to_string(),
        ))?;
    let timeout_ms = json
        .get("timeout_seconds")
        .and_then(Value::as_f64)
        .filter(|value| *value > 0.0)
        .map(|value| (value * 1000.0) as u64)
        .unwrap_or(uc::POLL_TIMEOUT_MS);
    poll_result_url(state, result_url, timeout_ms)
        .await
        .map_err(|message| (502u16, message))?;
    download_binary(state, result_url)
        .await
        .map(|item| vec![item])
        .map_err(|message| (502u16, message))
}

fn failure(status: u16, message: &str) -> Attempt {
    Attempt::Failed {
        status,
        error_text: message.to_string(),
        response: error_response(
            axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
            message,
        ),
        retry_after: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_chat_entry_point_points_at_the_media_routes() {
        match attempt_uc_web_chat() {
            Attempt::Failed {
                status, error_text, ..
            } => {
                assert_eq!(status, 400);
                assert!(error_text.contains("/v1/images/generations"));
            }
            Attempt::Success(_) => panic!("a chat request must not be served"),
            Attempt::Empty { .. } => panic!("a chat request must not be served"),
            Attempt::Error(message) => panic!("unexpected error attempt: {message}"),
        }
    }

    #[test]
    fn a_session_id_is_percent_encoded() {
        assert_eq!(url_escape("sess_1-A"), "sess_1-A");
        assert_eq!(url_escape("a b/c"), "a%20b%2Fc");
    }
}
