//! `/v1/web/fetch` — port of `src/sse/handlers/fetch.js` (`handleFetch`).
//!
//! The dashboard's `/dashboard/media-providers/web` page drives two lanes; this
//! is the fetch half (search is [`super::search`]). The provider **is** the
//! model, so the request carries `provider` (or `model`), and a combo name there
//! expands through the shared [`super::combo_run`] driver.
//!
//! # Security notes
//!
//! * The target URL is checked literally and DNS-resolved before any outbound
//!   request, and the guard's own message is what the client sees (`fetch.js:89`).
//! * Credentials are selected server-side; the response never echoes one.
//! * Failures are marked under the `webfetch:{id}` lock so a provider connection
//!   shared with the chat lane (ollama) is not taken offline for chat
//!   (`fetch.js:171`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;

use crate::chat::accounts::{
    clear_account_error, get_provider_credentials, mark_account_unavailable, resolve_provider_id,
    Selection,
};
use crate::state::AppState;

use super::fetch::{self, handle_fetch_core};
use super::media_v1::{access_ctx, enforce_api_key};

/// `handleFetch` (`fetch.js:25`).
pub async fn web_fetch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(res) = enforce_api_key(&state, &headers) {
        return res;
    }
    let body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return fetch::error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };

    // `body.provider || body.model` — the first truthy value wins; a truthy
    // non-string then fails the `typeof providerInput !== "string"` check.
    let provider_input = match body.get("provider").filter(|v| db_repos::js_truthy(v)) {
        Some(v) => Some(v),
        None => body.get("model").filter(|v| db_repos::js_truthy(v)),
    }
    .and_then(Value::as_str)
    .filter(|s| !s.is_empty());
    let Some(provider_input) = provider_input else {
        return fetch::error_response(
            StatusCode::BAD_REQUEST,
            "Missing required field: provider (or model)",
        );
    };
    let provider_input = provider_input.to_string();

    let Some(url) = body
        .get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
    else {
        return fetch::error_response(StatusCode::BAD_REQUEST, "Missing required field: url");
    };

    if url.parse::<reqwest::Url>().is_err() {
        return fetch::error_response(StatusCode::BAD_REQUEST, "Invalid URL format");
    }
    // `assertPublicUrlResolved` — literal check, then the resolved addresses.
    if let Err(blocked) =
        ssrf_guard_core::assert_public_url_resolved_async(url, |host| async move {
            use tokio::net::lookup_host;
            let mut addrs = Vec::new();
            if let Ok(iter) = lookup_host((host.as_str(), 0)).await {
                for a in iter {
                    addrs.push(a.ip().to_string());
                }
            }
            addrs
        })
        .await
    {
        return fetch::error_response(StatusCode::BAD_REQUEST, &blocked.to_string());
    }

    let resolver = crate::chat::model::ModelResolver::new(&state.db);
    let combo_models = resolver.combo_models(&provider_input);

    {
        let ctx = access_ctx(&state, &headers);
        if let Some(res) = crate::key_access::enforce_provider(
            ctx.as_ref(),
            &provider_input,
            combo_models.as_deref(),
        ) {
            return res;
        }
    }

    if let Some(models) = combo_models {
        let run_state = state.clone();
        let run = move |b: &Value, m: String| {
            let mut member = b.clone();
            if let Value::Object(map) = &mut member {
                map.insert("provider".into(), Value::String(m.clone()));
                map.remove("model");
            }
            let st = run_state.clone();
            async move { single_provider_fetch(&st, &member, &m).await }
        };
        return super::combo_run::run_combo(&state, &body, &provider_input, models, run).await;
    }
    single_provider_fetch(&state, &body, &provider_input).await
}

/// `handleSingleProviderFetch` (`fetch.js:119`).
async fn single_provider_fetch(
    state: &Arc<AppState>,
    body: &Value,
    provider_input: &str,
) -> Response {
    let Some(url) = body.get("url").and_then(Value::as_str) else {
        return fetch::error_response(StatusCode::BAD_REQUEST, "Missing required field: url");
    };
    // `format || DEFAULT_FORMAT` — any truthy JSON value is used as-is, so a
    // non-string format still fails the provider's `formats.includes` check.
    let format = body
        .get("format")
        .filter(|v| db_repos::js_truthy(v))
        .map(crate::routes::fetch::js_coerce);
    let format = format.as_deref();
    let max_characters = crate::routes::fetch::js_max_chars(body.get("max_characters"));

    let provider_id = resolve_provider_id(provider_input);
    // `AI_PROVIDERS[id]` — the same table the source reads.
    let Some(resolved) = provider_registry::ui::ai_provider(&provider_id) else {
        return fetch::error_response(
            StatusCode::BAD_REQUEST,
            &format!("Unknown provider: {provider_input}"),
        );
    };
    let Some(provider_config) = resolved
        .get("fetchConfig")
        .filter(|v| !v.is_null())
        .cloned()
    else {
        return fetch::error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider {provider_id} does not support web fetch"),
        );
    };
    let fetch_provider = resolved
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(&provider_id)
        .to_string();

    // `resolvedProvider.noAuth` — no lane sets it today, kept for parity.
    if resolved
        .get("noAuth")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let result = handle_fetch_core(
            &state.http,
            url,
            format,
            max_characters,
            &fetch_provider,
            &provider_config,
            None,
        )
        .await;
        return match result {
            Ok(data) => json_with_cors(data.value),
            Err((status, message)) => fetch::error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            ),
        };
    }

    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    // `fetch.js:171` — a fetch failure must not take the account offline for chat.
    let lock_key = format!("webfetch:{provider_id}");

    loop {
        let selection =
            get_provider_credentials(state, &provider_id, &excluded, Some(&lock_key), None)
                .ok()
                .flatten();

        let creds = match selection {
            Some(Selection::Credentials(creds)) => creds,
            Some(Selection::AllRateLimited(info)) => {
                let message = last_error
                    .clone()
                    .or(info.last_error)
                    .unwrap_or_else(|| "Unavailable".into());
                let status = last_status
                    .or(info.last_error_code)
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE.as_u16());
                return super::search::unavailable(
                    status,
                    &format!("[{provider_id}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                );
            }
            None => {
                if excluded.is_empty() {
                    return fetch::error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider_id}"),
                    );
                }
                return fetch::error_response(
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

        let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
            state,
            &provider_id,
            &creds,
            false,
        )
        .await;

        let result = handle_fetch_core(
            &state.http,
            url,
            format,
            max_characters,
            &fetch_provider,
            &provider_config,
            Some(&fresh),
        )
        .await;

        match result {
            Ok(data) => {
                let _ = clear_account_error(state, Some(&connection_id), &fresh, Some(&lock_key));
                return json_with_cors(data.value);
            }
            Err((status, message)) => {
                let should_fallback = mark_account_unavailable(
                    state,
                    Some(&connection_id),
                    status,
                    Some(&message),
                    Some(&provider_id),
                    Some(&lock_key),
                    None,
                )
                .unwrap_or(false);
                if should_fallback {
                    excluded.push(connection_id);
                    last_error = Some(message);
                    last_status = Some(status);
                    continue;
                }
                return fetch::error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &message,
                );
            }
        }
    }
}

fn json_with_cors(value: Value) -> Response {
    let mut res = (StatusCode::OK, Json(value)).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    res.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fetch.js:131` — the lane is only these providers, all read from
    /// `AI_PROVIDERS[id].fetchConfig`.
    #[test]
    fn every_web_fetch_provider_has_a_fetch_config() {
        for id in [
            "ollama",
            "exa",
            "firecrawl",
            "jina-reader",
            "tavily",
            "tinyfish",
        ] {
            let p = provider_registry::ui::ai_provider(id)
                .unwrap_or_else(|| panic!("{id} missing from AI_PROVIDERS"));
            assert!(
                p.get("fetchConfig").is_some_and(|c| !c.is_null()),
                "{id} has no fetchConfig"
            );
            assert_eq!(p.get("id").and_then(Value::as_str), Some(id));
        }
        // A search-only provider must not answer the fetch lane.
        assert!(provider_registry::ui::ai_provider("serper")
            .and_then(|p| p.get("fetchConfig").cloned())
            .is_none_or(|c| c.is_null()));
    }
}
