//! `/v1beta/models/{*path}` — `src/app/api/v1beta/models/[...path]/route.js`
//! (ADR-140).
//!
//! Two paths share this URL:
//!
//! * **Gemini-native TTS** (`gemini-tts*` models, or a body asking for the
//!   `AUDIO` modality): forwarded straight to `generativelanguage.googleapis.com`
//!   with the connection's own key, never through the chat pipeline — the audio
//!   response is binary and would not survive a translation hop.
//! * **Everything else**: the Gemini body is converted to the internal/OpenAI
//!   shape, run through the chat pipeline, and the answer converted back to
//!   `GenerateContentResponse` (or Gemini SSE for `:streamGenerateContent`).
//!
//! Streaming is chosen by the **URL action suffix**, not a body field — that is
//! the Gemini API convention and what `@google/genai` sends.
//!
//! # Security notes
//!
//! * The model id reaches the upstream URL, so it is validated against the
//!   Gemini charset (`[A-Za-z0-9_.:-]+`) — no `/`, no `..`, no scheme change.
//! * Both paths enforce `requireApiKey` and per-key access control before any
//!   credential lookup.
//! * The Gemini-native path deletes `content-encoding`/`content-length` from the
//!   forwarded response: the body was decoded on the way in, so passing the
//!   upstream compression headers through makes clients decompress plain bytes.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

const GEMINI_NATIVE_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/models";
const GEMINI_NATIVE_MODEL_CHARS: &str =
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_.:-";

/// `/v1beta/*` and the internal `/api/v1beta/*` its rewrite targets — the same
/// table under both, exactly like [`crate::routes::v1`] does for `/v1`.
pub fn router() -> Router<Arc<AppState>> {
    under("/v1beta").merge(under("/api/v1beta"))
}

fn under(prefix: &str) -> Router<Arc<AppState>> {
    Router::new().route(
        &format!("{prefix}/models/{{*path}}"),
        post(handle).options(options),
    )
}

async fn options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (name, value) in crate::routes::chat::cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

fn with_cors(mut res: Response) -> Response {
    for (name, value) in crate::routes::chat::cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

fn json_response(status: StatusCode, value: Value) -> Response {
    with_cors((status, Json(value)).into_response())
}

fn error_response(status: StatusCode, message: &str) -> Response {
    json_response(
        status,
        json!({"error": {"message": message, "code": status.as_u16()}}),
    )
}

/// `(model, action)` from the catch-all path.
///
/// `["gemini-2.5-pro:streamGenerateContent"]` → `("gemini-2.5-pro", ":streamGenerateContent")`
/// `["gemini", "gemini-2.5-pro:generateContent"]` → `("gemini/gemini-2.5-pro", ":generateContent")`
pub fn parse_path(path: &str) -> (String, &'static str) {
    let trimmed = path.trim_matches('/');
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    let action = if trimmed.contains(":streamGenerateContent") {
        ":streamGenerateContent"
    } else {
        ":generateContent"
    };
    let model = match segments.len() {
        n if n >= 2 => {
            let last = segments[segments.len() - 1];
            format!("{}/{}", segments[0], strip_action(last))
        }
        _ => strip_action(trimmed),
    };
    (model, action)
}

fn strip_action(segment: &str) -> String {
    segment
        .replace(":streamGenerateContent", "")
        .replace(":generateContent", "")
        .trim()
        .to_string()
}

/// `normalizeGeminiNativeModel(model)` — drop a `models/` or `gemini/` prefix.
fn normalize_native_model(model: &str) -> String {
    let stripped = model.trim_start_matches("models/");
    let stripped = stripped.trim_start_matches("gemini/");
    stripped.to_string()
}

fn is_valid_native_model(model: &str) -> bool {
    !model.is_empty() && model.chars().all(|c| GEMINI_NATIVE_MODEL_CHARS.contains(c))
}

fn has_audio_modality(body: &Value) -> bool {
    body.pointer("/generationConfig/responseModalities")
        .and_then(Value::as_array)
        .is_some_and(|list| {
            list.iter().any(|m| {
                m.as_str()
                    .map(|s| s.eq_ignore_ascii_case("AUDIO"))
                    .unwrap_or(false)
            })
        })
}

/// The registry's Gemini TTS model ids.
fn gemini_tts_model_ids() -> Vec<String> {
    provider_registry::models_for("gemini")
        .or_else(|| provider_registry::models_for("gemini-tts-models"))
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|m| {
            matches!(
                m.get("kind")
                    .or_else(|| m.get("type"))
                    .and_then(Value::as_str),
                Some("tts")
            )
        })
        .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn is_native_tts_request(model: &str, body: &Value) -> bool {
    if model.contains('/') && !model.starts_with("gemini/") && !model.starts_with("models/") {
        return false;
    }
    let model_id = normalize_native_model(model);
    has_audio_modality(body) || gemini_tts_model_ids().iter().any(|id| id == &model_id)
}

async fn handle(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(path): Path<String>,
    body: Bytes,
) -> Response {
    let (model, action) = parse_path(&path);

    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };

    if is_native_tts_request(&model, &body) {
        return forward_native(&state, &headers, &model, action, &body).await;
    }

    let stream = action == ":streamGenerateContent";
    let converted = convert_gemini_to_internal(&body, &model, stream);
    let chat_headers = headers.clone();
    let response = crate::routes::chat::chat_with_endpoint(
        state.clone(),
        chat_headers,
        Bytes::from(serde_json::to_vec(&converted).unwrap_or_default()),
        &format!("/v1beta/models/{model}{action}"),
    )
    .await;

    if stream {
        transform_openai_sse_to_gemini(response, &model)
    } else {
        convert_openai_response_to_gemini(response, &model).await
    }
}

/// `convertGeminiToInternal` — the lossy, text-only bridge the source uses for
/// this route (system instruction, then one message per content part run).
pub fn convert_gemini_to_internal(body: &Value, model: &str, stream: bool) -> Value {
    let mut messages: Vec<Value> = Vec::new();

    if let Some(system) = body.get("systemInstruction") {
        let text = system
            .get("parts")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        if !text.is_empty() {
            messages.push(json!({"role": "system", "content": text}));
        }
    }

    if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        for content in contents {
            let role = if content.get("role").and_then(Value::as_str) == Some("model") {
                "assistant"
            } else {
                "user"
            };
            let text = content
                .get("parts")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            messages.push(json!({"role": role, "content": text}));
        }
    }

    let mut out = Map::new();
    out.insert("model".into(), json!(model));
    out.insert("messages".into(), Value::Array(messages));
    out.insert("stream".into(), json!(stream));
    let config = body.get("generationConfig").cloned().unwrap_or(Value::Null);
    for (from, to) in [
        ("maxOutputTokens", "max_tokens"),
        ("temperature", "temperature"),
        ("topP", "top_p"),
    ] {
        if let Some(v) = config.get(from) {
            out.insert(to.into(), v.clone());
        }
    }
    Value::Object(out)
}

/// `FINISH_REASON_MAP`.
fn finish_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("stop") => "STOP",
        Some("length") => "MAX_TOKENS",
        Some("tool_calls") => "STOP",
        Some("content_filter") => "SAFETY",
        _ => "STOP",
    }
}

fn usage_metadata(usage: &Value) -> Value {
    let mut out = json!({
        "promptTokenCount": usage.get("prompt_tokens").and_then(Value::as_i64).unwrap_or(0),
        "candidatesTokenCount": usage.get("completion_tokens").and_then(Value::as_i64).unwrap_or(0),
        "totalTokenCount": usage.get("total_tokens").and_then(Value::as_i64).unwrap_or(0),
    });
    if let Some(reasoning) = usage
        .pointer("/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_i64)
        .filter(|n| *n != 0)
    {
        out["thoughtsTokenCount"] = json!(reasoning);
    }
    out
}

fn gemini_parts(message: &Value) -> Vec<Value> {
    let mut parts = Vec::new();
    if let Some(reasoning) = message
        .get("reasoning_content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        parts.push(json!({"text": reasoning, "thought": true}));
    }
    parts.push(json!({"text": message.get("content").and_then(Value::as_str).unwrap_or("")}));
    parts
}

/// `convertOpenAIResponseToGemini`.
async fn convert_openai_response_to_gemini(response: Response, model: &str) -> Response {
    if !response.status().is_success() {
        return with_cors(response);
    }
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, 32 * 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => return with_cors(Response::from_parts(parts, Body::empty())),
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return with_cors(Response::from_parts(parts, Body::from(bytes)));
    };
    // Already Gemini-shaped (or an error the client should see as-is).
    if value.get("candidates").is_some() || value.get("error").is_some() {
        return json_response(parts.status, value);
    }
    let Some(choice) = value.pointer("/choices/0") else {
        return json_response(parts.status, value);
    };
    let message = choice.get("message").cloned().unwrap_or(Value::Null);
    let mut out = json!({
        "candidates": [{
            "content": {"role": "model", "parts": gemini_parts(&message)},
            "finishReason": finish_reason(choice.get("finish_reason").and_then(Value::as_str)),
            "index": 0,
        }],
        "modelVersion": value.get("model").and_then(Value::as_str).unwrap_or(model),
    });
    if let Some(usage) = value.get("usage") {
        out["usageMetadata"] = usage_metadata(usage);
    }
    json_response(parts.status, out)
}

/// `transformOpenAISSEToGeminiSSE` — OpenAI SSE in, Gemini SSE out. There is no
/// `[DONE]` sentinel: a Gemini stream ends by closing.
fn transform_openai_sse_to_gemini(response: Response, model: &str) -> Response {
    if !response.status().is_success() {
        return with_cors(response);
    }
    let (parts, body) = response.into_parts();
    let model = model.to_string();
    let stream = body.into_data_stream().map(move |chunk| {
        let Ok(chunk) = chunk else {
            return Ok::<Bytes, std::convert::Infallible>(Bytes::new());
        };
        let text = String::from_utf8_lossy(&chunk);
        let mut out = String::new();
        for line in text.split('\n') {
            let Some(rest) = line.strip_prefix("data:") else {
                continue;
            };
            let data = rest.trim();
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            let Some(choice) = parsed.pointer("/choices/0") else {
                continue;
            };
            let delta = choice.get("delta").cloned().unwrap_or(Value::Null);
            let mut gemini_parts: Vec<Value> = Vec::new();
            if let Some(reasoning) = delta
                .get("reasoning_content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                gemini_parts.push(json!({"text": reasoning, "thought": true}));
            }
            if let Some(content) = delta
                .get("content")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                gemini_parts.push(json!({"text": content}));
            }
            let finish = choice.get("finish_reason").and_then(Value::as_str);
            if gemini_parts.is_empty() && finish.is_none() {
                continue;
            }
            let mut candidate = json!({
                "content": {
                    "role": "model",
                    "parts": if gemini_parts.is_empty() { json!([{"text": ""}]) } else { Value::Array(gemini_parts) },
                },
                "index": 0,
            });
            if finish.is_some() {
                candidate["finishReason"] = json!(finish_reason(finish));
            }
            let mut chunk = json!({"candidates": [candidate]});
            if finish.is_some() {
                if let Some(usage) = parsed.get("usage").filter(|u| !u.is_null()) {
                    chunk["usageMetadata"] = usage_metadata(usage);
                    chunk["modelVersion"] =
                        json!(parsed.get("model").and_then(Value::as_str).unwrap_or(&model));
                }
            }
            out.push_str(&format!(
                "data: {}\r\n\r\n",
                serde_json::to_string(&chunk).unwrap_or_default()
            ));
        }
        Ok::<Bytes, std::convert::Infallible>(Bytes::from(out))
    });

    let mut res = Response::from_parts(parts, Body::from_stream(stream));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, "text/event-stream".parse().unwrap());
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().unwrap());
    with_cors(res)
}

/// The Gemini-native path: a direct pass-through to Google with the
/// connection's own credential.
async fn forward_native(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    model: &str,
    action: &str,
    body: &Value,
) -> Response {
    // `requireApiKey` — the client key may arrive as `?key=`, which this route
    // has no query accessor for; the bearer/x-api-key/x-goog-api-key forms are
    // read exactly as the guard reads them.
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
    if settings
        .get("requireApiKey")
        .map(db_repos::js_truthy)
        .unwrap_or(false)
    {
        let key = client_key(headers);
        let Some(key) = key else {
            return json_response(
                StatusCode::UNAUTHORIZED,
                json!({"error": {"message": "Missing API key"}}),
            );
        };
        if !db_repos::api_keys::validate_api_key(&state.db, &key).unwrap_or(false) {
            return json_response(
                StatusCode::UNAUTHORIZED,
                json!({"error": {"message": "Invalid API key"}}),
            );
        }
    }

    let model_id = normalize_native_model(model);
    if !is_valid_native_model(&model_id) {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": {"message": "Invalid model"}}),
        );
    }

    let access = crate::key_access::context(state, headers, None);
    if let Some(res) =
        crate::key_access::enforce_resolved(access.as_ref(), model, Some("gemini"), Some(&model_id))
    {
        return res;
    }

    let selection =
        match get_provider_credentials(state, "gemini", &[], Some(&model_id), Some(&model_id)) {
            Ok(v) => v,
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };
    let creds = match selection {
        Some(Selection::Credentials(c)) => {
            // `checkAndRefreshToken` on the Gemini-native TTS lane too.
            let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                state, "gemini", &c, false,
            )
            .await;
            fresh
        }
        Some(Selection::AllRateLimited(info)) => {
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": {"message": info.last_error.unwrap_or_else(|| "No active credentials for provider: gemini".into())}}),
            )
        }
        None => {
            return json_response(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({"error": {"message": "No active credentials for provider: gemini"}}),
            )
        }
    };

    let api_key = creds
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let access_token = creds
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let auth = api_key
        .map(|k| ("x-goog-api-key".to_string(), k.to_string()))
        .or_else(|| access_token.map(|t| ("authorization".to_string(), format!("Bearer {t}"))));
    let Some((auth_name, auth_value)) = auth else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"error": {"message": "No Gemini API key configured"}}),
        );
    };

    let url = format!("{GEMINI_NATIVE_BASE_URL}/{model_id}{action}");
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();

    let response = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(180))
        .header(header::CONTENT_TYPE, content_type)
        .header(auth_name, auth_value)
        .body(serde_json::to_string(body).unwrap_or_default())
        .send()
        .await;

    let upstream = match response {
        Ok(res) => res,
        Err(e) => {
            return error_response(StatusCode::BAD_GATEWAY, &e.to_string());
        }
    };

    let status = upstream.status();
    let out_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    // The body arrives decoded, so forwarding the compression headers would make
    // the client try to decompress plain bytes again.
    let bytes = upstream.bytes().await.unwrap_or_default();
    with_cors(
        Response::builder()
            .status(StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, out_type)
            .body(Body::from(bytes))
            .unwrap(),
    )
}

/// `extractGeminiClientApiKey` — Bearer, `x-goog-api-key`, `x-api-key`.
fn client_key(headers: &HeaderMap) -> Option<String> {
    if let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(rest) = raw.strip_prefix("Bearer ") {
            return Some(rest.to_string());
        }
    }
    for name in ["x-goog-api-key", "x-api-key"] {
        if let Some(v) = headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
        {
            return Some(v.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_splits_provider_and_action() {
        assert_eq!(
            parse_path("gemini-2.5-pro:streamGenerateContent"),
            ("gemini-2.5-pro".to_string(), ":streamGenerateContent")
        );
        assert_eq!(
            parse_path("gemini/gemini-2.5-pro:generateContent"),
            ("gemini/gemini-2.5-pro".to_string(), ":generateContent")
        );
        // `["models", "<id>:generateContent"]` is the two-segment branch: the
        // first segment is the provider, exactly as the source reads it.
        assert_eq!(
            parse_path("models/gemini-2.5-pro:generateContent"),
            ("models/gemini-2.5-pro".to_string(), ":generateContent")
        );
    }

    #[test]
    fn native_model_charset_blocks_path_traversal() {
        assert!(is_valid_native_model("gemini-2.5-pro"));
        assert!(!is_valid_native_model("../../secret"));
        assert!(!is_valid_native_model("a/b"));
        assert!(!is_valid_native_model(""));
    }

    #[test]
    fn audio_modality_selects_the_native_path() {
        let body = json!({"generationConfig": {"responseModalities": ["audio"]}});
        assert!(has_audio_modality(&body));
        let body = json!({"generationConfig": {"responseModalities": ["TEXT"]}});
        assert!(!has_audio_modality(&body));
    }

    #[test]
    fn gemini_body_converts_to_internal_shape() {
        let body = json!({
            "systemInstruction": {"parts": [{"text": "be terse"}]},
            "contents": [
                {"role": "user", "parts": [{"text": "hi"}]},
                {"role": "model", "parts": [{"text": "hello"}]}
            ],
            "generationConfig": {"maxOutputTokens": 32, "temperature": 0.2}
        });
        let out = convert_gemini_to_internal(&body, "gemini/gemini-2.5-pro", false);
        assert_eq!(out["model"], "gemini/gemini-2.5-pro");
        assert_eq!(out["stream"], false);
        assert_eq!(out["max_tokens"], 32);
        assert_eq!(out["temperature"], 0.2);
        assert_eq!(out["messages"][0]["role"], "system");
        assert_eq!(out["messages"][1]["role"], "user");
        assert_eq!(out["messages"][2]["role"], "assistant");
    }

    #[test]
    fn finish_reasons_map_to_gemini_names() {
        assert_eq!(finish_reason(Some("length")), "MAX_TOKENS");
        assert_eq!(finish_reason(Some("content_filter")), "SAFETY");
        assert_eq!(finish_reason(Some("tool_calls")), "STOP");
        assert_eq!(finish_reason(None), "STOP");
    }
}
