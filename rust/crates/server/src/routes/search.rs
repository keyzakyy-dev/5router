//! `/v1/search` — port of `src/sse/handlers/search.js` and
//! `open-sse/handlers/search/{index,callers,normalizers,chatSearch}.js`.
//!
//! The dashboard's `/dashboard/media-providers/web` page drives two lanes, and
//! this is the search half of it (fetch is [`super::fetch_route`]).
//!
//! # Shape
//!
//! * The provider **is** the model: the request carries `provider` (or `model`),
//!   never a chat model id. A combo name in either field expands through the
//!   same ordering every other combo lane uses ([`super::combo_run`]).
//! * A provider with `searchConfig` talks to its dedicated search API
//!   ([`callers`] builds the request, [`normalizers`] maps the reply into the
//!   unified result shape). A provider with only `searchViaChat` wraps its chat
//!   endpoint ([`chat_search`]).
//! * Credentials never come from the request. Each attempt runs
//!   `checkAndRefreshToken` first, and a failure inside the fallback loop marks
//!   the connection unavailable under the `websearch:{id}` lock so a shared
//!   chat key is not taken offline for chat (`search.js:167`).
//!
//! # Security notes
//!
//! * `providerOptions.baseUrl` / `providerOptions.cx` are **client-supplied**.
//!   A base-url override is SSRF-hardened exactly as the source does
//!   (`callers.js:resolveBaseUrl`): http(s) only, then both the literal and the
//!   DNS-resolved check. `cx` is inert — it is only ever a query parameter to
//!   the provider's own URL.
//! * Credentials are selected server-side and never echoed; upstream error text
//!   is truncated to 200 characters before it reaches a client.
//! * Every decision is synchronous Rust over the registry tables, so a search
//!   provider the registry does not know is a clean 400, not a proxy.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::chat::accounts::{
    clear_account_error, get_provider_credentials, mark_account_unavailable, resolve_provider_id,
    Selection,
};
use crate::state::AppState;

use super::media_v1::{access_ctx, enforce_api_key, error_response};

mod callers;
mod chat_search;
mod normalizers;

/// `GLOBAL_TIMEOUT_MS` — the whole provider attempt, failover included.
const GLOBAL_TIMEOUT_MS: u64 = 15_000;
/// `REQUEST_TIMEOUT_MS` — the chat-search half of the budget.
const CHAT_SEARCH_TIMEOUT_MS: u64 = 15_000;

// ------------------------------------------------------------------ handler

/// `POST /v1/search` (`search.js:handleSearch`).
pub async fn search(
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

    // `body.provider || body.model` — the UI sends `model` because the provider
    // is the model for this lane.
    let provider_input = body
        .get("provider")
        .or_else(|| body.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let Some(provider_input) = provider_input else {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Missing required field: provider (or model)",
        );
    };
    let provider_input = provider_input.to_string();

    // `!query || typeof query !== "string" || !query.trim()`
    if body
        .get("query")
        .and_then(Value::as_str)
        .filter(|q| !q.trim().is_empty())
        .is_none()
    {
        return error_response(StatusCode::BAD_REQUEST, "Missing required field: query");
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
            // The member replaces the combo name in both fields the route reads.
            let mut member = b.clone();
            if let Value::Object(map) = &mut member {
                map.insert("provider".into(), Value::String(m.clone()));
                map.remove("model");
            }
            let st = run_state.clone();
            async move { single_provider_search(&st, &member, &m).await }
        };
        return super::combo_run::run_combo(&state, &body, &provider_input, models, run).await;
    }
    single_provider_search(&state, &body, &provider_input).await
}

/// `handleSingleProviderSearch` (`search.js:99`).
pub(super) async fn single_provider_search(
    state: &Arc<AppState>,
    body: &Value,
    provider_input: &str,
) -> Response {
    let provider_id = resolve_provider_id(provider_input);
    // `AI_PROVIDERS[id]` — the UI table carries searchConfig/searchViaChat for
    // the media-only providers the transport table does not list.
    let Some(provider_config) = provider_registry::ui::ai_provider(&provider_id) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Unknown provider: {provider_input}"),
        );
    };
    let search_config = provider_config.get("searchConfig").filter(|v| !v.is_null());
    let via_chat = provider_config
        .get("searchViaChat")
        .filter(|v| !v.is_null());
    if search_config.is_none() && via_chat.is_none() {
        return error_response(
            StatusCode::BAD_REQUEST,
            &format!("Provider {provider_id} does not support web search"),
        );
    }

    // `coreBody` — the subset core actually reads, query already trimmed.
    let core_body = core_body(body);

    // `resolvedProvider.noAuth` comes from `AI_PROVIDERS`, not the transport
    // table: searxng is no-auth only there (`searchConfig.authType "none"`).
    let no_auth = provider_config
        .get("noAuth")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || search_config
            .as_ref()
            .and_then(|c| c.get("authType"))
            .and_then(Value::as_str)
            == Some("none");
    if no_auth {
        let result = core_search(
            state,
            &core_body,
            &provider_id,
            search_config.cloned(),
            via_chat.cloned(),
            None,
        )
        .await;
        return result.into_response();
    }

    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    // `search.js:161` — some search providers reuse a related chat provider's
    // key (ollama-search → ollama).
    let fallback_provider = provider_config
        .get("credentialFallback")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // `search.js:167` — the lock is scoped to this capability. Without it a
    // fallback lock would take the shared chat key offline for chat too.
    let lock_key = format!("websearch:{provider_id}");

    loop {
        let mut credential_provider = provider_id.clone();
        let mut selection =
            get_provider_credentials(state, &provider_id, &excluded, Some(&lock_key), None)
                .ok()
                .flatten();

        // Fall back to the related chat provider's credentials when this
        // search provider has none of its own.
        if selection.is_none() {
            if let Some(fallback) = fallback_provider.as_deref() {
                selection =
                    get_provider_credentials(state, fallback, &excluded, Some(&lock_key), None)
                        .ok()
                        .flatten();
                if selection.is_some() {
                    credential_provider = fallback.to_string();
                }
            }
        }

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
                return unavailable(
                    status,
                    &format!("[{provider_id}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                );
            }
            None => {
                if excluded.is_empty() {
                    return error_response(
                        StatusCode::BAD_REQUEST,
                        &format!("No credentials for provider: {provider_id}"),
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

        let (fresh, _) = crate::services::token_refresh::ensure_fresh_credentials(
            state,
            &provider_id,
            &creds,
            false,
        )
        .await;

        let outcome = core_search(
            state,
            &core_body,
            &provider_id,
            search_config.cloned(),
            via_chat.cloned(),
            Some(&fresh),
        )
        .await;

        match outcome {
            CoreOutcome::Ok(payload) => {
                let _ = clear_account_error(state, Some(&connection_id), &fresh, Some(&lock_key));
                return json_ok(payload);
            }
            CoreOutcome::Err(status, message) => {
                let should_fallback = mark_account_unavailable(
                    state,
                    Some(&connection_id),
                    status,
                    Some(&message),
                    Some(&credential_provider),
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
                return error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &message,
                );
            }
        }
    }
}

/// `coreBody` — only the fields core reads, `query` trimmed
/// (`search.js:124-136`).
fn core_body(body: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "query".into(),
        json!(body
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()),
    );
    for key in [
        "max_results",
        "search_type",
        "country",
        "language",
        "time_range",
        "offset",
        "domain_filter",
        "content_options",
        "provider_options",
    ] {
        if let Some(v) = body.get(key) {
            out.insert(key.into(), v.clone());
        }
    }
    Value::Object(out)
}

// ------------------------------------------------------------------ core

/// Either the success envelope or the `(status, message)` a caller falls back on.
enum CoreOutcome {
    Ok(Value),
    Err(u16, String),
}

impl CoreOutcome {
    fn into_response(self) -> Response {
        match self {
            CoreOutcome::Ok(v) => json_ok(v),
            CoreOutcome::Err(status, message) => error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &message,
            ),
        }
    }

    fn success(&self) -> bool {
        matches!(self, CoreOutcome::Ok(_))
    }
}

/// `handleSearchCore` (`index.js`): sanitize, dispatch dedicated-or-chat, then
/// the retriable failover from the dedicated API to the chat wrapper.
async fn core_search(
    state: &Arc<AppState>,
    body: &Value,
    provider_id: &str,
    search_config: Option<Value>,
    via_chat: Option<Value>,
    creds: Option<&Value>,
) -> CoreOutcome {
    let started = Instant::now();

    let clean = match sanitize_query(body.get("query").and_then(Value::as_str).unwrap_or("")) {
        Ok(q) => q,
        Err(message) => return CoreOutcome::Err(400, message.into()),
    };
    let mut normalized = body.clone();
    if let Value::Object(map) = &mut normalized {
        map.insert("query".into(), Value::String(clean.clone()));
    }

    let result = if let Some(config) = search_config.as_ref() {
        dedicated_attempt(state, &normalized, provider_id, config, creds, started).await
    } else if let Some(via) = via_chat.as_ref() {
        chat_attempt(state, &clean, &normalized, provider_id, via, creds).await
    } else {
        return CoreOutcome::Err(
            400,
            format!("Provider {provider_id} does not support web search"),
        );
    };

    if result.success() {
        return result;
    }

    // `index.js:failover` — a retriable dedicated failure inside the global
    // window falls back to the chat wrapper, when the provider has one.
    if let CoreOutcome::Err(status, _) = &result {
        let retriable = !matches!(status, 400 | 401 | 403 | 404);
        if retriable && started.elapsed() < Duration::from_millis(GLOBAL_TIMEOUT_MS) {
            if let Some(via) = via_chat.as_ref().filter(|_| search_config.is_some()) {
                let fallback =
                    chat_attempt(state, &clean, &normalized, provider_id, via, creds).await;
                if fallback.success() {
                    return fallback;
                }
            }
        }
    }
    result
}

/// `tryDedicatedProvider` (`index.js`).
async fn dedicated_attempt(
    state: &Arc<AppState>,
    body: &Value,
    provider_id: &str,
    config: &Value,
    creds: Option<&Value>,
    started: Instant,
) -> CoreOutcome {
    let attempt_start = Instant::now();
    let token = creds
        // `apiKey || accessToken` — an empty-string key falls through.
        .and_then(|c| {
            ["apiKey", "accessToken"]
                .into_iter()
                .find_map(|k| c.get(k).filter(|v| db_repos::js_truthy(v)))
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    let auth_type = config.get("authType").and_then(Value::as_str).unwrap_or("");
    if auth_type != "none" && token.is_empty() {
        return CoreOutcome::Err(401, format!("No credentials for provider: {provider_id}"));
    }

    let max_results = body
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| {
            config
                .get("defaultMaxResults")
                .and_then(Value::as_u64)
                .unwrap_or(5)
        });
    let max_results = max_results.min(
        config
            .get("maxMaxResults")
            .and_then(Value::as_u64)
            .unwrap_or(100),
    );
    let search_type = body
        .get("search_type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            config
                .get("searchTypes")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "web".into());

    let params = callers::Params {
        query: body
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        search_type,
        max_results,
        token: token.to_string(),
        country: opt_str(body, "country"),
        language: opt_str(body, "language"),
        time_range: opt_str(body, "time_range"),
        offset: body.get("offset").and_then(Value::as_i64),
        domain_filter: body
            .get("domain_filter")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        content_options: body.get("content_options").cloned().unwrap_or(Value::Null),
        provider_options: body.get("provider_options").cloned().unwrap_or(Value::Null),
        provider_specific_data: creds
            .and_then(|c| c.get("providerSpecificData"))
            .cloned()
            .unwrap_or(Value::Null),
    };

    let request = match callers::build_search_request(provider_id, config, &params).await {
        Ok(r) => r,
        Err(message) => return CoreOutcome::Err(400, message),
    };

    // Timeout = min(provider timeout, remaining global), at least 1s.
    let remaining = GLOBAL_TIMEOUT_MS.saturating_sub(started.elapsed().as_millis() as u64);
    let timeout = config
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(10_000)
        .min(remaining.max(1_000));

    let text = match send_request(state, request, timeout).await {
        Ok(body) => body,
        Err((status, message)) => return CoreOutcome::Err(status, message),
    };

    let data: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(_) => return CoreOutcome::Err(502, format!("{provider_id} returned invalid JSON")),
    };

    let normalized = normalizers::normalize(provider_id, &data, &params.search_type);
    // TinyFish pages are a fixed 10 results; an offset inside the page is
    // applied locally.
    let page_offset = if provider_id == "tinyfish" && params.offset.unwrap_or(0) > 0 {
        (params.offset.unwrap_or(0) % 10) as usize
    } else {
        0
    };
    let results: Vec<Value> = normalized
        .results
        .into_iter()
        .skip(page_offset)
        .take(params.max_results as usize)
        .collect();

    let duration = attempt_start.elapsed().as_millis() as u64;
    let mut usage = Map::new();
    usage.insert("queries_used".into(), json!(1));
    usage.insert(
        "search_cost_usd".into(),
        config.get("costPerQuery").cloned().unwrap_or(Value::Null),
    );
    if let Some(credits) = config.get("creditsPerResult").and_then(Value::as_f64) {
        usage.insert(
            "provider_credits_used".into(),
            json!(results.len() as f64 * credits),
        );
    }

    let mut envelope = Map::new();
    envelope.insert("provider".into(), json!(provider_id));
    envelope.insert("query".into(), json!(params.query));
    envelope.insert("results".into(), Value::Array(results));
    envelope.insert("answer".into(), Value::Null);
    envelope.insert("usage".into(), Value::Object(usage));
    if let Some(pagination) = normalized.pagination {
        envelope.insert("pagination".into(), pagination);
    }
    envelope.insert(
        "metrics".into(),
        json!({
            "response_time_ms": duration,
            "upstream_latency_ms": duration,
            "total_results_available": normalized.total_results,
        }),
    );
    envelope.insert("errors".into(), json!([]));
    CoreOutcome::Ok(Value::Object(envelope))
}

/// Send a built request with the provider's timeout; the body text on a 2xx.
///
/// Mirrors `fetchPublic` (`ssrfGuard.js:202`): `redirect: "manual"` and each hop
/// re-validated, so a public provider URL cannot 30x into an internal one.
async fn send_request(
    state: &AppState,
    request: callers::BuiltRequest,
    timeout_ms: u64,
) -> Result<String, (u16, String)> {
    // `fetchPublic` validates the first URL too, before any request goes out.
    // `fetchPublic` throws from inside the try, so the caller's catch wraps it
    // in `<provider> error: <message>` (`search/index.js:140-143`).
    assert_resolved(&request.url)
        .await
        .map_err(|blocked| (502, format!("{} error: {}", request.provider, blocked)))?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    let mut url = request.url.clone();
    let mut hop = 0u32;
    let res: reqwest::Response = loop {
        let mut req = match request.method.as_str() {
            "GET" => state.http.get(&url),
            _ => state.http.post(&url),
        };
        for (name, value) in &request.headers {
            // `sanitizeHeaders` (`search/index.js:29`) — a header value is a
            // ByteString, so non-Latin-1 chars and edge whitespace come off.
            let value: String = value.chars().filter(|c| (*c as u32) <= 0xFF).collect();
            req = req.header(name.as_str(), value.trim());
        }
        if let Some(body) = &request.body {
            req = req
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.clone());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match req
            .timeout(remaining.max(Duration::from_millis(1)))
            .send()
            .await
        {
            Ok(res) => {
                let status = res.status();
                let location = res
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string);
                if !(300..400).contains(&status.as_u16()) || location.is_none() {
                    break res;
                }
                let Some(next) = reqwest::Url::parse(&url)
                    .ok()
                    .and_then(|base| base.join(location.as_deref().unwrap_or_default()).ok())
                else {
                    break res;
                };
                if hop >= 5 {
                    return Err((
                        502,
                        format!(
                            "{} error: Blocked URL: too many redirects",
                            request.provider
                        ),
                    ));
                }
                let next = next.to_string();
                if let Err(blocked) = assert_resolved(&next).await {
                    return Err((502, format!("{} error: {}", request.provider, blocked)));
                }
                url = next;
                hop += 1;
            }
            Err(e) if e.is_timeout() => {
                return Err((504, format!("{} timeout: {}", request.provider, e)))
            }
            Err(e) => return Err((502, format!("{} error: {}", request.provider, e))),
        }
    };

    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    if (200..300).contains(&status) {
        Ok(text)
    } else {
        Err((
            status,
            format!(
                "{} returned {}: {}",
                request.provider,
                status,
                truncate(&text, 200)
            ),
        ))
    }
}

/// `assertPublicUrlResolved` — literal check, then the resolved addresses.
async fn assert_resolved(url: &str) -> Result<(), ssrf_guard_core::BlockedUrl> {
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
}

/// The chat-wrapper half of a core attempt (`chatSearch.js:handleChatSearch`).
async fn chat_attempt(
    state: &Arc<AppState>,
    query: &str,
    body: &Value,
    provider_id: &str,
    via_chat: &Value,
    creds: Option<&Value>,
) -> CoreOutcome {
    let started = Instant::now();
    let Some(cfg) = chat_search::config(provider_id) else {
        return CoreOutcome::Err(
            400,
            format!("Unsupported chat-search provider: {provider_id}"),
        );
    };
    if query.is_empty() {
        return CoreOutcome::Err(400, "Missing query".into());
    }
    let token = creds
        // `apiKey || accessToken` — an empty-string key falls through.
        .and_then(|c| {
            ["apiKey", "accessToken"]
                .into_iter()
                .find_map(|k| c.get(k).filter(|v| db_repos::js_truthy(v)))
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    if token.is_empty() {
        return CoreOutcome::Err(401, "Missing credentials (apiKey or accessToken)".into());
    }
    if let Some(message) = (cfg.require_credentials)(creds) {
        return CoreOutcome::Err(401, message);
    }

    let limit = body
        .get("max_results")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(10);
    let model = via_chat
        .get("defaultModel")
        .and_then(Value::as_str)
        .unwrap_or("");
    let endpoint = via_chat
        .get("endpoint")
        .and_then(Value::as_str)
        .unwrap_or("")
        .replace("{model}", model);
    if endpoint.is_empty() {
        return CoreOutcome::Err(
            400,
            format!("Provider {provider_id} has no chat-search endpoint"),
        );
    }

    let payload = (cfg.build_body)(query, model, creds);
    let (upstream, _tokens_start) = (Instant::now(), Instant::now());

    let req = state
        .http
        .post(&endpoint)
        .timeout(Duration::from_millis(CHAT_SEARCH_TIMEOUT_MS))
        .header(header::CONTENT_TYPE, "application/json");
    let req = apply_chat_auth(req, &cfg.auth, token);
    let req = req.json(&payload);

    let response = match req.send().await {
        Ok(res) => res,
        Err(e) if e.is_timeout() => return CoreOutcome::Err(504, "Upstream timeout".into()),
        Err(e) => return CoreOutcome::Err(502, format!("Network error: {e}")),
    };
    let status = response.status().as_u16();
    let upstream_latency = upstream.elapsed().as_millis() as u64;

    let data: Value = match response.json().await {
        Ok(v) => v,
        Err(_) => {
            return CoreOutcome::Err(502, format!("Invalid upstream response (status {status})"))
        }
    };
    if !(200..300).contains(&status) {
        let message = data
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                data.get("error")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .or_else(|| {
                data.get("message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| format!("Upstream HTTP {status}"));
        return CoreOutcome::Err(status, message);
    }

    let extracted = (cfg.extract_answer)(&data);
    let retrieved_at = js_date_core::iso_from_millis(chrono::Utc::now().timestamp_millis() as f64)
        .unwrap_or_default();
    let results: Vec<Value> = extracted
        .citations
        .iter()
        .take(limit as usize)
        .enumerate()
        .map(|(idx, c)| chat_search::to_result(provider_id, c, idx, &retrieved_at))
        .collect();

    CoreOutcome::Ok(json!({
        "provider": provider_id,
        "query": query,
        "results": results,
        "answer": { "source": provider_id, "text": extracted.text, "model": model },
        "usage": {
            "queries_used": 1,
            "search_cost_usd": 0,
            "llm_tokens": extracted.tokens,
        },
        "metrics": {
            "response_time_ms": started.elapsed().as_millis() as u64,
            "upstream_latency_ms": upstream_latency,
            "total_results_available": Value::Null,
        },
        "errors": [],
    }))
}

/// The chat-search auth header. Every config in `chatSearch.js` uses bearer
/// except Gemini, which carries the key in `x-goog-api-key`.
fn apply_chat_auth(
    req: reqwest::RequestBuilder,
    auth: &chat_search::Auth,
    token: &str,
) -> reqwest::RequestBuilder {
    match auth {
        chat_search::Auth::GoogleKey => req.header("x-goog-api-key", token),
        chat_search::Auth::Bearer => req.bearer_auth(token),
    }
}

// ------------------------------------------------------------------ utils

/// `sanitizeQuery` (`index.js:25`). A control character is a hard reject; the
/// rest is trim + whitespace collapse.
///
/// `ponytail:` NFKC is skipped — the workspace has no Unicode-normalization
/// crate and adding one for a trim/collapse path is not worth the dependency.
/// Add `unicode-normalization` here if full-width/ligature folding ever matters.
fn sanitize_query(query: &str) -> Result<String, &'static str> {
    if query
        .chars()
        .any(|c| matches!(c as u32, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F))
    {
        return Err("Query contains invalid control characters");
    }
    let clean = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.is_empty() {
        return Err("Query is empty after normalization");
    }
    Ok(clean)
}

fn opt_str(body: &Value, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `errText.slice(0, 200)` (`search/index.js:109`) — JS indices are UTF-16 units.
fn truncate(text: &str, max: usize) -> String {
    if utils_core::utf16::len(text) > max {
        text[..utils_core::utf16::unit_to_byte(text, max)].to_string()
    } else {
        text.to_string()
    }
}

fn json_ok(value: Value) -> Response {
    let mut res = (StatusCode::OK, Json(value)).into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    res.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        header::HeaderValue::from_static("*"),
    );
    res
}

/// `unavailableResponse` — the retry-after + human form, CORS'd.
pub(super) fn unavailable(
    status: u16,
    message: &str,
    retry_after: &str,
    retry_after_human: &str,
) -> Response {
    let now = chrono::Utc::now().timestamp_millis();
    if let Ok(out) =
        error_core::unavailable_response(status, message, retry_after, retry_after_human, &[], now)
    {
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
    error_response(StatusCode::SERVICE_UNAVAILABLE, message)
}

/// The deduped citation set the chat normalizer returns, kept here so
/// [`chat_search`] can hand one shape back.
#[derive(Debug, Default, Clone)]
pub(crate) struct Citation {
    pub url: String,
    pub title: String,
    pub snippet: String,
    pub content: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_query_rejects_control_chars() {
        assert!(sanitize_query("ok query").is_ok());
        assert!(sanitize_query("bad\u{0007}query").is_err());
        assert_eq!(sanitize_query("  a   b  ").unwrap(), "a b");
        assert!(sanitize_query("   ").is_err());
    }

    /// `errText.slice(0, 200)` counts UTF-16 units, so an astral char counts 2.
    #[test]
    fn truncate_counts_utf16_units() {
        assert_eq!(truncate("hello", 200), "hello");
        assert_eq!(truncate("😀ab", 2), "😀");
        assert_eq!(truncate("😀ab", 3), "😀a");
    }

    #[test]
    fn core_body_drops_unknown_keys() {
        let body = json!({"query": "  hi  ", "max_results": 5, "junk": 1});
        let core = core_body(&body);
        assert_eq!(core["query"], json!("hi"));
        assert_eq!(core["max_results"], json!(5));
        assert!(core.get("junk").is_none());
    }

    /// Every registry provider that advertises `webSearch` must be reachable
    /// through one of the two dispatch halves — a provider that lands in
    /// neither is a silent 400 on a page that lists it.
    #[test]
    fn every_web_search_provider_dispatches() {
        for id in provider_registry::ids() {
            let Some(cfg) = provider_registry::provider_config(id) else {
                continue;
            };
            let kinds = cfg.get("serviceKinds").and_then(Value::as_array);
            if !kinds.is_some_and(|k| k.iter().any(|v| v.as_str() == Some("webSearch"))) {
                continue;
            }
            let dedicated = callers::build_sync_supported(id);
            let via_chat = cfg.get("searchViaChat").is_some_and(|v| !v.is_null());
            assert!(
                dedicated || via_chat,
                "{id} advertises webSearch but neither a builder nor searchViaChat exists"
            );
        }
    }
}
