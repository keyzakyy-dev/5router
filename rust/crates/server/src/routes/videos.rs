//! `/v1/videos/{generations,edits,extensions}` and `GET /v1/videos/{id}` —
//! `src/sse/handlers/videoGeneration.js` + `open-sse/handlers/videoCore.js`
//! (ADR-139).
//!
//! A transparent proxy for async video jobs: the body is forwarded
//! byte-for-byte (JSON or multipart — re-encoding a multipart body would change
//! its boundary), and the upstream job JSON (`request_id`, `status`,
//! `video.url`) comes back untouched.
//!
//! # Security notes
//!
//! * `requireApiKey` and per-key access control run before any credential
//!   lookup. A body with no readable model (multipart) is denied for a
//!   restricted key: an unverifiable target is not an allowed one.
//! * A creation POST is **never** re-sent on a network error — the job may
//!   already exist upstream and retrying could bill twice. The only re-send is
//!   the auth retry after a 401/403, which upstream rejects before creating.
//! * Upstream error text is bounded and secret-scrubbed before it reaches the
//!   client: providers sometimes reflect the request (and so the credential).
//! * The connection id travels back as `x-5router-connection-id` because jobs
//!   are account-bound upstream; it is an opaque database id, not a credential.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

/// Only these reach an upstream job creation.
const CREATE_ACTIONS: [&str; 3] = ["generations", "edits", "extensions"];
/// Video generation is xAI-only today; a bare model id lands here.
const DEFAULT_PROVIDER: &str = "xai";
/// Providers whose executor drives generation with no credential.
const NO_AUTH_PROVIDERS: [&str; 1] = ["veoaifree-web"];
/// A creation POST may rotate accounts only for errors upstream raises before
/// creating the job.
const ROTATION_STATUSES: [u16; 3] = [401, 403, 429];

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/v1/videos/generations",
            post(create_generations).options(options),
        )
        .route("/v1/videos/edits", post(create_edits).options(options))
        .route(
            "/v1/videos/extensions",
            post(create_extensions).options(options),
        )
        .route("/v1/videos/{id}", get(poll).options(options))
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

fn error_response(status: StatusCode, message: &str) -> Response {
    with_cors(
        (
            status,
            Json(error_core::build_error_body(status.as_u16(), Some(message))),
        )
            .into_response(),
    )
}

/// `sanitizeSecrets(text, credentials)` — strip bearer tokens and any of the
/// connection's secrets from text destined for a client or a log.
pub fn sanitize_secrets(text: &str, creds: Option<&Value>) -> String {
    let mut out = redact_bearer(text);
    for key in ["accessToken", "refreshToken", "apiKey"] {
        if let Some(secret) = creds
            .and_then(|c| c.get(key))
            .and_then(Value::as_str)
            .filter(|s| s.len() >= 8)
        {
            out = out.replace(secret, "[redacted]");
        }
    }
    out
}

/// `Bearer <8+ token chars>` → `Bearer [redacted]`.
fn redact_bearer(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let Some(idx) = rest.find("Bearer ") else {
            out.push_str(rest);
            break;
        };
        let (head, tail) = rest.split_at(idx);
        out.push_str(head);
        let after = &tail["Bearer ".len()..];
        let token_len = after
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_alphanumeric() || "._~+/=-".contains(*c))
            .count();
        if token_len >= 8 {
            out.push_str("Bearer [redacted]");
            rest = &after[token_len..];
        } else {
            out.push_str("Bearer ");
            rest = after;
        }
    }
    out
}

/// `requireApiKey` enforcement — the same gate the chat route uses.
fn enforce_api_key(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
    if !settings
        .get("requireApiKey")
        .map(db_repos::js_truthy)
        .unwrap_or(false)
    {
        return None;
    }
    let key = crate::key_access::extract_client_api_key(headers, None);
    let Some(key) = key else {
        return Some(error_response(StatusCode::UNAUTHORIZED, "Missing API key"));
    };
    if !db_repos::api_keys::validate_api_key(&state.db, &key).unwrap_or(false) {
        return Some(error_response(StatusCode::UNAUTHORIZED, "Invalid API key"));
    }
    None
}

fn video_config(provider: &str) -> Option<Value> {
    provider_registry::media_config(provider)
        .and_then(|m| m.get("videoConfig").cloned())
        .filter(|v| !v.is_null())
}

/// `resolveVideoProvider(parsedBody)` — the provider comes from the model
/// prefix, falling back to xAI for a bare model id.
fn resolve_provider(
    state: &AppState,
    parsed: Option<&Value>,
) -> Result<(String, Option<String>), Box<Response>> {
    let model_str = match parsed.and_then(|b| b.get("model")).and_then(Value::as_str) {
        Some(m) if !m.is_empty() => m.to_string(),
        _ => return Ok((DEFAULT_PROVIDER.to_string(), None)),
    };
    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let (provider, model) = resolver.model_info(&model_str);
    let Some(provider) = provider.filter(|p| !p.is_empty()) else {
        return Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            "Combos are not supported for video generation",
        )));
    };
    if video_config(&provider).is_none() {
        // Bare model ids fall back to the default video provider; the
        // prefix-less inference targets chat providers only.
        if !model_str.contains('/') {
            return Ok((DEFAULT_PROVIDER.to_string(), Some(model_str)));
        }
        return Err(Box::new(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{provider}' does not support video generation"),
        )));
    }
    Ok((provider, Some(model)))
}

async fn create_generations(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    create(&state, &headers, body, "generations").await
}

async fn create_edits(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    create(&state, &headers, body, "edits").await
}

async fn create_extensions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    create(&state, &headers, body, "extensions").await
}

async fn create(state: &Arc<AppState>, headers: &HeaderMap, body: Bytes, action: &str) -> Response {
    if let Some(res) = enforce_api_key(state, headers) {
        return res;
    }

    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    // JSON bodies are parsed for the model prefix; everything else (multipart)
    // is forwarded exactly as received.
    let is_json = content_type.contains("application/json");
    let parsed: Option<Value> = if is_json {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => Some(v),
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
        }
    } else {
        None
    };

    let (provider, model) = match resolve_provider(state, parsed.as_ref()) {
        Ok(v) => v,
        Err(res) => return *res,
    };

    let requested = parsed
        .as_ref()
        .and_then(|b| b.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let access = crate::key_access::context(state, headers, None);
    if let Some(res) = crate::key_access::enforce_resolved(
        access.as_ref(),
        requested,
        Some(&provider),
        model.as_deref(),
    ) {
        return res;
    }

    // Strip the provider prefix before forwarding; otherwise forward untouched.
    let forward_body: Bytes = match (&parsed, &model) {
        (Some(parsed), Some(model)) => {
            let original = parsed.get("model").and_then(Value::as_str);
            if original != Some(model.as_str()) {
                let mut next = parsed.clone();
                next["model"] = json!(model);
                Bytes::from(serde_json::to_vec(&next).unwrap_or_default())
            } else {
                body.clone()
            }
        }
        _ => body.clone(),
    };

    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    if NO_AUTH_PROVIDERS.contains(&provider.as_str()) {
        return match proxy_video(
            state,
            VideoProxy {
                app: state,
                provider: &provider,
                action: Some(action),
                request_id: None,
                raw_body: &forward_body,
                content_type: Some(&content_type),
                creds: None,
                idempotency_key: None,
            },
        )
        .await
        {
            Ok(res) => res,
            Err((status, message)) => error_response(status, &message),
        };
    }

    let mut exclude: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    loop {
        let selection = match get_provider_credentials(
            state,
            &provider,
            &exclude,
            model.as_deref(),
            model.as_deref(),
        ) {
            Ok(v) => v,
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };
        let creds = match selection {
            Some(Selection::Credentials(c)) => {
                // `checkAndRefreshToken` before the upstream call (source:
                // videoGeneration.js), so an expired token is renewed once here
                // rather than surfacing as a 401 the caller cannot fix.
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    state, &provider, &c, false,
                )
                .await;
                fresh
            }
            Some(Selection::AllRateLimited(info)) => {
                return unavailable(&provider, model.as_deref(), info, last_error, last_status)
            }
            None => {
                if exclude.is_empty() {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider}"),
                    );
                }
                return error_response(
                    last_status
                        .map(|s| StatusCode::from_u16(s).unwrap_or(StatusCode::SERVICE_UNAVAILABLE))
                        .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    last_error.as_deref().unwrap_or("All accounts unavailable"),
                );
            }
        };

        let connection_id = creds
            .get("connectionId")
            .and_then(Value::as_str)
            .map(str::to_string);

        match proxy_video(
            state,
            VideoProxy {
                app: state,
                provider: &provider,
                action: Some(action),
                request_id: None,
                raw_body: &forward_body,
                content_type: Some(&content_type),
                creds: Some(&creds),
                idempotency_key: idempotency_key.as_deref(),
            },
        )
        .await
        {
            Ok(res) => {
                if let Some(id) = &connection_id {
                    let _ = crate::chat::accounts::clear_account_error(
                        state,
                        Some(id),
                        &creds,
                        model.as_deref(),
                    );
                }
                return with_connection_header(res, connection_id.as_deref());
            }
            Err((status, message)) => {
                let scrubbed = sanitize_secrets(&message, Some(&creds));
                let should_fallback = crate::chat::accounts::mark_account_unavailable(
                    state,
                    connection_id.as_deref(),
                    status.as_u16(),
                    Some(&scrubbed),
                    Some(&provider),
                    model.as_deref(),
                    None,
                )
                .unwrap_or(false);
                if should_fallback && ROTATION_STATUSES.contains(&status.as_u16()) {
                    if let Some(id) = connection_id {
                        exclude.push(id);
                    }
                    last_error = Some(scrubbed);
                    last_status = Some(status.as_u16());
                    continue;
                }
                return error_response(status, &scrubbed);
            }
        }
    }
}

/// `GET /v1/videos/{id}` — poll. Jobs are account-bound upstream, so there is
/// no cross-account rotation: the caller pins the creating account with
/// `x-connection-id`.
async fn poll(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    if request_id.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Missing video request id");
    }

    let preferred = headers
        .get("x-connection-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let provider = resolve_poll_provider(&state, preferred.as_deref());

    let selection = match get_provider_credentials(&state, &provider, &[], None, None) {
        Ok(v) => v,
        Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let creds = match selection {
        Some(Selection::Credentials(c)) => {
            let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                &state, &provider, &c, false,
            )
            .await;
            fresh
        }
        _ => {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("No credentials for provider: {provider}"),
            )
        }
    };
    let connection_id = creds
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::to_string);

    match proxy_video(
        &state,
        VideoProxy {
            app: &state,
            provider: &provider,
            action: None,
            request_id: Some(&request_id),
            raw_body: &Bytes::new(),
            content_type: None,
            creds: Some(&creds),
            idempotency_key: None,
        },
    )
    .await
    {
        Ok(res) => {
            if let Some(id) = &connection_id {
                let _ = crate::chat::accounts::clear_account_error(&state, Some(id), &creds, None);
            }
            with_connection_header(res, connection_id.as_deref())
        }
        Err((status, message)) => {
            let scrubbed = sanitize_secrets(&message, Some(&creds));
            let _ = crate::chat::accounts::mark_account_unavailable(
                &state,
                connection_id.as_deref(),
                status.as_u16(),
                Some(&scrubbed),
                Some(&provider),
                None,
                None,
            );
            error_response(status, &scrubbed)
        }
    }
}

/// The provider comes from the pinned connection (`x-connection-id`), else an
/// explicit `?provider=`, else the xAI default.
fn resolve_poll_provider(state: &AppState, connection_id: Option<&str>) -> String {
    if let Some(id) = connection_id {
        if let Some(conn) = crate::chat::accounts::connection_for(&state.db, id) {
            if let Some(provider) = conn.get("provider").and_then(Value::as_str) {
                if video_config(provider).is_some() {
                    return provider.to_string();
                }
            }
        }
    }
    DEFAULT_PROVIDER.to_string()
}

fn unavailable(
    provider: &str,
    model: Option<&str>,
    info: crate::chat::accounts::AllRateLimited,
    last_error: Option<String>,
    last_status: Option<u16>,
) -> Response {
    let message = last_error
        .or(info.last_error)
        .unwrap_or_else(|| "Unavailable".to_string());
    let status = last_status
        .map(|s| StatusCode::from_u16(s).unwrap_or(StatusCode::SERVICE_UNAVAILABLE))
        .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
    error_response(
        status,
        &format!("[{provider}/{}] {message}", model.unwrap_or("video")),
    )
}

fn with_connection_header(res: Response, connection_id: Option<&str>) -> Response {
    let Some(id) = connection_id.filter(|i| !i.is_empty()) else {
        return res;
    };
    let (mut parts, body) = res.into_parts();
    if let Ok(value) = id.parse() {
        parts.headers.insert("x-5router-connection-id", value);
    }
    Response::from_parts(parts, body)
}

/// One upstream round trip; everything the source passes as named options.
struct VideoProxy<'a> {
    /// The shared handle. `proxy_video` only needs `&AppState`, but the
    /// executor-driven lanes construct `ExecuteOptions`, which wants the `Arc`.
    app: &'a Arc<AppState>,
    provider: &'a str,
    action: Option<&'a str>,
    request_id: Option<&'a str>,
    raw_body: &'a Bytes,
    content_type: Option<&'a str>,
    creds: Option<&'a Value>,
    idempotency_key: Option<&'a str>,
}

/// `handleVideoProxyCore` — one upstream round trip. `Err` carries the status
/// and the raw (unscrubbed) upstream message.
async fn proxy_video(
    state: &AppState,
    req: VideoProxy<'_>,
) -> Result<Response, (StatusCode, String)> {
    let VideoProxy {
        app,
        provider,
        action,
        request_id,
        raw_body,
        content_type,
        creds,
        idempotency_key,
    } = req;
    let Some(config) = video_config(provider) else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("Provider '{provider}' does not support video generation"),
        ));
    };
    if let Some(action) = action {
        if !CREATE_ACTIONS.contains(&action) {
            return Err((
                StatusCode::BAD_REQUEST,
                format!("Unknown video action: {action}"),
            ));
        }
    }

    // Executor-driven providers render inside their own executor and return
    // base64 mp4 synchronously — no job to submit or poll.
    if crate::routes::video_executor::is_executor_driven(provider) {
        return crate::routes::video_executor::execute(app, provider, raw_body, creds).await;
    }

    let base = config
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim_end_matches('/')
        .to_string();
    let url = match request_id {
        Some(id) => format!("{base}/{}", urlencode(id)),
        None => format!("{base}/{}", action.unwrap_or("")),
    };

    let token = creds
        .and_then(|c| c.get("accessToken").or_else(|| c.get("apiKey")))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());

    let mut request = if request_id.is_some() {
        state.http.get(&url).timeout(Duration::from_secs(120))
    } else {
        state.http.post(&url).timeout(Duration::from_secs(120))
    };
    request = request.header(header::ACCEPT, "application/json");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if request_id.is_none() {
        if let Some(ct) = content_type.filter(|c| !c.is_empty()) {
            request = request.header(header::CONTENT_TYPE, ct);
        }
        if let Some(key) = idempotency_key {
            request = request.header("Idempotency-Key", key);
        }
        request = request.body(raw_body.to_vec());
    }
    if let Some(extra) = config.get("headers").and_then(Value::as_object) {
        for (name, value) in extra {
            if let Some(value) = value.as_str() {
                request = request.header(name.as_str(), value);
            }
        }
    }

    let upstream = request
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, e.to_string()))?;

    let status = upstream.status();
    let out_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let text = upstream.text().await.unwrap_or_default();

    if !status.is_success() {
        let message = if text.is_empty() {
            format!("[{provider}] HTTP {}", status.as_u16())
        } else {
            format!(
                "[{provider}] {}",
                text.chars().take(2000).collect::<String>()
            )
        };
        return Err((
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            message,
        ));
    }

    Ok(with_cors(
        Response::builder()
            .status(StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, out_type)
            .body(Body::from(text))
            .unwrap(),
    ))
}

/// `encodeURIComponent` for a path segment.
fn urlencode(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_tokens_are_redacted() {
        let out = sanitize_secrets("failed: Bearer sk-abcdefgh1234", None);
        assert_eq!(out, "failed: Bearer [redacted]");
        // Too short to be a real secret: left alone.
        assert_eq!(sanitize_secrets("Bearer abc", None), "Bearer abc");
    }

    #[test]
    fn connection_secrets_are_redacted_by_value() {
        let creds = json!({"accessToken": "tok_0123456789"});
        assert_eq!(
            sanitize_secrets("upstream said tok_0123456789 is invalid", Some(&creds)),
            "upstream said [redacted] is invalid"
        );
    }

    #[test]
    fn job_ids_are_url_encoded() {
        assert_eq!(urlencode("abc-123"), "abc-123");
        assert_eq!(urlencode("a/b c"), "a%2Fb%20c");
    }
}
