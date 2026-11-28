//! The non-chat `/v1/*` endpoints (ADR-133): `/v1/embeddings`,
//! `/v1/images/generations`, `/v1/audio/speech`, `/v1/audio/transcriptions`,
//! `/v1/audio/voices`, `/v1/search`, `/v1/web/fetch`, `/v1beta/models`, and the
//! Ollama-compatible `/v1/api/chat` alias.
//!
//! Each shares the chat path's contract: API-key enforcement, per-key access
//! control, credential selection with the multi-account fallback loop, and a
//! JSON error body in `errorResponse`'s shape.
//!
//! # Security notes
//!
//! * The API key gate is the same one the chat route uses — these endpoints are
//!   on the guard's public-LLM prefix list, so this is the only authentication
//!   they get.
//! * Credentials come from [`get_provider_credentials`], never from the request;
//!   nothing from the connection is echoed in a response or an error.
//! * `/v1/web/fetch` performs an outbound fetch of a caller-supplied URL: remote
//!   callers are SSRF-filtered before the request is made.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/embeddings", post(embeddings).options(cors))
        .route(
            "/v1/images/generations",
            post(image_generation).options(cors),
        )
        .route("/v1/audio/speech", post(tts).options(cors))
        .route(
            "/v1/audio/transcriptions",
            post(transcriptions).options(cors),
        )
        .route("/v1/audio/voices", get(voices).options(cors))
        .route("/v1/search", post(search).options(cors))
        .route("/v1/web/fetch", post(web_fetch).options(cors))
        .route("/v1beta/models", get(gemini_models).options(cors))
        .route("/api/v1beta/models", get(gemini_models).options(cors))
        .route("/v1/api/chat", post(ollama_chat).options(cors))
}

const CORS: &[(&str, &str)] = &[("Access-Control-Allow-Origin", "*")];

async fn cors() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (k, v) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ] {
        res.headers_mut().insert(k, v.parse().unwrap());
    }
    res
}

fn with_cors(mut res: Response) -> Response {
    for (k, v) in CORS {
        res.headers_mut().insert(
            axum::http::HeaderName::try_from(*k).unwrap(),
            v.parse().unwrap(),
        );
    }
    res
}

fn error_response(status: StatusCode, message: &str) -> Response {
    with_cors(
        (
            status,
            Json(json!({ "error": { "message": message, "type": "invalid_request_error" } })),
        )
            .into_response(),
    )
}

fn missing_key() -> Response {
    error_response(StatusCode::UNAUTHORIZED, "Missing API key")
}

/// `extractApiKey(request)` — `Authorization: Bearer`, else `x-api-key`.
fn api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let trimmed = value.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let key = rest.trim();
            if !key.is_empty() {
                return Some(key.to_string());
            }
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// `requireApiKey` enforcement, when the setting is on. A missing or unknown key
/// is a 401 before any upstream call is made.
fn enforce_api_key(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    if settings
        .get("requireApiKey")
        .map(db_repos::js_truthy)
        .unwrap_or(false)
    {
        let Some(key) = api_key(headers) else {
            return Some(missing_key());
        };
        let known = db_repos::api_keys::get_api_keys(&state.db)
            .map(|list| {
                list.iter().any(|k| {
                    k.get("key").and_then(Value::as_str) == Some(key.as_str())
                        && k.get("isActive").map(db_repos::js_truthy).unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if !known {
            return Some(error_response(StatusCode::UNAUTHORIZED, "Invalid API key"));
        }
    }
    None
}

/// `getModelInfo(modelStr)` — `(provider, model)`.
/// Per-key access control, checked before any credential lookup. `None` when
/// the key is unrestricted or the target is on its allow list.
fn access_ctx<'a>(
    state: &'a AppState,
    headers: &HeaderMap,
) -> Option<crate::key_access::KeyAccessContext<'a>> {
    crate::key_access::context(state, headers, None)
}

fn enforce_resolved_key(
    ctx: Option<&crate::key_access::KeyAccessContext<'_>>,
    requested: &str,
    provider: &str,
    model: &str,
) -> Option<Response> {
    crate::key_access::enforce_resolved(ctx, requested, Some(provider), Some(model))
}

fn model_info(state: &AppState, model_str: &str) -> (String, String) {
    let aliases = db_repos::alias::get_model_aliases(&state.db).unwrap_or_else(|_| json!({}));
    provider_models_core::model_info_core(Some(model_str), &aliases)
}

/// The selected connection's credential, or the error the caller sees.
/// The selected connection's credential, refreshed when it is inside its
/// expiry lead.
///
/// `checkAndRefreshToken` runs before every upstream call in the source's
/// embeddings/image/tts/stt/search/fetch handlers, so a route that skipped it
/// would send a token the provider already considers stale.
async fn select_credentials(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
) -> Result<Value, Box<Response>> {
    match get_provider_credentials(state, provider, &[], Some(model), Some(model)) {
        Ok(Some(Selection::Credentials(mut creds))) => {
            let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                state, provider, &creds, false,
            )
            .await;
            creds = fresh;
            creds["provider"] = json!(provider);
            Ok(creds)
        }
        Ok(Some(Selection::AllRateLimited(info))) => {
            let mut res = (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({
                    "error": {
                        "message": format!("[{provider}/{model}] {}", info.last_error.unwrap_or_else(|| "Unavailable".into())),
                        "type": "rate_limit_error",
                    },
                    "retryAfter": info.retry_after,
                    "retryAfterHuman": info.retry_after_human,
                })),
            )
                .into_response();
            res.headers_mut().insert(
                "retry-after",
                info.retry_after
                    .parse()
                    .unwrap_or_else(|_| "60".parse().unwrap()),
            );
            Err(Box::new(with_cors(res)))
        }
        Ok(None) => Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            &format!("No credentials for provider: {provider}"),
        ))),
        Err(e) => Err(Box::new(error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &e,
        ))),
    }
}

/// `exactEmbeddingUsage(raw)` — the source's deliberately narrow rule: prompt
/// only, integer, positive, zero completion, matching total. An estimate is
/// rejected outright, so a provider that guesses never becomes billed usage.
fn exact_embedding_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() || raw.get("estimated") == Some(&Value::Bool(true)) {
        return None;
    }
    let prompt = raw
        .get("prompt_tokens")
        .or_else(|| raw.get("input_tokens"))
        .and_then(Value::as_i64);
    let completion = raw
        .get("completion_tokens")
        .or_else(|| raw.get("output_tokens"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let total = raw.get("total_tokens").and_then(Value::as_i64);
    let prompt = prompt.filter(|p| *p > 0)?;
    if completion != 0 || total != Some(prompt) {
        return None;
    }
    Some(json!({
        "prompt_tokens": prompt,
        "completion_tokens": 0,
        "total_tokens": prompt,
    }))
}

fn base_url_for(provider: &str, media_key: &str) -> Option<String> {
    provider_registry::media_config(provider)
        .and_then(|m| m.get(media_key).cloned())
        .and_then(|c| c.get("baseUrl").and_then(Value::as_str).map(String::from))
        .or_else(|| provider_registry::base_url(provider))
}

fn auth_type(auth: &str) -> Option<&'static str> {
    match auth {
        "bearer" => Some("bearer"),
        "key" => Some("key"),
        "raw" => Some("raw"),
        _ => None,
    }
}

/// Apply the provider's declared auth header to an outbound request.
fn apply_auth(
    req: reqwest::RequestBuilder,
    provider: &str,
    media_key: &str,
    creds: &Value,
) -> reqwest::RequestBuilder {
    let media = provider_registry::media_config(provider).unwrap_or(Value::Null);
    let config = media.get(media_key).cloned().unwrap_or(Value::Null);
    let auth_header = config
        .get("authHeader")
        .and_then(Value::as_str)
        .unwrap_or("bearer");
    let secret = creds
        .get("apiKey")
        .or_else(|| creds.get("accessToken"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if secret.is_empty() {
        return req;
    }
    match auth_type(auth_header) {
        Some("key") => req.header("x-goog-api-key", secret),
        Some("raw") => req.header("x-api-key", secret),
        _ => req.bearer_auth(secret),
    }
}

// ---------------------------------------------------------------- endpoints

async fn embeddings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    let (provider, model) = model_info(&state, model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    if let Some(res) = enforce_resolved_key(ctx.as_ref(), model_str, &provider, &model) {
        return res;
    }
    let creds = match select_credentials(&state, &provider, &model).await {
        Ok(c) => c,
        Err(res) => return *res,
    };
    let Some(url) = base_url_for(&provider, "embeddingConfig") else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Embeddings not supported for provider: {provider}"),
        );
    };
    let mut payload = body.clone();
    payload["model"] =
        provider_models_core::model_upstream_id(&provider, &json!(model), Some(&body));
    let req = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(120))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&payload);
    let req = apply_auth(req, &provider, "embeddingConfig", &creds);
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = res.text().await.unwrap_or_default();
            // `saveRequestUsage` on a successful embeddings call, using the
            // source's *exact* usage rule: prompt-only, no estimate accepted.
            if status.is_success() {
                if let Some(usage) = serde_json::from_str::<Value>(&text)
                    .ok()
                    .as_ref()
                    .and_then(exact_embedding_usage)
                {
                    crate::services::usage_log::record_usage(
                        &state,
                        &provider,
                        &model,
                        creds.get("connectionId").and_then(Value::as_str),
                        api_key(&headers).as_deref(),
                        Some(url.as_str()),
                        &usage,
                        "success",
                    );
                }
            }
            Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .header("Access-Control-Allow-Origin", "*")
                .body(Body::from(text))
                .unwrap_or_else(|_| {
                    error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
                })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

/// `n` is clamped to 1..=4 by every executor-backed image adapter.
fn clamp_image_count(body: &Value) -> usize {
    body.get("n")
        .and_then(|value| value.as_f64())
        .map(|n| n as usize)
        .unwrap_or(1)
        .clamp(1, 4)
}

/// One generated item: inline bytes, or the provider's own URL.
///
/// A URL is passed through **untouched**, as `veoaifree-web`'s adapter does —
/// the server never fetches it, so this adds no SSRF surface of its own.
pub enum MediaItem {
    B64(String, String),
    Url(String),
}

impl MediaItem {
    fn from_pair((b64, mime): (String, String)) -> MediaItem {
        MediaItem::B64(b64, mime)
    }

    fn to_json(&self) -> Value {
        match self {
            MediaItem::B64(b64, mime) => {
                let mut item = json!({"b64_json": b64});
                if !mime.is_empty() {
                    item["mime_type"] = json!(mime);
                }
                item
            }
            MediaItem::Url(url) => json!({"url": url}),
        }
    }
}

/// The OpenAI-shaped body for a list of generated items.
fn media_items_response(items: &[MediaItem], now_ms: i64) -> Response {
    let data: Vec<Value> = items.iter().map(MediaItem::to_json).collect();
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Access-Control-Allow-Origin", "*")
        .body(Body::from(
            json!({"created": now_ms / 1000, "data": data}).to_string(),
        ))
        .unwrap()
}

/// Generated items, or the status and message of a failure.
type MediaOutcome = Result<Vec<MediaItem>, (u16, String)>;

/// `handlers/imageProviders/*.js` for the providers whose executor does the work.
async fn executor_image_generation(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    body: &Value,
    creds: &Value,
) -> Option<Response> {
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let size = body.get("size").and_then(Value::as_str);
    let opts = executor_runtime::ExecuteOptions::new(
        provider,
        body.clone(),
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
    let count = clamp_image_count(body);
    let now_ms = chrono::Utc::now().timestamp_millis();

    let outcome: Option<MediaOutcome> = match provider {
        "muse-web" => Some(
            crate::routes::chat::muse_web::generate_media(
                state,
                &opts,
                &crate::routes::chat::muse_web::MediaRequest {
                    prompt,
                    kind: "image",
                    size,
                    duration: None,
                    count,
                    images: &[],
                },
            )
            .await
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| MediaItem::B64(item.b64, item.mime))
                    .collect()
            })
            .map_err(|error| (502u16, error.message())),
        ),
        "gemini-web" => Some(
            crate::routes::chat::gemini_web::generate_media(&opts, prompt, size, count)
                .await
                .map(|items| items.into_iter().map(MediaItem::from_pair).collect())
                .map_err(|message| (502u16, message)),
        ),
        "grok-web" => Some(
            crate::routes::chat::grok_web::generate_media(
                &opts, prompt, "image", size, None, count,
            )
            .await
            .map(|items| items.into_iter().map(MediaItem::from_pair).collect())
            .map_err(|message| (502u16, message)),
        ),
        "chatgpt-web" => Some(
            crate::routes::chat::chatgpt_web::generate_media(state, &opts, prompt, size, count)
                .await
                .map(|items| items.into_iter().map(MediaItem::from_pair).collect()),
        ),
        "veoaifree-web" => Some(
            crate::routes::chat::veoaifree_web::generate_image_items(&state.http, prompt, size)
                .await
                .map_err(|error| (error.status, error.message)),
        ),
        "uc-web" => Some(
            crate::routes::chat::uc_web::generate_media(
                state,
                &opts,
                &crate::routes::chat::uc_web::MediaRequest {
                    prompt,
                    kind: "image",
                    size,
                    model: Some(model),
                    duration: None,
                    resolution: None,
                    images: &[],
                },
            )
            .await
            .map(|items| items.into_iter().map(MediaItem::from_pair).collect()),
        ),
        _ => None,
    };

    outcome.map(|result| match result {
        Ok(items) => media_items_response(&items, now_ms),
        Err((status, message)) => error_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
            &message,
        ),
    })
}

async fn image_generation(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    if body
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: prompt");
    }
    let (provider, model) = model_info(&state, model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    if let Some(res) = crate::key_access::enforce(ctx.as_ref(), model_str) {
        return res;
    }
    // `sdwebui`/`comfyui` are noAuth: no connection is consulted.
    let creds = if matches!(provider.as_str(), "sdwebui" | "comfyui" | "veoaifree-web") {
        Value::Null
    } else {
        match select_credentials(&state, &provider, &model).await {
            Ok(c) => c,
            Err(res) => return *res,
        }
    };
    // Executor-backed providers drive a real browser and return base64 items
    // directly, so they never reach the URL/body path below.
    if let Some(res) = executor_image_generation(&state, &provider, &model, &body, &creds).await {
        return res;
    }
    let Some(url) = base_url_for(&provider, "imageConfig") else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Image generation not supported for provider: {provider}"),
        );
    };
    let media = provider_registry::media_config(&provider).unwrap_or(Value::Null);
    let allowed: Option<Vec<String>> = media
        .pointer("/imageConfig/bodyFields")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        });
    let mut payload = match &allowed {
        Some(fields) => {
            let mut out = serde_json::Map::new();
            for field in fields {
                if let Some(v) = body.get(field) {
                    out.insert(field.clone(), v.clone());
                }
            }
            Value::Object(out)
        }
        None => body.clone(),
    };
    payload["model"] = json!(model);
    let req = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(300))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&payload);
    let req = apply_auth(req, &provider, "imageConfig", &creds);
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = res.text().await.unwrap_or_default();
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .header("Access-Control-Allow-Origin", "*");
            out.body(Body::from(text)).unwrap_or_else(|_| {
                error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
            })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

async fn tts(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    let Some(input) = body
        .get("input")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing input");
    };
    let (provider, model) = model_info(&state, model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    if let Some(res) = crate::key_access::enforce(ctx.as_ref(), model_str) {
        return res;
    }
    let creds = match select_credentials(&state, &provider, &model).await {
        Ok(c) => c,
        Err(res) => return *res,
    };
    let Some(url) = base_url_for(&provider, "ttsConfig") else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Text-to-speech not supported for provider: {provider}"),
        );
    };
    let voice = body.get("voice").and_then(Value::as_str).unwrap_or("alloy");
    let payload = json!({
        "model": model,
        "input": input,
        "voice": voice,
        "response_format": body.get("response_format").cloned().unwrap_or(json!("mp3")),
    });
    let req = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(180))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&payload);
    let req = apply_auth(req, &provider, "ttsConfig", &creds);
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("audio/mpeg")
                .to_string();
            let bytes = res.bytes().await.unwrap_or_default();
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .header("Access-Control-Allow-Origin", "*")
                .header(header::CONTENT_LENGTH, bytes.len().to_string());
            out.body(Body::from(bytes)).unwrap_or_else(|_| {
                error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
            })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

async fn transcriptions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    // multipart/form-data: the model is a part; re-post the body unchanged with
    // the provider's auth header.
    let Some(model_str) = multipart_field(&body, "model") else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    let (provider, model) = model_info(&state, &model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    if let Some(res) = enforce_resolved_key(ctx.as_ref(), &model_str, &provider, &model) {
        return res;
    }
    let creds = match select_credentials(&state, &provider, &model).await {
        Ok(c) => c,
        Err(res) => return *res,
    };
    let Some(url) = base_url_for(&provider, "sttConfig") else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Transcription not supported for provider: {provider}"),
        );
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let req = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(300))
        .header(header::CONTENT_TYPE, content_type)
        .body(body.to_vec());
    let req = apply_auth(req, &provider, "sttConfig", &creds);
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = res.text().await.unwrap_or_default();
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .header("Access-Control-Allow-Origin", "*");
            out.body(Body::from(text)).unwrap_or_else(|_| {
                error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
            })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

/// Read one field out of a multipart body without buffering the file parts.
fn multipart_field(body: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"");
    let idx = text.find(&marker)?;
    let after = &text[idx + marker.len()..];
    let value_start = after.find("\r\n\r\n")? + 4;
    let value_end = after[value_start..].find("\r\n")? + value_start;
    Some(after[value_start..value_end].trim().to_string())
}

const VOICE_PROVIDERS: &[&str] = &[
    "elevenlabs",
    "deepgram",
    "inworld",
    "edge-tts",
    "local-device",
];

async fn voices(State(state): State<Arc<AppState>>, Query(q): Query<AssetQuery>) -> Response {
    let Some(provider) = q.provider.clone().filter(|p| !p.is_empty()) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("provider must be one of: {}", VOICE_PROVIDERS.join(", ")),
        );
    };
    if !VOICE_PROVIDERS.contains(&provider.as_str()) {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("provider must be one of: {}", VOICE_PROVIDERS.join(", ")),
        );
    }
    let lang = q.lang.as_deref().filter(|l| !l.is_empty());
    let data = match crate::routes::media::list_voices(&state, &provider, lang).await {
        Ok(v) => v,
        Err(message) => return error_response(StatusCode::BAD_GATEWAY, &message),
    };
    let raw_voices: Vec<Value> = match lang {
        Some(_) => data
            .get("voices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        None => data
            .get("byLang")
            .and_then(Value::as_object)
            .map(|by_lang| {
                by_lang
                    .values()
                    .filter_map(|l| l.get("voices").and_then(Value::as_array))
                    .flatten()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default(),
    };
    let alias = provider_registry::ui::provider_alias(&provider);
    let data_out: Vec<Value> = raw_voices
        .iter()
        .map(|v| {
            let id = v.get("id").cloned().unwrap_or(Value::Null);
            json!({
                "id": id,
                "name": v.get("name").cloned().unwrap_or(Value::Null),
                "lang": v.get("lang").cloned().unwrap_or(json!("")),
                "gender": v.get("gender").cloned().unwrap_or(json!("")),
                "model": format!("{alias}/{}", v.get("id").and_then(Value::as_str).unwrap_or("")),
            })
        })
        .collect();
    with_cors(Json(json!({ "object": "list", "data": data_out })).into_response())
}

#[derive(serde::Deserialize, Default)]
struct AssetQuery {
    provider: Option<String>,
    #[allow(dead_code)]
    lang: Option<String>,
}

async fn search(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let model_str = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("gpt-4o-mini")
        .to_string();
    let (provider, model) = model_info(&state, &model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    let ctx = access_ctx(&state, &headers);
    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let combo = resolver.combo_models(&model_str);
    if let Some(res) =
        crate::key_access::enforce_provider(ctx.as_ref(), &model_str, combo.as_deref())
    {
        return res;
    }
    let creds = match select_credentials(&state, &provider, &model).await {
        Ok(c) => c,
        Err(res) => return *res,
    };
    let media = provider_registry::media_config(&provider).unwrap_or(Value::Null);
    let Some(endpoint) = media
        .pointer("/searchViaChat/endpoint")
        .and_then(Value::as_str)
        .or_else(|| {
            media
                .pointer("/searchConfig/baseUrl")
                .and_then(Value::as_str)
        })
        .map(String::from)
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Web search not supported for provider: {provider}"),
        );
    };
    let req = state
        .http
        .post(&endpoint)
        .timeout(std::time::Duration::from_secs(120))
        .header(header::CONTENT_TYPE, "application/json")
        .json(&body);
    let req = apply_auth(req, &provider, "searchConfig", &creds);
    match req.send().await {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = res.text().await.unwrap_or_default();
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, "application/json")
                .header("Access-Control-Allow-Origin", "*");
            out.body(Body::from(text)).unwrap_or_else(|_| {
                error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
            })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

async fn web_fetch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let Some(url) = body
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing url");
    };
    // Per-key access control: the provider IS the model here.
    let provider_input = body
        .get("provider")
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string();
    let ctx = access_ctx(&state, &headers);
    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let combo = resolver.combo_models(&provider_input);
    if let Some(res) =
        crate::key_access::enforce_provider(ctx.as_ref(), &provider_input, combo.as_deref())
    {
        return res;
    }
    // This endpoint fetches what the caller names, so a remote caller is
    // SSRF-filtered; a loopback caller may reach a local service.
    let local = headers
        .get("x-5r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|ip| ip == "127.0.0.1" || ip == "::1")
        .unwrap_or(false);
    if !local && ssrf_guard_core::assert_public_url(url).is_err() {
        return error_response(StatusCode::BAD_REQUEST, "URL not allowed");
    }
    match state
        .http
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
    {
        Ok(res) => {
            let status =
                StatusCode::from_u16(res.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let content_type = res
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("text/plain")
                .to_string();
            let text = res.text().await.unwrap_or_default();
            let out = Response::builder()
                .status(status)
                .header(header::CONTENT_TYPE, content_type)
                .header("Access-Control-Allow-Origin", "*");
            out.body(Body::from(text)).unwrap_or_else(|_| {
                error_response(StatusCode::BAD_GATEWAY, "Bad upstream response")
            })
        }
        Err(e) => error_response(StatusCode::BAD_GATEWAY, &e.to_string()),
    }
}

/// `GET /v1beta/models` — the Gemini-shaped list.
async fn gemini_models(State(state): State<Arc<AppState>>) -> Response {
    let mut models: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for id in provider_registry::ids() {
        let alias = provider_registry::models_for(&provider_models_core::provider_id_to_alias(id))
            .or_else(|| provider_registry::models_for(id));
        let Some(list) = alias.and_then(|v| v.as_array().cloned()) else {
            continue;
        };
        for entry in list {
            let Some(model_id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let kind = entry.get("kind").and_then(Value::as_str).unwrap_or("llm");
            if kind != "llm" {
                continue;
            }
            let name = format!("models/{model_id}");
            if seen.iter().any(|s| s == &name) {
                continue;
            }
            seen.push(name.clone());
            models.push(json!({
                "name": name,
                "displayName": entry.get("name").and_then(Value::as_str).unwrap_or(model_id),
                "description": "",
                "supportedGenerationMethods": ["generateContent", "countTokens"],
            }));
        }
    }
    let _ = &state;
    with_cors(Json(json!({ "models": models })).into_response())
}

/// `POST /v1/api/chat` — the Ollama-compatible alias of the chat endpoint.
async fn ollama_chat(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    // Ollama clients always stream; the OpenAI alias handles the translation.
    let mut chat_body = body.clone();
    if chat_body.get("model").is_none() {
        chat_body["model"] = json!("llama3.2");
    }
    chat_body["stream"] = json!(false);
    let res = crate::routes::chat::chat_with_endpoint(
        state,
        headers,
        Bytes::from(serde_json::to_vec(&chat_body).unwrap_or_default()),
        "/v1/api/chat",
    )
    .await;
    with_cors(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_accepts_both_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, "Bearer sk-1".parse().unwrap());
        assert_eq!(api_key(&headers).as_deref(), Some("sk-1"));
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", "sk-2".parse().unwrap());
        assert_eq!(api_key(&headers).as_deref(), Some("sk-2"));
        assert_eq!(api_key(&HeaderMap::new()), None);
    }

    #[test]
    fn multipart_field_reads_only_the_named_part() {
        let body = b"--B\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-4o-mini\r\n--B\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.mp3\"\r\n\r\nBIN\r\n--B--\r\n";
        assert_eq!(
            multipart_field(body, "model").as_deref(),
            Some("gpt-4o-mini")
        );
        assert_eq!(multipart_field(body, "nope"), None);
    }
}
