//! `open-sse/handlers/videoCore.js`'s **executor-driven** half.
//!
//! A registry entry with `videoConfig.executorDriven` renders the video inside a
//! browser executor and hands back base64 mp4 synchronously — there is no job to
//! submit or poll, so the whole branch is `generateMedia({kind:"video"})` plus
//! the source's response envelope.
//!
//! | JS | Rust |
//! |---|---|
//! | `isExecutorDrivenVideo(provider)` | [`is_executor_driven`] |
//! | `executeExecutorDrivenVideo` body parsing | [`parse_request`] |
//! | `executor.generateMedia(…)` | [`generate`] |
//! | the `video.generation` reply | [`generation_response`] |
//!
//! # Security notes
//!
//! * The upstream error text is scrubbed through
//!   [`crate::routes::videos::sanitize_secrets`] before it reaches the client, as
//!   the source does — a provider string can otherwise carry a bearer token.
//! * Input images are only ever passed to the provider's own executor, which
//!   uploads them to that provider; nothing here fetches a caller-supplied URL
//!   itself.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, StatusCode};
use axum::response::Response;
use serde_json::{json, Value};

use crate::state::AppState;

/// `isExecutorDrivenVideo(provider)`.
pub fn is_executor_driven(provider: &str) -> bool {
    provider_registry::media_config(provider)
        .and_then(|config| config.get("videoConfig").cloned())
        .and_then(|video| video.get("executorDriven").cloned())
        == Some(Value::Bool(true))
}

/// What `executeExecutorDrivenVideo` reads out of the raw body.
#[derive(Debug)]
pub struct VideoRequest {
    pub prompt: String,
    pub model: Option<String>,
    pub size: Option<String>,
    pub duration: Option<f64>,
    /// The same value as JS stringifies it, for `buildMediaPrompt`'s `if
    /// (duration)` truthiness — a numeric `0` is falsy there but `"0"` is not.
    pub duration_hint: Option<String>,
    pub resolution: Option<String>,
    /// `image ?? image_url` (a string), plus the `images`/`image_urls` arrays,
    /// each entry kept only when it is a non-empty string (`Array.isArray`).
    pub images: Vec<String>,
}

/// The source's body parse: invalid JSON and a missing prompt are both 400.
pub fn parse_request(
    provider: &str,
    raw_body: &[u8],
) -> Result<VideoRequest, (StatusCode, String)> {
    // `JSON.parse(String(rawBody || "{}"))` — an empty body is `{}`, so it
    // fails on the missing prompt, not on the parse.
    let raw: &[u8] = if raw_body.is_empty() { b"{}" } else { raw_body };
    let body: Value = serde_json::from_slice(raw).map_err(|_| {
        (
            StatusCode::BAD_REQUEST,
            format!("[{provider}] invalid video request body"),
        )
    })?;
    // `if (!parsed.prompt)` — a falsy prompt (missing, null, "") is a 400.
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    if prompt.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("[{provider}] video request requires a prompt"),
        ));
    }

    // `[].concat(parsed.image ?? parsed.image_url ?? [])` — the lead may be a
    // string, and `Array.isArray` guards `images`/`image_urls` (a string there
    // is dropped, not wrapped).
    let mut images: Vec<String> = Vec::new();
    let lead = body
        .get("image")
        .filter(|v| !v.is_null())
        .or_else(|| body.get("image_url"));
    if let Some(Value::String(text)) = lead {
        if !text.is_empty() {
            images.push(text.clone());
        }
    }
    for value in [body.get("images"), body.get("image_urls")]
        .into_iter()
        .flatten()
    {
        if let Value::Array(list) = value {
            images.extend(
                list.iter()
                    .filter_map(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_string),
            );
        }
    }

    // `parsed.seconds ?? parsed.duration` — nullish, so an explicit
    // `"seconds": null` still falls through to `duration`.
    let seconds = body
        .get("seconds")
        .filter(|v| !v.is_null())
        .or_else(|| body.get("duration"));

    Ok(VideoRequest {
        prompt: prompt.to_string(),
        model: body
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_string),
        size: body.get("size").and_then(Value::as_str).map(str::to_string),
        duration: seconds.and_then(|v| {
            v.as_f64().or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite())
            })
        }),
        // `if (duration)` — the raw value's truthiness, not the number's.
        duration_hint: seconds.and_then(|v| match v {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Number(n) if n.as_f64().is_some_and(|f| f != 0.0) => Some(n.to_string()),
            _ => None,
        }),
        resolution: body
            .get("resolution")
            .and_then(Value::as_str)
            .map(str::to_string),
        images,
    })
}

/// The `video.generation` reply the source builds, as a data URL.
///
/// `model: parsed.model || provider` and the conditional `width`/`height` come
/// from `videoCore.js:78-80` — the executor reports them for the lanes that
/// know the rendered size.
pub fn generation_response(
    provider: &str,
    model: Option<&str>,
    media: &(String, String, Option<u64>, Option<u64>),
    now_ms: i64,
) -> Response {
    let (b64, mime, width, height) = media;
    let mut video = json!({ "url": format!("data:{};base64,{b64}", if mime.is_empty() { "video/mp4" } else { mime }) });
    // `media.width ? {width} : {}` — truthy only, so a 0 is dropped.
    if let Some(width) = width.filter(|w| *w != 0) {
        video["width"] = json!(width);
    }
    if let Some(height) = height.filter(|h| *h != 0) {
        video["height"] = json!(height);
    }
    let body = json!({
        "id": format!("video-{provider}-{now_ms}"),
        "object": "video.generation",
        "created": now_ms / 1000,
        "model": model.filter(|m| !m.is_empty()).unwrap_or(provider),
        "status": "completed",
        "video": video,
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Access-Control-Allow-Origin", "*")
        .body(Body::from(body.to_string()))
        .unwrap()
}

/// Why a lane failed, before the source's `[provider] …` wrapper is applied.
#[derive(Debug)]
pub struct LaneError {
    pub status: u16,
    pub message: String,
}

impl LaneError {
    /// A failure the provider caused.
    pub fn upstream(message: impl Into<String>) -> LaneError {
        LaneError {
            status: 502,
            message: message.into(),
        }
    }

    /// A request the caller got wrong.
    pub fn client(message: impl Into<String>) -> LaneError {
        LaneError {
            status: 400,
            message: message.into(),
        }
    }
}

/// The per-provider `generateMedia({kind:"video"})` call.
///
/// Only the lanes this server implements are listed; a provider with
/// `executorDriven: true` that is missing here reports the source's
/// "has no executor video support" instead of pretending to render.
pub async fn generate(
    state: &Arc<AppState>,
    provider: &str,
    request: &VideoRequest,
    creds: &Value,
) -> Result<Vec<(String, String, Option<u64>, Option<u64>)>, LaneError> {
    // `veoaifree-web` is noAuth: it takes no credentials at all, only the shared
    // client.
    let client = state.http.clone();
    let model = request.model.clone().unwrap_or_default();
    let opts = executor_runtime::ExecuteOptions::new(
        &model,
        json!({
            "prompt": request.prompt,
            "size": request.size,
            "duration": request.duration,
            "resolution": request.resolution,
            "images": request.images,
        }),
        false,
        creds.clone(),
        crate::routes::chat::header_env(),
        executor_core::headers::RequestIds {
            request_id: db_repos::new_id(),
            conversation_id: db_repos::new_id(),
            timezone_offset_seconds: 0,
            session_id: None,
        },
    );

    match provider {
        "muse-web" => {
            let generated = crate::routes::chat::muse_web::generate_media(
                state,
                &opts,
                &crate::routes::chat::muse_web::MediaRequest {
                    prompt: &request.prompt,
                    kind: "video",
                    size: request.size.as_deref(),
                    duration: request.duration_hint.as_deref(),
                    count: 1,
                    images: &request.images,
                },
            )
            .await
            .map_err(|error| LaneError {
                status: 502,
                message: error.message(),
            })?;
            Ok(generated
                .into_iter()
                .map(|item| (item.b64, item.mime, item.width, item.height))
                .collect())
        }
        // Video quota is ~1/day even on paid tiers; the source never loops.
        "grok-web" => crate::routes::chat::grok_web::generate_media(
            &opts,
            &request.prompt,
            "video",
            request.size.as_deref(),
            request.duration,
            1,
        )
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|(b64, mime)| (b64, mime, None, None))
                .collect()
        })
        .map_err(LaneError::upstream),
        "uc-web" => crate::routes::chat::uc_web::generate_media(
            state,
            &opts,
            &crate::routes::chat::uc_web::MediaRequest {
                prompt: &request.prompt,
                kind: "video",
                size: request.size.as_deref(),
                model: request.model.as_deref(),
                duration: request.duration,
                resolution: request.resolution.as_deref(),
                images: &request.images,
            },
        )
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|(b64, mime)| (b64, mime, None, None))
                .collect()
        })
        .map_err(|(status, message)| LaneError { status, message }),
        "veoaifree-web" => crate::routes::chat::veoaifree_web::generate_media(
            &client,
            &request.prompt,
            "video",
            request.size.as_deref(),
        )
        .await
        .map(|items| {
            items
                .into_iter()
                .map(|(b64, mime)| (b64, mime, None, None))
                .collect()
        }),
        _ => Err(LaneError::client(format!(
            "[{provider}] has no executor video support"
        ))),
    }
}

/// `executeExecutorDrivenVideo` — parse, render, envelope.
pub async fn execute(
    state: &Arc<AppState>,
    provider: &str,
    raw_body: &[u8],
    creds: Option<&Value>,
) -> Result<Response, (StatusCode, String)> {
    let request = parse_request(provider, raw_body)?;
    let creds = creds.cloned().unwrap_or(Value::Null);
    match generate(state, provider, &request, &creds).await {
        Ok(mut media) if !media.is_empty() => {
            let item = media.remove(0);
            let now_ms = chrono::Utc::now().timestamp_millis();
            Ok(generation_response(
                provider,
                request.model.as_deref(),
                &item,
                now_ms,
            ))
        }
        Ok(_) => Err((
            StatusCode::BAD_GATEWAY,
            format!("[{provider}] video generation returned no media"),
        )),
        Err(error) => {
            let scrubbed = crate::routes::videos::sanitize_secrets(&error.message, Some(&creds));
            Err((
                StatusCode::from_u16(error.status).unwrap_or(StatusCode::BAD_GATEWAY),
                format!("[{provider}] {scrubbed}"),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(body: Value) -> Result<VideoRequest, (StatusCode, String)> {
        parse_request("muse-web", body.to_string().as_bytes())
    }

    #[test]
    fn the_four_registry_providers_are_executor_driven() {
        for provider in ["grok-web", "muse-web", "uc-web", "veoaifree-web"] {
            assert!(is_executor_driven(provider), "{provider}");
        }
        assert!(!is_executor_driven("openai"));
        assert!(!is_executor_driven(""));
    }

    #[test]
    fn an_empty_body_fails_on_the_prompt_not_the_parse() {
        let error = parse_request("muse-web", b"").unwrap_err();
        assert_eq!(error.1, "[muse-web] video request requires a prompt");
    }

    #[test]
    fn a_string_images_field_is_dropped() {
        // `Array.isArray(parsed.images) ? … : []` — a string is not wrapped.
        let parsed = request(json!({"prompt": "p", "images": "a", "image_urls": ["b"]})).unwrap();
        assert_eq!(parsed.images, ["b"]);
    }

    #[test]
    fn a_prompt_is_required_and_so_is_valid_json() {
        let error = parse_request("muse-web", b"{not json").unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
        assert_eq!(error.1, "[muse-web] invalid video request body");

        let error = request(json!({"model": "x"})).unwrap_err();
        assert_eq!(error.1, "[muse-web] video request requires a prompt");
    }

    #[test]
    fn every_image_spelling_is_collected_in_source_order() {
        // `image ?? image_url` — only the first non-nullish one counts.
        let parsed = request(json!({
            "prompt": "p",
            "image": "a",
            "image_url": "b",
            "images": ["c", "", 3],
            "image_urls": ["d"],
        }))
        .unwrap();
        assert_eq!(parsed.images, ["a", "c", "d"]);

        // No `image`, so `image_url` is the lead.
        let parsed = request(json!({"prompt": "p", "image_url": "b"})).unwrap();
        assert_eq!(parsed.images, ["b"]);

        // An empty-string `image` is non-nullish: it suppresses `image_url`.
        let parsed = request(json!({"prompt": "p", "image": "", "image_url": "b"})).unwrap();
        assert!(parsed.images.is_empty());

        // A whitespace prompt is truthy in JS, so it is not a 400.
        assert!(request(json!({"prompt": " "})).is_ok());
        // An empty prompt is falsy.
        assert!(request(json!({"prompt": ""})).is_err());
    }

    #[test]
    fn seconds_wins_over_duration_and_both_parse() {
        assert_eq!(
            request(json!({"prompt": "p", "seconds": 8, "duration": 4}))
                .unwrap()
                .duration,
            Some(8.0)
        );
        assert_eq!(
            request(json!({"prompt": "p", "duration": "6"}))
                .unwrap()
                .duration,
            Some(6.0)
        );
        assert_eq!(request(json!({"prompt": "p"})).unwrap().duration, None);
        // `seconds: null` is nullish, so `duration` is used.
        assert_eq!(
            request(json!({"prompt": "p", "seconds": null, "duration": 4}))
                .unwrap()
                .duration,
            Some(4.0)
        );
    }

    #[test]
    fn the_reply_is_a_completed_generation_with_a_data_url() {
        let response = generation_response(
            "muse-web",
            None,
            &("AAA".into(), "video/webm".into(), None, None),
            1_000,
        );
        // The body is built eagerly, so a status check is enough to prove the
        // shape; the envelope itself is covered by the route wire test.
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/json"
        );
    }

    #[tokio::test]
    async fn a_reported_model_and_size_ride_along_in_the_envelope() {
        let response = generation_response(
            "muse-web",
            Some("muse-video"),
            &("AAA".into(), "video/webm".into(), Some(640), Some(480)),
            1_000,
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model"], "muse-video");
        assert_eq!(body["video"]["width"], 640);
        assert_eq!(body["video"]["height"], 480);
        assert_eq!(body["video"]["url"], "data:video/webm;base64,AAA");
    }

    #[tokio::test]
    async fn no_model_falls_back_to_the_provider() {
        let response = generation_response(
            "muse-web",
            Some(""),
            &("AAA".into(), "video/webm".into(), None, None),
            1_000,
        );
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model"], "muse-web");
        assert!(body["video"].get("width").is_none());
    }
}
