//! `/v1/audio/speech` — the port of `src/sse/handlers/tts.js`.
//!
//! Flow, in the source's order: requireApiKey gate → "Missing model" →
//! "Missing required field: input" → per-key access control → combo expansion →
//! one model's credential fallback loop → [`tts_adapters`] for the upstream call.
//!
//! # Security notes
//!
//! * The API-key gate here is the only authentication the endpoint has
//!   (`/v1/*` is on the guard's public-LLM prefix list).
//! * Credentials are read from the selected connection. The only connection
//!   *field* an adapter honours is `providerSpecificData.baseUrl`, and only for
//!   `selfhosted-tts` and `ollama-local` — the two the source documents as
//!   self-hosted (`selfhostedTts.js:14`, `ollamaLocal.js:16`). A request body
//!   cannot redirect a call.
//! * No key or token is echoed in an error body.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{OriginalUri, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::media_v1::{error_response, model_info};
use super::tts_adapters::{self, Params};
use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

/// `CREDENTIALED_PROVIDERS` (`tts.js:16`) — `serviceKinds` includes `tts`,
/// not `noAuth`, and `ttsConfig.authType !== "none"`.
pub fn is_credentialed(provider: &str) -> bool {
    matches!(
        provider,
        "openai"
            | "openrouter"
            | "gemini"
            | "xiaomi-mimo"
            | "selfhosted-tts"
            | "ollama-local"
            | "elevenlabs"
            | "inworld"
            | "nvidia"
            | "cartesia"
            | "playht"
            | "minimax"
            | "minimax-cn"
            | "fish-audio"
            | "aws-polly"
            | "huggingface"
    )
}

pub async fn tts(
    State(state): State<Arc<AppState>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };
    let model_str = match body.get("model").and_then(Value::as_str) {
        Some(model) if !model.is_empty() => model.to_string(),
        _ => String::new(),
    };
    let query_format = uri.query().and_then(|q| {
        q.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "response_format").then(|| percent_decode(value))
        })
    });
    let response_format = query_format
        .or_else(|| {
            body.get("response_format")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| "mp3".to_string());
    let language = body
        .get("language")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let style = body
        .get("style")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if let Some(res) = super::media_v1::enforce_api_key(&state, &headers) {
        return res;
    }
    if model_str.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    }
    if !body.get("input").map(db_repos::js_truthy).unwrap_or(false) {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: input");
    }

    let ctx = super::media_v1::access_ctx(&state, &headers);
    if let Some(res) = crate::key_access::enforce(ctx.as_ref(), &model_str) {
        return res;
    }

    let params = Params {
        response_format,
        language,
        style,
        options: body.clone(),
    };

    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    if let Some(models) = resolver.combo_models(&model_str) {
        return run_combo(&state, &body, &model_str, models, &params).await;
    }
    single_model(&state, &body, &model_str, &params).await
}

/// `dealWithComboChat` for TTS — same fallback ordering and terminal shapes as
/// the chat combo path, with [`single_model`] per member.
async fn run_combo(
    state: &Arc<AppState>,
    body: &Value,
    combo_name: &str,
    models: Vec<String>,
    params: &Params,
) -> Response {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    let strategies = settings
        .get("comboStrategies")
        .cloned()
        .unwrap_or(Value::Null);
    let specific = strategies.get(combo_name).cloned().unwrap_or(Value::Null);
    let strategy = specific
        .get("fallbackStrategy")
        .and_then(Value::as_str)
        .or_else(|| settings.get("comboStrategy").and_then(Value::as_str))
        .unwrap_or("fallback")
        .to_string();

    let mut cfg = crate::chat::combo::ComboConfig::new(combo_name, &strategy);
    cfg.sticky_limit = settings
        .get("comboStickyRoundRobinLimit")
        .cloned()
        .unwrap_or(json!(1));
    cfg.smart_policy = specific
        .get("smartPolicy")
        .and_then(Value::as_str)
        .unwrap_or("smart")
        .to_string();
    cfg.session_sticky = specific.get("sessionSticky").and_then(Value::as_bool) != Some(false);
    if let Some(threshold) = specific.get("confidenceThreshold").and_then(Value::as_f64) {
        cfg.confidence_threshold = threshold;
    }

    let mut combo_state = crate::chat::combo::ComboState::default();
    let now = chrono::Utc::now().timestamp_millis();
    let ordered = crate::chat::combo::order_members(&models, body, &cfg, &mut combo_state, now);
    let last_index = ordered.len().saturating_sub(1);

    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let mut earliest_retry_after: Option<String> = None;
    let mut request_scoped_result: Option<Response> = None;

    for (i, model_str) in ordered.iter().enumerate() {
        let res = single_model(state, body, model_str, params).await;
        let status = res.status().as_u16();

        if (200..300).contains(&status) {
            if i != last_index {
                let is_json = res
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("application/json"));
                if is_json {
                    let (parts, body_bytes) = res.into_parts();
                    let bytes = axum::body::to_bytes(body_bytes, usize::MAX)
                        .await
                        .unwrap_or_default();
                    if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) {
                        if parsed
                            .get("audio")
                            .and_then(Value::as_str)
                            .map(str::is_empty)
                            .unwrap_or(true)
                        {
                            last_error = Some("Zero usable content".to_string());
                            last_status = Some(200);
                            continue;
                        }
                    }
                    return Response::from_parts(parts, Body::from(bytes));
                }
            }
            return res;
        }

        if let Some(retry) = res
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
        {
            let better = earliest_retry_after
                .as_ref()
                .map(|current| retry < *current)
                .unwrap_or(true);
            if better {
                earliest_retry_after = Some(retry);
            }
        }

        let (parts, body_bytes) = res.into_parts();
        let bytes = axum::body::to_bytes(body_bytes, usize::MAX)
            .await
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let error_text = super::media_v1::upstream_error_message(&text, status);
        let reconstructed = Response::from_parts(parts, Body::from(bytes));

        let decision =
            config_core::error_rules::check_fallback_error(status, Some(&error_text), 0, None);
        if !decision.should_fallback && !decision.request_scoped {
            return reconstructed;
        }
        if decision.request_scoped {
            last_error = Some(error_text);
            last_status.get_or_insert(status);
            if request_scoped_result.is_none() {
                request_scoped_result = Some(reconstructed);
            }
            continue;
        }
        if decision.cooldown_ms > 0 && decision.cooldown_ms <= 5_000 && matches!(status, 502..=504)
        {
            tokio::time::sleep(std::time::Duration::from_millis(
                decision.cooldown_ms as u64,
            ))
            .await;
        }
        last_error = Some(error_text);
        last_status.get_or_insert(status);
    }

    if let Some(res) = request_scoped_result {
        return res;
    }

    let all_disabled = last_error
        .as_deref()
        .is_some_and(|e| e.to_lowercase().contains("no credentials"));
    let status = if all_disabled {
        503
    } else {
        last_status.unwrap_or(503)
    };
    let message = last_error.unwrap_or_else(|| "All combo models unavailable".to_string());

    if let Some(earliest) = earliest_retry_after {
        if let Ok(out) = error_core::unavailable_response(
            status,
            &message,
            &earliest,
            &combo_core::account::format_retry_after(Some(&Value::String(earliest.clone())), now),
            &[],
            now,
        ) {
            let mut res = (
                StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                Json(out.body),
            )
                .into_response();
            for (name, value) in &out.headers {
                if let (Ok(name), Ok(value)) = (
                    name.parse::<header::HeaderName>(),
                    value.parse::<header::HeaderValue>(),
                ) {
                    res.headers_mut().insert(name, value);
                }
            }
            res.headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
            return res;
        }
    }

    error_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        &message,
    )
}

/// `handleSingleModelTts` (`tts.js:73`).
async fn single_model(
    state: &Arc<AppState>,
    body: &Value,
    model_str: &str,
    params: &Params,
) -> Response {
    let (provider, model) = model_info(state, model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }

    if !is_credentialed(&provider) {
        return synthesize(state, &provider, &model, None, body, params).await;
    }

    let provider_id = crate::chat::accounts::resolve_provider_id(&provider);
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    loop {
        let selection =
            match get_provider_credentials(state, &provider, &excluded, Some(&model), Some(&model))
            {
                Ok(s) => s,
                Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
            };

        let credentials = match selection {
            Some(Selection::Credentials(mut c)) => {
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    state, &provider, &c, false,
                )
                .await;
                c = fresh;
                c
            }
            Some(Selection::AllRateLimited(info)) => {
                let message = last_error
                    .clone()
                    .or(info.last_error.clone())
                    .unwrap_or_else(|| "Unavailable".into());
                let status = last_status.or(info.last_error_code).unwrap_or(503);
                let now = chrono::Utc::now().timestamp_millis();
                if let Ok(out) = error_core::unavailable_response(
                    status,
                    &format!("[{provider}/{model}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                    &[],
                    now,
                ) {
                    let mut res = (
                        StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        Json(out.body),
                    )
                        .into_response();
                    for (name, value) in &out.headers {
                        if let (Ok(name), Ok(value)) = (
                            name.parse::<header::HeaderName>(),
                            value.parse::<header::HeaderValue>(),
                        ) {
                            res.headers_mut().insert(name, value);
                        }
                    }
                    res.headers_mut()
                        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                    return res;
                }
                return error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    &message,
                );
            }
            None => {
                if excluded.is_empty() {
                    // Ollama without a stored connection still gets one try at
                    // the default local host (`tts.js:100`).
                    if provider == "ollama-local" {
                        return synthesize(state, &provider, &model, None, body, params).await;
                    }
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider}"),
                    );
                }
                return error_response(
                    StatusCode::from_u16(last_status.unwrap_or(503))
                        .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    last_error.as_deref().unwrap_or("All accounts unavailable"),
                );
            }
        };

        let connection_id = credentials
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let result = synthesize(state, &provider, &model, Some(&credentials), body, params).await;
        let status = result.status().as_u16();
        if (200..300).contains(&status) {
            return result;
        }

        let (parts, body_bytes) = result.into_parts();
        let bytes = axum::body::to_bytes(body_bytes, usize::MAX)
            .await
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let message = super::media_v1::upstream_error_message(&text, status);
        let reconstructed = Response::from_parts(parts, Body::from(bytes));

        let should_fallback = crate::chat::accounts::mark_account_unavailable(
            state,
            Some(&connection_id),
            status,
            Some(&message),
            Some(&provider_id),
            Some(&model),
            None,
        )
        .unwrap_or(false);
        if should_fallback {
            excluded.push(connection_id);
            last_error = Some(message);
            last_status = Some(status);
            continue;
        }
        return reconstructed;
    }
}

/// `handleTtsCore` (`ttsCore.js:52`) — synthesize with one adapter, then shape
/// the answer as JSON (`{audio, format}`) or raw audio.
async fn synthesize(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    credentials: Option<&Value>,
    body: &Value,
    params: &Params,
) -> Response {
    let text = body
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if text.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: input");
    }

    let Some(result) =
        tts_adapters::synthesize(&state.http, provider, model, credentials, &text, params).await
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{provider}' does not support TTS via this route."),
        );
    };

    match result {
        Ok((audio, format)) => {
            if params.response_format == "json" {
                let mut res = Json(json!({"audio": audio, "format": format})).into_response();
                res.headers_mut()
                    .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
                return res;
            }
            let bytes = decode_audio(&audio);
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, format!("audio/{format}"))
                .header(header::CONTENT_LENGTH, bytes.len().to_string())
                .header("Access-Control-Allow-Origin", "*")
                .body(Body::from(bytes))
                .unwrap_or_else(|_| error_response(StatusCode::BAD_GATEWAY, "Bad response"))
        }
        Err(err) => error_response(
            StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY),
            &err.message,
        ),
    }
}

/// A provider that answered with a bare base64 error is not audio; the source
/// would have thrown in `Buffer.from`, so an empty body is the safe answer.
fn decode_audio(audio: &str) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(audio)
        .unwrap_or_default()
}

fn percent_decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .to_string()
}
