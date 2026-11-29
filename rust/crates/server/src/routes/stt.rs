//! `/v1/audio/transcriptions` — the port of `src/sse/handlers/stt.js` and
//! `open-sse/handlers/sttCore.js` (plus the Codex and Gemini Live transports).
//!
//! Flow, in the source's order: requireApiKey gate → "Missing model" →
//! "Missing required field: file" → combo/provider resolution → per-key access
//! control → custom-model transport marker → one model's credential fallback
//! loop → an adapter in [`adapters`] for the upstream call.
//!
//! # Security notes
//!
//! * The API key gate is the same one the other media lanes use.
//! * Credentials come from [`get_provider_credentials`], never the request. The
//!   only connection field an adapter honours is `providerSpecificData.baseUrl`
//!   (penting untuk `selfhosted-stt`); the request body cannot redirect a call.
//! * The Codex OAuth lane refuses an API key, requires an OAuth access token and
//!   a printable account id, and pins its endpoint — a connection URL override is
//!   never honoured.
//! * `huggingface-asr` rejects a model id with `..`/`//` before it is appended to
//!   the registry base URL.
//! * No key or token is echoed in a response or an error body.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use super::media_v1::{
    access_ctx, enforce_api_key, enforce_resolved_key, error_info, error_response,
};
use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

pub mod adapters;
pub mod codex;
pub mod gemini_live;
pub mod multipart;

/// `CREDENTIALED_PROVIDERS` (`stt.js:17`) — `serviceKinds` includes `stt`, not
/// `noAuth`, and `sttConfig.authType !== "none"`. Derived from the registry
/// rather than copied as a literal so a new STT provider follows automatically.
fn is_credentialed(provider: &str) -> bool {
    let Some(cfg) = provider_registry::media_config(provider) else {
        return false;
    };
    let has_kind = cfg
        .get("serviceKinds")
        .and_then(Value::as_array)
        .is_some_and(|k| k.iter().any(|v| v.as_str() == Some("stt")));
    if !has_kind {
        return false;
    }
    if provider_registry::provider_config(provider)
        .and_then(|p| p.get("noAuth").and_then(Value::as_bool))
        .unwrap_or(false)
    {
        return false;
    }
    cfg.pointer("/sttConfig/authType")
        .and_then(Value::as_str)
        .map(|a| a != "none")
        .unwrap_or(false)
}

/// `resolveCustomModelTransport` (`stt.js:28`) — a `type: "stt"` custom model
/// may pin a specialized transport for its provider+model pair.
fn resolve_custom_model_transport(state: &AppState, provider: &str, model: &str) -> Option<String> {
    let rows = db_repos::alias::get_custom_models(&state.db).ok()?;
    rows.into_iter().find_map(|row| {
        if row.get("type").and_then(Value::as_str) != Some("stt") {
            return None;
        }
        if row.get("providerAlias").and_then(Value::as_str) != Some(provider) {
            return None;
        }
        if row.get("id").and_then(Value::as_str) != Some(model) {
            return None;
        }
        row.get("transport")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
    })
}

/// The model-level transport marker from the registry (`models[].transport`),
/// e.g. the Gemini live STT entry's "gemini-live".
fn registry_model_transport(provider: &str, model: &str) -> Option<String> {
    let alias = provider_models_core::provider_id_to_alias(provider);
    let models = provider_registry::models_for(&alias)
        .or_else(|| provider_registry::models_for(provider))?;
    models.as_array()?.iter().find_map(|m| {
        if m.get("id").and_then(Value::as_str) != Some(model) {
            return None;
        }
        let kind = m
            .get("kind")
            .or_else(|| m.get("type"))
            .and_then(Value::as_str);
        if kind.unwrap_or("llm") != "stt" {
            return None;
        }
        m.get("transport")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
    })
}

pub async fn transcriptions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let Some(form) = multipart::parse(&content_type, &body) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid multipart form data");
    };

    let Some(model_str) = form.text("model").filter(|m| !m.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    if form.file("file").is_none() {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: file");
    }

    let (provider, model) = super::media_v1::model_info(&state, &model_str);
    if provider.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    }
    // `provider === "codex" && model !== "transcribe"` — the Codex STT lane has
    // exactly one model, and anything else would route as a chat model.
    if provider == "codex" && model != "transcribe" {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Use model cx/transcribe for Codex STT",
        );
    }

    // The access context borrows the request headers and is `!Sync`; scoping it
    // here keeps it out of the handler's future across the awaits below.
    {
        let ctx = access_ctx(&state, &headers);
        if let Some(res) = enforce_resolved_key(ctx.as_ref(), &model_str, &provider, &model) {
            return res;
        }
    }

    let custom_transport = resolve_custom_model_transport(&state, &provider, &model);
    let transport = custom_transport.or_else(|| registry_model_transport(&provider, &model));

    let Some(stt_config) =
        provider_registry::media_config(&provider).and_then(|c| c.get("sttConfig").cloned())
    else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{provider}' does not support STT"),
        );
    };

    if !is_credentialed(&provider) {
        let outcome = adapters::run(
            &state,
            adapters::Request {
                provider: &provider,
                model: &model,
                form,
                config: &stt_config,
                transport: transport.as_deref(),
                creds: None,
                signal: None,
            },
        )
        .await;
        return match outcome {
            Ok(res) => res.into(),
            Err((status, message)) => error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            ),
        };
    }

    // Credentialed — the fallback loop (`stt.js:83-137`).
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let provider_id = crate::chat::accounts::resolve_provider_id(&provider);

    loop {
        let selection = match get_provider_credentials(
            &state,
            &provider,
            &excluded,
            Some(&model),
            Some(&model),
        ) {
            Ok(s) => s,
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };
        let mut creds = match selection {
            Some(Selection::Credentials(mut c)) => {
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    &state, &provider, &c, false,
                )
                .await;
                c = fresh;
                c["provider"] = json!(provider);
                c
            }
            Some(Selection::AllRateLimited(info)) => {
                let message =
                    last_error.unwrap_or(info.last_error.unwrap_or_else(|| "Unavailable".into()));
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
                return error_response(StatusCode::SERVICE_UNAVAILABLE, &message);
            }
            None => {
                if excluded.is_empty() {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider}"),
                    );
                }
                return error_response(
                    StatusCode::from_u16(
                        last_status.unwrap_or(StatusCode::SERVICE_UNAVAILABLE.as_u16()),
                    )
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    last_error.as_deref().unwrap_or("All accounts unavailable"),
                );
            }
        };

        let connection_id = creds
            .get("connectionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        // Codex is the only provider whose handler needs a forced token refresh
        // on a 401 and a per-connection proxy (`stt.js:104-118`).
        if provider == "codex" {
            creds = crate::services::token_refresh::ensure_fresh_credentials(
                &state, &provider, &creds, false,
            )
            .await
            .0;
        }

        let form_for_call = form.clone();
        let outcome = adapters::run(
            &state,
            adapters::Request {
                provider: &provider,
                model: &model,
                form: form_for_call,
                config: &stt_config,
                transport: transport.as_deref(),
                creds: Some(&creds),
                signal: None,
            },
        )
        .await;

        match outcome {
            Ok(res) => {
                if provider == "codex" {
                    let _ = crate::chat::accounts::clear_account_error(
                        &state,
                        Some(&connection_id),
                        &creds,
                        Some(&model),
                    );
                }
                return res.into();
            }
            Err((status, message)) => {
                // Codex bad audio / unsupported params are client errors, not a
                // broken account (`stt.js:128-131`).
                if provider == "codex" && matches!(status, 400 | 413 | 504) {
                    return error_response(
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                        &message,
                    );
                }
                let should_fallback = crate::chat::accounts::mark_account_unavailable(
                    &state,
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
                return error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &message,
                );
            }
        }
    }
}

/// A success body for an adapter: status, content type, bytes.
pub struct SttResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

impl SttResponse {
    pub fn json(value: Value) -> Self {
        SttResponse {
            status: 200,
            content_type: "application/json".into(),
            body: serde_json::to_vec(&value).unwrap_or_default(),
        }
    }

    pub fn text(body: String) -> Self {
        SttResponse {
            status: 200,
            content_type: "text/plain; charset=utf-8".into(),
            body: body.into_bytes(),
        }
    }
}

impl From<SttResponse> for Response {
    fn from(value: SttResponse) -> Self {
        let mut res = (
            StatusCode::from_u16(value.status).unwrap_or(StatusCode::OK),
            Body::from(value.body),
        )
            .into_response();
        if let Ok(ct) = value.content_type.parse() {
            res.headers_mut().insert(header::CONTENT_TYPE, ct);
        }
        res.headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
        res.headers_mut()
            .insert("cache-control", "no-store".parse().unwrap());
        res
    }
}

/// The `(status, message)` pair an adapter failure carries into the route.
pub type AdapterError = (u16, String);

/// Build the `{error:{message,type,code}}` body a `createErrorResult` would.
pub fn error_body(status: u16, message: &str) -> Value {
    let (err_type, err_code) = error_info(status);
    json!({"error": {"message": message, "type": err_type, "code": err_code}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentialed_stt_providers_come_from_the_registry() {
        for p in [
            "openai",
            "groq",
            "gemini",
            "deepgram",
            "elevenlabs",
            "assemblyai",
            "huggingface",
            "codex",
            "selfhosted-stt",
        ] {
            assert!(is_credentialed(p), "{p} should be credentialed");
        }
        // A TTS-only provider is not credentialed for STT.
        assert!(!is_credentialed("cartesia"));
        // An unknown provider is not credentialed.
        assert!(!is_credentialed("nope"));
    }

    #[test]
    fn registry_marker_routes_the_live_model() {
        // Registry-derived, never a literal: the gemini live STT entry carries
        // `transport: "gemini-live"`.
        assert_eq!(
            registry_model_transport("gemini", "gemini-2.5-flash-native-audio-preview-09-17")
                .as_deref(),
            Some("gemini-live")
        );
        assert_eq!(registry_model_transport("gemini", "gemini-2.0-flash"), None);
        assert_eq!(registry_model_transport("openai", "whisper-1"), None);
    }

    #[test]
    fn error_body_matches_the_openai_envelope() {
        let body = error_body(400, "Missing model");
        assert_eq!(body["error"]["message"], "Missing model");
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["code"], "bad_request");
    }
}
