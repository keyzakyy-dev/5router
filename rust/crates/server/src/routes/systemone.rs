//! `/v1/systemone` — `src/sse/handlers/systemone.js` +
//! `open-sse/handlers/systemoneCore.js` (ADR-138).
//!
//! System One decision models take a native `state`/`questions` payload and
//! answer with the provider's own JSON. There is no translator: the body is
//! forwarded (with the model selector swapped for the upstream id) and the
//! response comes back untouched, except that Cloudflare's `{ result }` wrapper
//! is unwrapped.
//!
//! # Security notes
//!
//! * `requireApiKey` and per-key access control both run before any credential
//!   lookup, so a denied request never touches an upstream account.
//! * The upstream token is read from the connection, never echoed: errors carry
//!   the provider's status and message, not the credential.
//! * A saved `providerSpecificData.baseUrl` override is honoured, which is what
//!   the source does; it is a *credential field*, writable only through the
//!   authenticated dashboard APIs, never from an inference request.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};

use crate::chat::accounts::{get_provider_credentials, Selection};
use crate::state::AppState;

/// `/systemone` is the rewrite source for `/api/v1/systemone`, so both prefixes
/// serve it; `v1::under` mounts it for `/v1`, `/api/v1` and `/v1/v1` too.
pub fn router() -> Router<Arc<AppState>> {
    Router::new().route("/systemone", post(systemone).options(options))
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
            axum::Json(error_core::build_error_body(status.as_u16(), Some(message))),
        )
            .into_response(),
    )
}

/// `validateSystemonePayload` — the trust boundary for the decision payload.
///
/// `payloadShape` comes from the registry entry for the model: `fields` for
/// extraction models (Cloudflare `clairic`), `questions` for decision models.
/// A custom model may override it; when neither is known, either map shape is
/// accepted, exactly as the source does.
pub fn validate_payload(
    body: &Value,
    shape: Option<&str>,
    is_known_model: bool,
) -> Option<&'static str> {
    if body.get("state").is_none_or(Value::is_null) {
        return Some("Missing required field: state");
    }
    let is_plain_object = |v: Option<&Value>| v.is_some_and(Value::is_object);
    let shape = shape
        .map(str::to_string)
        .or_else(|| is_known_model.then(|| "questions".to_string()));
    match shape.as_deref() {
        Some("fields") => {
            if !is_plain_object(body.get("fields")) {
                return Some("Missing required field: fields");
            }
            None
        }
        Some("questions") => {
            if !is_plain_object(body.get("questions")) {
                return Some("Missing required field: questions");
            }
            None
        }
        _ => {
            if !is_plain_object(body.get("questions")) && !is_plain_object(body.get("fields")) {
                return Some("Missing required field: questions");
            }
            None
        }
    }
}

/// `buildSystemoneUrl(override, cfg)` — a saved host override joined with the
/// registry `path`, without doubling a `/v1` or `/v1/systemone` the user
/// already included.
pub fn build_url(override_url: Option<&str>, cfg: &Value) -> Option<String> {
    let base = override_url.map(str::trim).filter(|b| !b.is_empty());
    let cfg_base = cfg.get("baseUrl").and_then(Value::as_str);
    let Some(base) = base else {
        return cfg_base.map(str::to_string);
    };
    let Some(path) = cfg.get("path").and_then(Value::as_str) else {
        return Some(base.to_string());
    };
    let host = base.trim_end_matches('/');
    let path = path.trim_end_matches('/');
    if host.ends_with(path) {
        return Some(host.to_string());
    }
    let prefix = match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    };
    if !prefix.is_empty() && host.ends_with(prefix) {
        return Some(format!("{host}{}", &path[prefix.len()..]));
    }
    Some(format!("{host}{path}"))
}

pub(crate) async fn systemone(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };

    // `requireApiKey` first, then per-key access — both before credentials.
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
    if settings
        .get("requireApiKey")
        .map(db_repos::js_truthy)
        .unwrap_or(false)
    {
        let key = crate::key_access::extract_client_api_key(&headers, None);
        let Some(key) = key else {
            return error_response(StatusCode::UNAUTHORIZED, "Missing API key");
        };
        if !db_repos::api_keys::validate_api_key(&state.db, &key).unwrap_or(false) {
            return error_response(StatusCode::UNAUTHORIZED, "Invalid API key");
        }
    }

    let Some(model_str) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    };
    if body.get("state").is_none_or(Value::is_null) {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: state");
    }

    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let (provider, model) = resolver.model_info(model_str);
    let Some(provider) = provider.filter(|p| !p.is_empty()) else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    };

    let access = crate::key_access::context(&state, &headers, None);
    if let Some(res) = crate::key_access::enforce_resolved(
        access.as_ref(),
        model_str,
        Some(&provider),
        Some(&model),
    ) {
        return res;
    }

    // A custom model may map this provider/model to a different upstream
    // selector (Cloudflare takes a short name, not the full id).
    let custom_upstream = custom_upstream_model_id(&state, &provider, &model);

    let provider_id = crate::chat::accounts::resolve_provider_id(&provider);
    let registry_model_id =
        provider_models_core::model_upstream_id(&provider_id, &json!(model), None);
    let registry_model = registry_model_id
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| model.clone());
    let upstream_model = custom_upstream.clone().unwrap_or(registry_model);

    let shape = provider_models_core::model_meta(&provider_id, &json!(model)).and_then(|meta| {
        meta.get("payloadShape")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let is_known_model = provider_models_core::model_meta(&provider_id, &json!(model)).is_some();
    if let Some(message) = validate_payload(&body, shape.as_deref(), is_known_model) {
        return error_response(StatusCode::BAD_REQUEST, message);
    }

    let cfg = provider_registry::media_config(&provider_id)
        .and_then(|m| m.get("systemoneConfig").cloned())
        .unwrap_or(Value::Null);

    let selections =
        match get_provider_credentials(&state, &provider, &[], Some(&model), Some(&model)) {
            Ok(Some(Selection::Credentials(creds))) => {
                // `checkAndRefreshToken` runs before the upstream call in
                // `systemone.js:133` / `systemoneRouter.js:65`; without it this
                // route forwards a token the provider already considers stale.
                // An API-key connection has no refresh token, so the helper
                // returns it untouched.
                let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                    &state, &provider, &creds, false,
                )
                .await;
                fresh
            }
            Ok(Some(Selection::AllRateLimited(info))) => {
                return error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    &format!(
                        "[{provider}/{model}] {}",
                        info.last_error.unwrap_or_else(|| "Unavailable".into())
                    ),
                )
            }
            Ok(None) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("No credentials for provider: {provider}"),
                )
            }
            Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
        };

    let override_url = selections
        .pointer("/providerSpecificData/baseUrl")
        .and_then(Value::as_str);
    let Some(mut target_url) = build_url(override_url, &cfg) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider '{provider}' does not support System One."),
        );
    };

    // Cloudflare-style endpoints embed the account and model in the path.
    if target_url.contains("{accountId}") {
        let Some(account_id) = selections
            .pointer("/providerSpecificData/accountId")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())
        else {
            return error_response(
                StatusCode::BAD_REQUEST,
                &format!("Provider '{provider}' requires accountId in providerSpecificData."),
            );
        };
        target_url = target_url.replace("{accountId}", account_id);
    }
    if target_url.contains("{model}") {
        target_url = target_url.replace("{model}", &model);
    }

    let token = selections
        .get("apiKey")
        .or_else(|| selections.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());

    let mut request_body = body.clone();
    if let Some(obj) = request_body.as_object_mut() {
        obj.insert("model".into(), json!(upstream_model));
    }

    let mut request = state
        .http
        .post(&target_url)
        .timeout(Duration::from_secs(60))
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_string(&request_body).unwrap_or_default());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(headers) = cfg.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                request = request.header(name.as_str(), value);
            }
        }
    }
    // Zen lanes expect the official client session header.
    if matches!(provider_id.as_str(), "opencode" | "opencode-zen") {
        request = request.header("x-opencode-session", opencode_session_id());
    }

    let upstream = match request.send().await {
        Ok(res) => res,
        Err(e) => {
            let err = error_core::JsError::new(e.to_string());
            return error_response(
                StatusCode::BAD_GATEWAY,
                &error_core::format_provider_error(&err, Some("502")),
            );
        }
    };

    let status = upstream.status();
    let text = upstream.text().await.unwrap_or_default();
    if !status.is_success() {
        let message = summarize_upstream_error(&text);
        return error_response(
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            &format!("[{provider}/{model}] {message}"),
        );
    }

    let mut payload: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => {
            return error_response(
                StatusCode::BAD_GATEWAY,
                &format!("Invalid JSON response from {provider}"),
            )
        }
    };

    // Cloudflare's REST API wraps the answer as { result, success, errors }.
    if payload.pointer("/result/answers").is_some() && payload.get("answers").is_none() {
        payload = payload["result"].clone();
    }

    record_usage(&state, &provider, &model, &selections, &payload);

    with_cors(
        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_string(&payload).unwrap_or_default(),
            ))
            .unwrap(),
    )
}

/// One System One evaluation against a resolved provider/model, returning the
/// parsed payload. Shared by the `/systemone` route and the smart combo router
/// (`resolveSmartChoice`), which needs the same credentials → refresh → POST
/// sequence without the CORS envelope or the HTTP error mapping.
///
/// `None` means "cannot evaluate" (no credentials, no endpoint). The caller
/// decides whether that is an error (route) or a fail-open fallback (combo).
pub(crate) async fn evaluate(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    body: &Value,
) -> Option<Value> {
    let cfg =
        provider_registry::media_config(&crate::chat::accounts::resolve_provider_id(provider))
            .and_then(|m| m.get("systemoneConfig").cloned())
            .unwrap_or(Value::Null);

    let selections = match get_provider_credentials(state, provider, &[], Some(model), Some(model))
    {
        Ok(Some(Selection::Credentials(creds))) => {
            let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
                state, provider, &creds, false,
            )
            .await;
            fresh
        }
        _ => return None,
    };

    let override_url = selections
        .pointer("/providerSpecificData/baseUrl")
        .and_then(Value::as_str);
    let mut target_url = build_url(override_url, &cfg)?;
    if target_url.contains("{accountId}") {
        let account_id = selections
            .pointer("/providerSpecificData/accountId")
            .and_then(Value::as_str)
            .filter(|a| !a.is_empty())?;
        target_url = target_url.replace("{accountId}", account_id);
    }
    if target_url.contains("{model}") {
        target_url = target_url.replace("{model}", model);
    }

    let provider_id = crate::chat::accounts::resolve_provider_id(provider);
    let token = selections
        .get("apiKey")
        .or_else(|| selections.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());

    let mut request = state
        .http
        .post(&target_url)
        .header(header::CONTENT_TYPE, "application/json")
        .body(serde_json::to_string(body).unwrap_or_default());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(headers) = cfg.get("headers").and_then(Value::as_object) {
        for (name, value) in headers {
            if let Some(value) = value.as_str() {
                request = request.header(name.as_str(), value);
            }
        }
    }
    if matches!(provider_id.as_str(), "opencode" | "opencode-zen") {
        request = request.header("x-opencode-session", opencode_session_id());
    }

    let upstream = request.send().await.ok()?;
    if !upstream.status().is_success() {
        return None;
    }
    let text = upstream.text().await.ok()?;
    let mut payload: Value = serde_json::from_str(&text).ok()?;
    if payload.pointer("/result/answers").is_some() && payload.get("answers").is_none() {
        payload = payload["result"].clone();
    }
    Some(payload)
}

/// `opencode-zen.js`'s `generateSessionId()` — `ses_` + 24 hex characters.
fn opencode_session_id() -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom_fill(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("ses_{hex}")
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), ()> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom").map_err(|_| ())?;
    f.read_exact(buf).map_err(|_| ())
}

/// A custom model registered for this provider may carry its own upstream
/// selector (Cloudflare's short model names, e.g. `clef`).
fn custom_upstream_model_id(state: &AppState, provider: &str, model: &str) -> Option<String> {
    // The registry entry is found by id or by one of its aliases; its own
    // alias fields are also accepted spellings of the same provider.
    let registered = provider_registry::provider(provider)
        .or_else(|| {
            let id = provider_models_core::resolve_provider_alias(provider);
            (id != provider)
                .then(|| provider_registry::provider(&id))
                .flatten()
        })
        .map(|p| p.config)
        .unwrap_or(Value::Null);
    let mut accepted: Vec<String> = vec![provider.to_string()];
    for key in ["id", "alias", "uiAlias"] {
        if let Some(v) = registered.get(key).and_then(Value::as_str) {
            accepted.push(v.to_string());
        }
    }
    if let Some(list) = registered.get("aliases").and_then(Value::as_array) {
        accepted.extend(list.iter().filter_map(Value::as_str).map(str::to_string));
    }
    db_repos::alias::get_custom_models(&state.db)
        .unwrap_or_default()
        .into_iter()
        .find(|c| {
            c.get("type").and_then(Value::as_str) == Some("systemone")
                && c.get("id").and_then(Value::as_str) == Some(model)
                && c.get("providerAlias")
                    .and_then(Value::as_str)
                    .is_some_and(|a| accepted.iter().any(|x| x == a))
        })
        .and_then(|c| {
            c.get("upstreamModelId")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|s| !s.is_empty())
}

fn summarize_upstream_error(text: &str) -> String {
    // The provider's error is echoed, bounded: some upstreams reflect the
    // request (and therefore headers) back in their error text.
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "Upstream error".to_string();
    }
    trimmed.chars().take(2000).collect()
}

/// `saveRequestUsage` — best effort; a usage write must never fail the call.
fn record_usage(state: &AppState, provider: &str, model: &str, creds: &Value, payload: &Value) {
    let Some(usage) = payload.get("usage") else {
        return;
    };
    let prompt = usage
        .get("input_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let completion = usage
        .get("output_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mut entry = usage_repo::UsageEntry {
        timestamp: None,
        provider: Some(provider.to_string()),
        model: Some(model.to_string()),
        connection_id: creds
            .get("connectionId")
            .and_then(Value::as_str)
            .map(str::to_string),
        api_key: None,
        endpoint: Some("/v1/systemone".to_string()),
        status: Some("success".to_string()),
        tokens: json!({
            "prompt_tokens": prompt,
            "completion_tokens": completion,
            "total_tokens": prompt + completion,
        }),
        cost: None,
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    if let Ok(mut tracker) = state.usage.lock() {
        let _ = usage_repo::save_request_usage(&mut tracker, &state.db, &mut entry, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_requires_state_first() {
        assert_eq!(
            validate_payload(&json!({}), None, false),
            Some("Missing required field: state")
        );
        assert_eq!(
            validate_payload(&json!({"state": null}), None, false),
            Some("Missing required field: state")
        );
    }

    #[test]
    fn known_models_default_to_the_questions_shape() {
        let body = json!({"state": {}, "questions": {}});
        assert_eq!(validate_payload(&body, None, true), None);
        let body = json!({"state": {}, "fields": {}});
        assert_eq!(
            validate_payload(&body, None, true),
            Some("Missing required field: questions")
        );
    }

    #[test]
    fn fields_shape_is_the_extraction_contract() {
        let body = json!({"state": {}, "fields": {"a": 1}});
        assert_eq!(validate_payload(&body, Some("fields"), true), None);
        assert_eq!(
            validate_payload(&json!({"state": {}}), Some("fields"), true),
            Some("Missing required field: fields")
        );
    }

    #[test]
    fn an_unregistered_model_accepts_either_map() {
        assert_eq!(
            validate_payload(&json!({"state": {}, "questions": {}}), None, false),
            None
        );
        assert_eq!(
            validate_payload(&json!({"state": {}, "fields": {}}), None, false),
            None
        );
        assert_eq!(
            validate_payload(&json!({"state": {}}), None, false),
            Some("Missing required field: questions")
        );
    }

    #[test]
    fn url_override_joins_without_doubling() {
        let cfg = json!({"baseUrl": "https://api.example/v1/systemone", "path": "/v1/systemone"});
        assert_eq!(
            build_url(Some("https://host"), &cfg).as_deref(),
            Some("https://host/v1/systemone")
        );
        assert_eq!(
            build_url(Some("https://host/v1/systemone"), &cfg).as_deref(),
            Some("https://host/v1/systemone")
        );
        assert_eq!(
            build_url(Some("https://host/v1"), &cfg).as_deref(),
            Some("https://host/v1/systemone")
        );
        assert_eq!(
            build_url(Some("https://host/"), &json!({})).as_deref(),
            Some("https://host/")
        );
        assert_eq!(
            build_url(None, &cfg).as_deref(),
            Some("https://api.example/v1/systemone")
        );
    }
}
