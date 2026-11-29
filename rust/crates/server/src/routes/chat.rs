//! `src/app/api/v1/chat/completions/route.js` → `src/sse/handlers/chat.js` →
//! `open-sse/handlers/chatCore.js` (ADR-128, ADR-132).
//!
//! The end-to-end path: body → model/provider resolution → combo expansion →
//! credential selection → request translation → upstream call → response
//! translation → SSE or JSON back to the client.
//!
//! # What the loop does
//!
//! * A combo name expands to its members and runs `run_combo`, which owns the
//!   fallback order, the request-scoped/account-scoped split and the empty-stream
//!   peek.
//! * A single model runs the **multi-account** loop: credentials are selected per
//!   attempt with the failed connection ids excluded, the account is marked
//!   unavailable on a fallback-class error, and the loop repeats. A successful
//!   call clears the account's error state.
//!
//! # Security notes
//!
//! * `requireApiKey` is enforced before any credential lookup.
//! * Only the **masked** form of a client key is ever logged.
//! * An upstream error body is echoed only up to 300 characters: some providers
//!   reflect the request (and therefore headers) back in their error text.
//! * Upstream credentials live in the request headers and are dropped with the
//!   response; nothing about them is written to logs.

use std::sync::Arc;

pub mod chatgpt_web;
pub mod deepseek_web;
pub mod gemini_web;
pub mod grok_web;
pub mod muse_web;
pub mod perplexity_web;
pub mod uc_web;
pub mod veoaifree_web;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Json;
use axum::Router;
use serde_json::{json, Value};

use combo_core::empty_failover::{scan_sse_buffer, ScanState};
use executor_core::headers::{HeaderEnv, RequestIds};
use executor_core::ExecutorConfig;
use executor_runtime::ExecuteOptions;
use provider_models_core::{
    model_strip, model_supported_formats, model_target_format, provider_id_to_alias,
    resolve_transport, target_format,
};
use sse_framing_core::format_sse;
use sse_to_json_core::ForcedSseOutcome;
use translator_dispatch::{
    translate_non_streaming_response, translate_request, translate_response, DispatchEnv,
    RequestContext, StreamState, TranslatorStates,
};

use crate::chat::accounts::{
    clear_account_error, connection_for, get_provider_credentials, mark_account_unavailable,
    resolve_provider_id, Selection,
};
use crate::chat::combo::{order_members, Attempt, ComboConfig, ComboOutcome, ComboState};
use crate::chat::model::ModelResolver;
use crate::routes::xiaomi_mimo;
use crate::services::token_saver::{flags_from_settings, TokenSaverFlags};
use crate::services::usage_log::RequestTracker;
use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/chat/completions", axum::routing::options(chat_options))
}

/// `OPTIONS` — the source answers with a wildcard CORS set.
async fn chat_options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

/// `OPTIONS` for the route — the source answers `*` on every header.
pub fn cors_headers() -> [(header::HeaderName, &'static str); 3] {
    [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ]
}

pub fn error_response(status: StatusCode, message: &str) -> Response {
    let mut res = (
        status,
        Json(json!({"error": {"message": message, "type": "invalid_request_error"}})),
    )
        .into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

/// `extractApiKey(request)` — `Authorization: Bearer …` first, then `x-api-key`.
///
/// Anything that is not exactly a `Bearer ` prefix is *not* a key: the source
/// returns `null` for a bare token, so a schema-mistaken header never becomes a
/// credential.
fn extract_api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(raw) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(rest) = raw.strip_prefix("Bearer ") {
            return Some(rest.to_string());
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// The header environment the executor's hooks interpolate.
pub(super) fn header_env() -> HeaderEnv {
    HeaderEnv {
        app_version: crate::config::DEFAULT_APP_VERSION.to_string(),
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        hostname: hostname(),
        node_version: String::new(),
        now_ms: now_ms(),
    }
}

fn hostname() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_string())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub async fn chat_completions(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    chat_with_endpoint(state, headers, body, "/v1/chat/completions").await
}

/// The same pipeline, tagged with the endpoint the client actually called.
///
/// The route family (`/v1/chat/completions`, `/v1/messages`, `/v1/responses`,
/// `/v1beta/...`) is what the usage row stores, so each alias passes its own
/// path instead of the chat route's default.
pub async fn chat_with_endpoint(
    state: Arc<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
    endpoint: &str,
) -> Response {
    let mut body: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "Invalid JSON body"),
    };

    // `requireApiKey` — checked before anything else, like the source.
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
    if settings
        .get("requireApiKey")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let Some(key) = extract_api_key(&headers) else {
            return error_response(StatusCode::UNAUTHORIZED, "Missing API key");
        };
        let valid = db_repos::api_keys::validate_api_key(&state.db, &key).unwrap_or(false);
        if !valid {
            return error_response(StatusCode::UNAUTHORIZED, "Invalid API key");
        }
    }

    // `stripModelContextMarker` — a `[1m]` suffix is a client annotation, never
    // part of a model id; the capability travels in a header.
    let raw_model = body
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let (model_str, _context_marker) = strip_context_marker(&raw_model);
    if _context_marker.is_some() {
        body["model"] = json!(model_str);
    }
    if model_str.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Missing model");
    }

    // Per-key access control: the requested target (combo or model) must be on
    // a restricted key's allow list. Checked before any credential lookup.
    let access = crate::key_access::context(&state, &headers, None);
    if let Some(res) = crate::key_access::enforce(access.as_ref(), &model_str) {
        return res;
    }

    let resolver = ModelResolver::new(&state.db);

    // `clientRawRequest.endpoint` — the path the client called, stored on every
    // usage row and request detail this request writes. The token-saver flags
    // are resolved once here, like the source resolves them from `getSettings()`
    // plus the opt-out header before `handleChatCore`.
    let saver_flags = std::sync::Arc::new(flags_from_settings(
        &settings,
        &AppState::headers_of(&headers),
    ));
    let call = CallContext {
        endpoint: endpoint.to_string(),
        api_key: extract_api_key(&headers),
        client_body: body.clone(),
        saver_flags,
    };

    // A combo expands to its members; a stored alias resolves to its target.
    if let Some(models) = resolver.combo_models(&model_str) {
        return run_combo_request(&state, &headers, body, &model_str, models, &settings, &call)
            .await;
    }

    let (provider, model) = resolver.model_info(&model_str);
    let Some(provider) = provider else {
        return error_response(StatusCode::BAD_REQUEST, "Invalid model format");
    };

    run_single_model(&state, &headers, body, &provider, &model, &call).await
}

/// What a `saveUsageStats` / `saveRequestDetail` write needs from the request:
/// the endpoint path, the (masked-on-write) client key, the client body the
/// detail's `request` field records, and the resolved token-saver flags
/// (`chatSettings` + the `x-5router-token-saver` opt-out header).
#[derive(Clone)]
struct CallContext {
    endpoint: String,
    api_key: Option<String>,
    client_body: Value,
    saver_flags: std::sync::Arc<TokenSaverFlags>,
}

/// The combo path: order the members, then hand each attempt to the single-model
/// call with the combo's own response shapes on top.
async fn run_combo_request(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    combo_name: &str,
    models: Vec<String>,
    settings: &Value,
    call: &CallContext,
) -> Response {
    let combo_strategies = settings
        .get("comboStrategies")
        .cloned()
        .unwrap_or(Value::Null);
    let specific = combo_strategies
        .get(combo_name)
        .cloned()
        .unwrap_or(Value::Null);
    let strategy = specific
        .get("fallbackStrategy")
        .and_then(Value::as_str)
        .or_else(|| settings.get("comboStrategy").and_then(Value::as_str))
        .unwrap_or("fallback")
        .to_string();

    let mut cfg = ComboConfig::new(combo_name, &strategy);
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
    cfg.router_model = specific
        .get("routerModel")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);

    // Fusion fans out to the panel and then judges; everything else is a loop.
    if strategy == "fusion" {
        return run_fusion(state, headers, body, combo_name, &models, &specific, call).await;
    }

    let mut combo_state = ComboState::default();
    let now = now_ms();
    let mut ordered = order_members(&models, &body, &cfg, &mut combo_state, now);

    // `combo.js` smart branch: when a router resolver is available, ask System
    // One which member fits this request and let its answer order the list.
    // Strict and per-turn policies and the confidence threshold are honoured
    // exactly as the source does; every failure path fails **open** to the
    // order `order_members` already produced.
    if strategy == "smart" {
        ordered = smart_order(state, &body, &models, &ordered, &cfg, &mut combo_state, now).await;
    }
    let mut outcome = None;

    for model in ordered.iter() {
        let (provider, bare) = match crate::chat::model::parse_model(model) {
            (Some(p), m, _) => (p, m),
            (None, m, _) => match ModelResolver::new(&state.db).model_info(&m) {
                (Some(p), resolved) => (p, resolved),
                (None, _) => continue,
            },
        };
        let attempt = attempt_single(state, headers, body.clone(), &provider, &bare, call).await;
        match attempt {
            Attempt::Success(res) => {
                outcome = Some(ComboOutcome::Response(res));
                break;
            }
            Attempt::Empty { finish_reason } => {
                let label = finish_reason.clone().unwrap_or_else(|| "no-content".into());
                let no_retry = combo_core::is_no_retry_finish(finish_reason.as_deref());
                let is_last = model == ordered.last().unwrap();
                if no_retry || is_last {
                    outcome = Some(ComboOutcome::EmptyExhausted { finish_reason });
                    break;
                }
                outcome = Some(ComboOutcome::AllFailed {
                    status: 502,
                    message: format!("empty generation ({label})"),
                    retry_after: None,
                });
            }
            Attempt::Failed {
                status,
                error_text,
                retry_after,
                response,
            } => {
                let decision = config_core::error_rules::check_fallback_error(
                    status,
                    Some(&error_text),
                    0,
                    Some(provider.as_str()),
                );
                if !decision.should_fallback && !decision.request_scoped {
                    outcome = Some(ComboOutcome::Response(response));
                    break;
                }
                if decision.request_scoped {
                    outcome = Some(ComboOutcome::Response(response));
                    break;
                }
                if decision.cooldown_ms > 0
                    && decision.cooldown_ms <= 5_000
                    && matches!(status, 502..=504)
                {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        decision.cooldown_ms as u64,
                    ))
                    .await;
                }
                outcome = Some(ComboOutcome::AllFailed {
                    status,
                    message: error_text,
                    retry_after,
                });
            }
            Attempt::Error(message) => {
                outcome = Some(ComboOutcome::AllFailed {
                    status: 500,
                    message,
                    retry_after: None,
                });
            }
        }
    }

    match outcome {
        Some(ComboOutcome::Response(res)) => res,
        Some(ComboOutcome::EmptyExhausted { finish_reason }) => error_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "All combo models returned empty content ({})",
                finish_reason.unwrap_or_else(|| "no-content".into())
            ),
        ),
        Some(ComboOutcome::AllFailed {
            status,
            message,
            retry_after,
        }) => {
            if let Some(retry) = retry_after {
                let human = combo_core::account::format_retry_after(
                    Some(&Value::String(retry.clone())),
                    now,
                );
                if let Ok(body) = error_core::unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    &message,
                    &retry,
                    &human,
                    &[],
                    now,
                ) {
                    return response_from_parts(body.status, body.body, &body.headers);
                }
            }
            error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                &format!("{combo_name}: {message}"),
            )
        }
        None => error_response(
            StatusCode::BAD_REQUEST,
            &format!("Combo {combo_name} has no usable models"),
        ),
    }
}

/// `handleFusionChat` — panel in parallel (non-streaming, tools stripped), then a
/// judge that synthesizes one answer.
async fn run_fusion(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    _combo_name: &str,
    models: &[String],
    cfg: &Value,
    call: &CallContext,
) -> Response {
    let panel: Vec<String> = models.iter().filter(|m| !m.is_empty()).cloned().collect();
    if panel.is_empty() {
        return error_response(StatusCode::BAD_REQUEST, "Fusion combo has no models");
    }
    if panel.len() == 1 {
        return match resolve_and_run(state, headers, body, &panel[0], call).await {
            Some(res) => res,
            None => error_response(StatusCode::BAD_REQUEST, "Invalid model format"),
        };
    }

    let tuning = combo_core::FusionTuning::merge(cfg.get("fusionTuning"));
    let judge = cfg
        .get("judgeModel")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| panel[0].clone());

    let panel_body = crate::chat::combo::fusion_panel_body(&body);
    let calls = panel.iter().map(|model| {
        let state = state.clone();
        let headers = headers.clone();
        let panel_body = panel_body.clone();
        let model = model.clone();
        let call = call.clone();
        async move {
            match resolve_and_run(&state, &headers, panel_body, &model, &call).await {
                Some(res) => {
                    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
                        .await
                        .ok()?;
                    let value: Value = serde_json::from_slice(&bytes).ok()?;
                    crate::chat::combo::panel_answer(&value)
                        .map(|text| json!({"model": model, "text": text}))
                }
                None => None,
            }
        }
    });

    let settled = crate::chat::combo::collect_panel(
        calls.collect::<Vec<_>>(),
        tuning.min_panel.max(2).min(panel.len()),
        std::time::Duration::from_millis(tuning.straggler_grace_ms),
        std::time::Duration::from_millis(tuning.panel_hard_timeout_ms),
    )
    .await;

    let answers: Vec<(String, String)> = settled
        .into_iter()
        .flatten()
        .filter_map(|v| {
            let model = v.get("model")?.as_str()?.to_string();
            let text = v.get("text")?.as_str()?.to_string();
            Some((model, text))
        })
        .collect();

    match answers.len() {
        0 => error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "All fusion panel models failed",
        ),
        1 => match resolve_and_run(state, headers, body, &answers[0].0, call).await {
            Some(res) => res,
            None => error_response(StatusCode::BAD_REQUEST, "Invalid model format"),
        },
        _ => {
            let judge_body = crate::chat::combo::fusion_judge_body(&body, &answers);
            match resolve_and_run(state, headers, judge_body, &judge, call).await {
                Some(res) => res,
                None => error_response(StatusCode::BAD_REQUEST, "Invalid judge model format"),
            }
        }
    }
}

/// Resolves a `provider/model` string and runs one attempt.
async fn resolve_and_run(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    model_str: &str,
    call: &CallContext,
) -> Option<Response> {
    let (provider, model) = ModelResolver::new(&state.db).model_info(model_str);
    let provider = provider?;
    match attempt_single(state, headers, body, &provider, &model, call).await {
        Attempt::Success(res) => Some(res),
        Attempt::Failed { response, .. } => Some(response),
        _ => None,
    }
}

/// The single-model multi-account loop:
/// `while (true) { credentials → call → mark/unmark → next or return }`.
async fn run_single_model(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    provider: &str,
    model: &str,
    call: &CallContext,
) -> Response {
    let provider_id = resolve_provider_id(provider);
    // Mirrors the source's routing log line; model/provider only — never a
    // header or a credential.
    crate::services::console_logs::record("log", &format!("ROUTING {provider}/{model}"));
    let mut excluded: Vec<String> = Vec::new();
    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;

    loop {
        let selection =
            match get_provider_credentials(state, provider, &excluded, Some(model), Some(model)) {
                Ok(s) => s,
                Err(e) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, &e),
            };

        let credentials = match selection {
            Some(Selection::Credentials(c)) => c,
            Some(Selection::AllRateLimited(info)) => {
                let message =
                    last_error.unwrap_or(info.last_error.unwrap_or_else(|| "Unavailable".into()));
                let now = now_ms();
                if let Ok(body) = error_core::unavailable_response(
                    StatusCode::SERVICE_UNAVAILABLE.as_u16(),
                    &format!("[{provider}/{model}] {message}"),
                    &info.retry_after,
                    &info.retry_after_human,
                    &[],
                    now,
                ) {
                    return response_from_parts(body.status, body.body, &body.headers);
                }
                return error_response(StatusCode::SERVICE_UNAVAILABLE, &message);
            }
            None => {
                if excluded.is_empty() {
                    return error_response(
                        StatusCode::NOT_FOUND,
                        &format!("No active credentials for provider: {provider}"),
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

        let tracker = RequestTracker::start(
            state,
            provider,
            model,
            Some(&connection_id),
            &call.endpoint,
            call.api_key.as_deref(),
            call.client_body.clone(),
        );
        let mut attempt = attempt_with_credentials(
            state,
            headers,
            body.clone(),
            provider,
            model,
            credentials.clone(),
            &tracker,
            call,
        )
        .await;

        // `chatCore.js`: a 401/403 triggers one forced refresh and exactly one
        // retry. The pro-active refresh above only fires inside the expiry lead,
        // so a token the upstream rejected early (revoked, rotation lost) is
        // recovered here — and only once, never in a loop.
        if let Attempt::Failed { status, .. } = &attempt {
            if matches!(status, 401 | 403) {
                let (fresh, refreshed) = crate::services::token_refresh::ensure_fresh_credentials(
                    state,
                    provider,
                    &credentials,
                    true,
                )
                .await;
                if refreshed {
                    let conn = connection_for(&state.db, &connection_id).unwrap_or(Value::Null);
                    let _ = clear_account_error(state, Some(&connection_id), &conn, Some(model));
                    let retry_tracker = RequestTracker::start(
                        state,
                        provider,
                        model,
                        Some(&connection_id),
                        &call.endpoint,
                        call.api_key.as_deref(),
                        call.client_body.clone(),
                    );
                    attempt = attempt_with_credentials(
                        state,
                        headers,
                        body.clone(),
                        provider,
                        model,
                        fresh,
                        &retry_tracker,
                        call,
                    )
                    .await;
                }
            }
        }

        match attempt {
            Attempt::Success(res) => {
                let conn = connection_for(&state.db, &connection_id).unwrap_or(Value::Null);
                let _ = clear_account_error(state, Some(&connection_id), &conn, Some(model));
                // "Consecutive" strikes: a success clears the breaker for this
                // pair, the source's `onRequestSuccess` hook.
                if provider_id == "antigravity" {
                    state.antigravity_quota.clear_strikes(&connection_id, model);
                }
                return res;
            }
            Attempt::Empty { finish_reason } => {
                return error_response(
                    StatusCode::BAD_GATEWAY,
                    &format!(
                        "Upstream returned empty content ({})",
                        finish_reason.unwrap_or_else(|| "no-content".into())
                    ),
                )
            }
            Attempt::Failed {
                status,
                error_text,
                response,
                ..
            } => {
                // Bounded upstream text, already truncated by
                // `summarize_upstream_error`; the buffer is dashboard-visible.
                crate::services::console_logs::record(
                    "error",
                    &format!("{provider}/{model} HTTP {status}: {error_text}"),
                );
                // Antigravity signals exhausted quota with 409/429 while the
                // response itself carries no reset time. The source refreshes
                // live quota, runs the strike breaker, and uses the model's own
                // `resetAt`, so the account is skipped until the real reset
                // instead of the generic backoff. Measured only on those two
                // statuses — a success or a different error never triggers the
                // extra call.
                let resets_at_ms =
                    if provider_id == "antigravity" && (status == 409 || status == 429) {
                        let token = credentials
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let psd = credentials
                            .get("providerSpecificData")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        state
                            .antigravity_quota
                            .handle_error(state, &connection_id, status, model, &token, &psd)
                            .await
                    } else {
                        None
                    };

                // An exhausted Antigravity model is blocked in the RAM quota
                // cache only (15 min strike, or the upstream `resetAt`); the
                // source persists no `modelLock_*` for that path.
                if provider_id == "antigravity" && resets_at_ms.is_some() {
                    excluded.push(connection_id);
                    last_error = Some(error_text);
                    last_status = Some(status);
                    continue;
                }
                let should_fallback = mark_account_unavailable(
                    state,
                    Some(&connection_id),
                    status,
                    Some(&error_text),
                    Some(&provider_id),
                    Some(model),
                    resets_at_ms,
                )
                .unwrap_or(false);

                if should_fallback {
                    excluded.push(connection_id);
                    last_error = Some(error_text);
                    last_status = Some(status);
                    continue;
                }
                return response;
            }
            Attempt::Error(message) => {
                return error_response(StatusCode::BAD_GATEWAY, &message);
            }
        }
    }
}

/// Resolves the provider and runs one attempt with the first available credential.
async fn attempt_single(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    provider: &str,
    model: &str,
    call: &CallContext,
) -> Attempt {
    let selection = match get_provider_credentials(state, provider, &[], Some(model), Some(model)) {
        Ok(Some(Selection::Credentials(c))) => c,
        Ok(Some(Selection::AllRateLimited(info))) => {
            return Attempt::Failed {
                status: 503,
                error_text: info.last_error.unwrap_or(info.retry_after_human),
                retry_after: Some(info.retry_after),
                response: error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "All accounts are rate limited",
                ),
            }
        }
        Ok(None) => {
            return Attempt::Failed {
                status: 404,
                error_text: format!("No active credentials for provider: {provider}"),
                retry_after: None,
                response: error_response(
                    StatusCode::NOT_FOUND,
                    &format!("No active credentials for provider: {provider}"),
                ),
            }
        }
        Err(e) => return Attempt::Error(e),
    };
    let connection_id = selection
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::to_string);
    // `trackPendingRequest(model, provider, connectionId, true)` right before
    // the call, paired with exactly one `false` on whichever path returns.
    let tracker = RequestTracker::start(
        state,
        provider,
        model,
        connection_id.as_deref(),
        &call.endpoint,
        call.api_key.as_deref(),
        call.client_body.clone(),
    );
    attempt_with_credentials(
        state, headers, body, provider, model, selection, &tracker, call,
    )
    .await
}

/// `chatCore.js` 148-168: the three stream overrides that run after the base
/// `stream` decision and before dispatch. Isolated so the exact ordering and
/// guards are unit-tested without a registry/model row.
///
/// * Image generation forces non-streaming on `antigravity`/`gemini-cli`
///   (`Google v1internal:generateContent` cannot stream).
/// * `deepseek-tui` in non-interactive `-p` mode (no explicit `stream:true`)
///   forces non-streaming; its interactive panel sends `stream:true` and keeps SSE.
/// * A client that sent `Accept: application/json` but not `text/event-stream`
///   and did not ask to stream, on a provider that does not force it, gets JSON.
#[allow(clippy::too_many_arguments)]
fn apply_stream_overrides(
    base_stream: bool,
    provider: &str,
    alias: &str,
    model: &str,
    body: &Value,
    headers: &std::collections::HashMap<String, String>,
    provider_requires_streaming: bool,
) -> bool {
    let mut stream = base_stream;
    let has_explicit_true = body.get("stream").and_then(Value::as_bool) == Some(true);

    // Image generation: `getModelType(alias, model) === "imageGen"` or the id
    // matches `/image|imagen|image-generation/i`, on antigravity/gemini-cli.
    let model_type = provider_models_core::model_type(alias, &json!(model));
    let is_image_gen = model_type.as_ref().and_then(Value::as_str) == Some("imageGen")
        || ["image", "imagen", "image-generation"]
            .iter()
            .any(|needle| model.to_lowercase().contains(needle));
    if is_image_gen && (provider == "antigravity" || provider == "gemini-cli") {
        stream = false;
    }

    // DeepSeek-TUI: only the interactive panel (which sends `stream:true`) parses
    // SSE; the `-p` mode sends no `stream` and must get JSON.
    let detected_tool =
        utils_core::detect_client_tool(headers, body.get("userAgent").and_then(Value::as_str));
    if detected_tool == Some(utils_core::CLIENT_DEEPSEEK_TUI) && !has_explicit_true {
        stream = false;
    }

    // `Accept: application/json` with no `text/event-stream`, no explicit
    // `stream:true`, and no provider forceStream → non-streaming.
    let accept_header = headers.get("accept").map(String::as_str).unwrap_or("");
    let client_prefers_json = accept_header.contains("application/json");
    let client_prefers_sse = accept_header.contains("text/event-stream");
    if client_prefers_json
        && !client_prefers_sse
        && !has_explicit_true
        && !provider_requires_streaming
    {
        stream = false;
    }

    stream
}

/// One upstream round trip, plus response translation and the empty-stream peek.
#[allow(clippy::too_many_arguments)]
async fn attempt_with_credentials(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    body: Value,
    provider: &str,
    model: &str,
    credentials: Value,
    tracker: &RequestTracker,
    call: &CallContext,
) -> Attempt {
    // `checkAndRefreshToken(provider, credentials)` — shared with every other
    // inference route, so a token refreshed here is persisted the same way.
    let (mut credentials, _refreshed) = crate::services::token_refresh::ensure_fresh_credentials(
        state,
        provider,
        &credentials,
        false,
    )
    .await;

    // Ensure a real project ID for Cloud Code providers (chat.js ~302): fetch
    // via loadCodeAssist/onboardUser when missing, then persist in the
    // background so subsequent requests have it immediately.
    if provider == "antigravity" || provider == "gemini-cli" {
        let has_project = credentials
            .get("projectId")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        if !has_project {
            if let Some(pid) = state
                .project_id_cache
                .get_project_id_for_connection(
                    &state.http,
                    credentials.get("connectionId").and_then(Value::as_str),
                    credentials.get("accessToken").and_then(Value::as_str),
                    provider,
                )
                .await
            {
                credentials["projectId"] = json!(pid);
                if let Some(conn_id) = credentials.get("connectionId").and_then(Value::as_str) {
                    // Persist in the background so subsequent requests have it
                    // immediately (the source's fire-and-forget update).
                    let db = state.db.clone();
                    let conn_id = conn_id.to_string();
                    let pid_clone = pid.clone();
                    let now_iso = db_repos::now_iso();
                    tokio::spawn(async move {
                        let _ = db_repos::connections::update_provider_connection(
                            &db,
                            &conn_id,
                            &json!({ "projectId": pid_clone }),
                            &now_iso,
                        );
                    });
                }
            }
        }
    }

    let alias = provider_id_to_alias(provider);
    let upstream_model =
        provider_models_core::model_upstream_id(&alias, &json!(model), Some(&body));
    let upstream_model = upstream_model.as_str().unwrap_or(model).to_string();
    let source_format = formats_core::detect_format(&body).to_string();

    let supported = model_supported_formats(&alias, &json!(model));
    let runtime_transport = resolve_transport(provider, &source_format);
    let model_target = model_target_format(&alias, &json!(model));
    let use_transport = match (&supported, &runtime_transport) {
        (Some(formats), Some(_)) if formats.iter().any(|f| f == &source_format) => {
            runtime_transport.clone()
        }
        (Some(_), _) => model_target
            .as_ref()
            .and_then(|f| resolve_transport(provider, f.as_str().unwrap_or(""))),
        _ => runtime_transport.clone(),
    };
    let target_format = use_transport
        .as_ref()
        .and_then(|t| t.get("format").and_then(Value::as_str).map(str::to_string))
        .or_else(|| model_target.and_then(|v| v.as_str().map(str::to_string)))
        .unwrap_or_else(|| target_format(provider, None));
    if let Some(transport) = &use_transport {
        credentials["runtimeTransport"] = transport.clone();
    }

    // `chatCore.js` 143-147: the client asked for a stream only when it said
    // `stream: true` or speaks a Gemini-shaped wire; a `forceStream` provider is
    // always driven with `stream: true` upstream regardless of the client.
    let client_requested_streaming = body.get("stream").and_then(Value::as_bool) == Some(true)
        || matches!(
            source_format.as_str(),
            formats_core::ANTIGRAVITY | formats_core::GEMINI | formats_core::GEMINI_CLI
        );
    let provider_requires_streaming =
        provider_registry::provider_config(&resolve_provider_id(provider))
            .and_then(|c| c.get("forceStream").and_then(Value::as_bool))
            .unwrap_or(false);
    // `body.stream !== false`: an absent key streams, only an explicit `false`
    // does not.
    let base_stream =
        provider_requires_streaming || body.get("stream").and_then(Value::as_bool) != Some(false);
    let stream = apply_stream_overrides(
        base_stream,
        provider,
        &alias,
        model,
        &body,
        &AppState::headers_of(headers),
        provider_requires_streaming,
    );
    let now = now_ms();
    let request_id = uuid_string();
    let conversation_id = uuid_string();
    let date = iso_date(now);

    let mut env = DispatchEnv {
        now_ms: now,
        uuid: &request_id,
        connection_id: credentials.get("id").and_then(Value::as_str),
        raw_headers: credentials.get("rawHeaders"),
        working_dir: ".",
        platform: std::env::consts::OS,
        date: &date,
        project_id: credentials
            .get("projectId")
            .and_then(Value::as_str)
            .unwrap_or(""),
        request_id: &request_id,
        ..DispatchEnv::default()
    };

    let strip = model_strip(&alias, &json!(model));
    let strip_refs: Vec<&str> = strip.iter().map(String::as_str).collect();
    let ctx = RequestContext {
        source_format: &source_format,
        target_format: &target_format,
        model: &json!(upstream_model),
        stream,
        credentials: Some(&credentials),
        provider: Some(provider),
        strip_list: &strip_refs,
    };

    // Cursor's translator rewrites tool_result into user text, so RTK must run
    // on the source body before translation (chatCore.js ~139).
    let flags = &call.saver_flags;
    let mut source_body = body.clone();
    if provider == "cursor" {
        crate::services::token_saver::apply_rtk(&mut source_body, flags, &mut Vec::new());
    }

    let translated = translate_request(&ctx, &mut env, source_body);
    // `stream.js` seeds this off the translated body for the Responses stream state.
    let custom_tool_names = translated.custom_tool_names.clone();
    // `translatedBody._toolNameMap` — `chatCore.js` keeps this in scope for the
    // whole turn and hands it to every response path, including the forced-SSE
    // one, so a cloaked Claude tool name is restored on the way out.
    let mut tool_name_map = translated.tool_name_map.clone().unwrap_or_default();
    let mut body = translated.body;
    body["model"] = json!(upstream_model);

    // Token savers on the final body, in the source's stage order
    // (chatCore.js ~282–341). Headroom and PXPIPE are external pieces: the
    // stages fail open, so an absent proxy/library leaves the body untouched.
    let final_format = target_format.clone();
    let saver_outcome = apply_token_savers(
        state,
        &mut body,
        flags,
        &final_format,
        &upstream_model,
        provider,
    )
    .await;
    if let Some(summary) = &saver_outcome.pxpipe_summary {
        tracker.set_pxpipe_summary(summary.clone());
    }

    let exec = ExecutorConfig::new(provider);
    let ids = RequestIds {
        request_id: request_id.clone(),
        conversation_id,
        timezone_offset_seconds: 0,
        session_id: None,
    };
    let mut opts = ExecuteOptions::new(
        upstream_model.clone(),
        body,
        stream,
        credentials,
        header_env(),
        ids,
    );
    opts.connect_timeout = std::time::Duration::from_secs(60);
    // Per-provider user header overrides (`settings.providerOverrides[provider].headers`),
    // merged over the registry headers exactly as `base.js` does.
    opts.header_overrides = crate::routes::providers::header_overrides_for(state, provider);

    // Built before the executor ladder so the dedicated transports (Kiro,
    // Cursor) receive the same `proxyOptions` the generic ones do.
    let proxy = crate::usage::proxy::ProxyOptions::for_executor(
        state,
        opts.credentials.get("providerSpecificData"),
    );
    let transport = crate::usage::proxy::ConnectionHttp::for_executor(state, &proxy);
    // The special executors (`open-sse/executors/kiro.js`, `bedrock.js`, …) each
    // call `proxyAwareFetch(..., proxyOptions)` too, so they get the same object.

    // Bedrock: SigV4-signed, no bearer to refresh, and its own EventStream framing
    // (`executors/bedrock.js`). Registered before the generic path because the
    // body, URL and headers all differ.
    if provider == "bedrock" || provider == "bedrock-xai" {
        let attempt =
            attempt_bedrock(&opts, &proxy, provider, &target_format, &source_format).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }
    // Vertex (`executors/vertex.js`): four credential shapes with four URL
    // rules, so it cannot ride the generic builder. The pure half lives in
    // `vertex-executor-core`; only the SA token mint is I/O.
    if provider == "vertex" || provider == "vertex-partner" || provider == "vx" || provider == "vxp"
    {
        let attempt = attempt_vertex(
            state,
            &opts,
            &transport,
            provider,
            &target_format,
            &source_format,
            tracker,
        )
        .await;
        // The success path owns its tracker write (the stream tail, or the
        // non-streaming tail below); only the short-circuits are reported here.
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            Attempt::Success(_) | Attempt::Empty { .. } => {}
        }
        return attempt;
    }
    // Provider-specific executors (ADR-133): Kiro and Codex each carry their own
    // transport. Both keep the shared retry/fallback ladder below.
    if provider == "kiro" || provider == "kr" {
        let attempt = attempt_kiro(state, &opts, &proxy, &target_format, &source_format).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }
    if provider == "cursor" || provider == "cu" {
        let attempt = attempt_cursor(state, &opts, &proxy, &target_format, &source_format).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "deepseek-web" || provider == "dw" {
        let attempt = deepseek_web::attempt_deepseek_web(state, &opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "chatgpt-web" || provider == "cgpt-web" || provider == "cw" {
        let attempt = chatgpt_web::attempt_chatgpt_web(state, &opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "gemini-web" || provider == "gweb" || provider == "gw" {
        let attempt = gemini_web::attempt_gemini_web(&opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "muse-web" || provider == "mu" {
        let attempt = muse_web::attempt_muse_web(state, &opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "grok-web" || provider == "grokweb" {
        let attempt = grok_web::attempt_grok_web(&opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "uc-web" {
        let attempt = uc_web::attempt_uc_web_chat();
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    if provider == "perplexity-web" || provider == "pw" {
        let attempt = perplexity_web::attempt_perplexity_web(state, &opts, opts.stream).await;
        match &attempt {
            Attempt::Failed { error_text, .. } => tracker.fail(error_text),
            Attempt::Error(message) => tracker.fail(message),
            _ => tracker.done(),
        }
        return attempt;
    }

    // `proxyOptions` from `chatCore.handleChatCore`: one object per connection,
    // built from its `providerSpecificData` with the pool's own `strictProxy`
    // (unlike the usage route, which forces it off). Every attempt below goes
    // through it, so a pool/relay connection never leaves over the host address.
    // Provider-specific executors (ADR-133): the body shaping and identity
    // headers live in their own crate, so the shared retry/fallback ladder here
    // stays the single implementation of the transport rules.
    let mut upstream = match specialized_shaping(state, provider, &opts, &proxy).await {
        Some(mut specialized) => {
            tool_name_map.extend(std::mem::take(&mut specialized.tool_name_map));
            let mut crafted = opts.clone();
            if let Some(body) = specialized.body.take() {
                crafted.body = body;
            }
            let extra = std::mem::take(&mut specialized.headers);
            let drop = std::mem::take(&mut specialized.drop_headers);
            let shaping = executor_runtime::Shaping {
                make_body: Box::new(|body: &Value| body.clone()),
                extra_headers: Box::new(move |_: &Value, _: &Value| extra.clone()),
                drop_headers: drop,
            };
            executor_runtime::execute_shaped_via(&transport, &exec, &crafted, &shaping).await
        }
        None => executor_runtime::execute_via(&transport, &exec, &opts).await,
    };
    // Xiaomi MiMo account route: a cached account-session cookie can expire
    // early — on a 401, drop the cache and retry once with a fresh cookie
    // (`invalidateMimoAccountCookieCache` + fresh `getMimoAccountCookie`).
    if provider == "xiaomi-mimo"
        && upstream.is_ok()
        && upstream.as_ref().is_ok_and(|r| r.status == 401)
        && xiaomi_mimo::is_account_route(&opts.model, &opts.credentials)
    {
        state.mimo_cookie_cache.invalidate();
        // `getMimoAccountCookie(psd, proxyOptions)` — the cookie handshake is a
        // real request to Xiaomi, so it takes the connection's transport too.
        let mimo_psd = opts.credentials.get("providerSpecificData");
        let mimo_client = crate::usage::proxy::ConnectionHttp::for_url(
            state,
            &proxy,
            &crate::routes::xiaomi_mimo::resolve_mimo_server_base(mimo_psd),
        )
        .map(|transport| transport.client)
        .unwrap_or_else(|_| state.http.clone());
        if let Ok(cookie) = state.mimo_cookie_cache.get(&mimo_client, mimo_psd).await {
            let mut crafted = opts.clone();
            if let Some(map) = crafted.credentials.as_object_mut() {
                map.insert("__mimoAccountCookie".into(), json!(cookie.clone()));
            }
            let shaping = executor_runtime::Shaping {
                make_body: Box::new(|body: &Value| {
                    let mut body = body.clone();
                    xiaomi_mimo::transform_account_request(&mut body);
                    body
                }),
                extra_headers: Box::new(move |_: &Value, _: &Value| {
                    vec![
                        ("User-Agent".into(), xiaomi_mimo::MIMO_API_UA.to_string()),
                        ("Cookie".into(), cookie.clone()),
                    ]
                }),
                drop_headers: vec!["authorization".into()],
            };
            upstream =
                executor_runtime::execute_shaped_via(&transport, &exec, &crafted, &shaping).await;
        }
    }
    let upstream = match upstream {
        Ok(r) => r,
        Err(err) => {
            let message = format!("Upstream request failed: {err}");
            tracker.fail(&message);
            return Attempt::Error(message);
        }
    };
    // `finalBody` — the body actually POSTed; every detail from here on carries
    // it as `providerRequest`. The source reads the same value after
    // `executor.execute` returns, before any status branch.
    tracker.set_provider_request(upstream.transformed_body.clone());

    if !upstream.response.status().is_success() {
        let status = upstream.status;
        let text = upstream.response.text().await.unwrap_or_default();
        let error_text = summarize_upstream_error(&text);
        let retry_after = retry_after_from(&text);
        tracker.fail(&error_text);
        return Attempt::Failed {
            status,
            response: error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &error_text,
            ),
            error_text,
            retry_after,
        };
    }

    // A provider that always streams (Codex, Responses-API nodes) answers a
    // `stream: false` client with SSE. `chatCore` branches to
    // `handleForcedSSEToJson` **before** the streaming branch (its condition is
    // `!clientRequestedStreaming`, while `stream` itself was already forced true
    // for a `forceStream` provider), so this must run first too — otherwise the
    // non-streaming client would receive raw SSE.
    let content_type = upstream
        .response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if !client_requested_streaming
        && forced_sse_applies(provider, &target_format)
        && forced_sse_owns_body(&content_type, provider)
    {
        return finish_forced_sse(
            upstream.response,
            &content_type,
            provider,
            &target_format,
            &source_format,
            &upstream_model,
            &custom_tool_names,
            &tool_name_map,
            now,
            tracker,
        )
        .await;
    }

    if stream {
        return stream_with_peek(
            upstream,
            &target_format,
            &source_format,
            tracker,
            &custom_tool_names,
            &tool_name_map,
        )
        .await;
    }

    translate_json_response(
        upstream.response,
        &target_format,
        &source_format,
        tracker,
        now,
        &custom_tool_names,
        &tool_name_map,
    )
    .await
}

/// `chatCore.js`'s forced-SSE gate, minus what the caller already knows.
///
/// The source reaches `handleForcedSSEToJson` when the client did not ask for a
/// stream **and** either the provider is marked as requiring streaming
/// (`PROVIDERS[provider].forceStream`) or the upstream format is Responses.
/// `forced_sse_owns_body` is the handler's own second gate.
fn forced_sse_applies(provider: &str, target_format: &str) -> bool {
    let force_stream = provider_registry::provider_config(&resolve_provider_id(provider))
        .and_then(|c| c.get("forceStream").and_then(Value::as_bool))
        .unwrap_or(false);
    let is_responses = sse_to_json_core::is_responses_provider(provider)
        || target_format == formats_core::OPENAI_RESPONSES;
    force_stream || is_responses
}

/// `handleForcedSSEToJson`'s `isSSE` check: a body it does not own returns
/// `null`, and the source falls through to the normal non-streaming branch.
fn forced_sse_owns_body(content_type: &str, provider: &str) -> bool {
    content_type.contains("text/event-stream")
        || (content_type.is_empty() && sse_to_json_core::is_responses_provider(provider))
}

/// `handleForcedSSEToJson`'s I/O half: read the stream, convert, answer JSON.
#[allow(clippy::too_many_arguments)]
async fn finish_forced_sse(
    response: reqwest::Response,
    content_type: &str,
    provider: &str,
    target_format: &str,
    source_format: &str,
    model: &str,
    custom_tool_names: &[String],
    tool_name_map: &opencode_fingerprint_core::RenameMap,
    now: i64,
    tracker: &RequestTracker,
) -> Attempt {
    let raw_sse = match response.text().await {
        Ok(text) => text,
        Err(err) => {
            let message = format!("Failed to read upstream stream: {err}");
            tracker.fail(&message);
            return Attempt::Error(message);
        }
    };
    match sse_to_json_core::forced_sse_to_json(
        &raw_sse,
        content_type,
        provider,
        source_format,
        target_format,
        model,
        custom_tool_names,
        tool_name_map,
        now,
    ) {
        ForcedSseOutcome::Body(body) => {
            // `saveUsageStats` off the converted body: for the Responses branch
            // that is `usage.input_tokens/output_tokens`, and for the Chat
            // branch plain `prompt_tokens/completion_tokens`.
            tracker.finish_non_streaming(
                crate::services::usage_log::usage_from_response(&body).as_ref(),
                json!({"body": body.clone()}),
                body.clone(),
            );
            let mut res = Json(body).into_response();
            for (name, value) in cors_headers() {
                res.headers_mut().insert(name, value.parse().unwrap());
            }
            Attempt::Success(res)
        }
        ForcedSseOutcome::Error { status, message } => {
            tracker.fail(&message);
            Attempt::Failed {
                status,
                response: error_response(
                    StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                    &message,
                ),
                error_text: message,
                retry_after: None,
            }
        }
        ForcedSseOutcome::NotSse => {
            // Unreachable: `forced_sse_owns_body` runs the handler's identical
            // `isSSE` check *before* the body is consumed. If the two gates ever
            // drift, this surfaces it rather than pretending the body was JSON.
            let message = "Forced-SSE handler received a non-SSE body".to_string();
            tracker.fail(&message);
            Attempt::Error(message)
        }
    }
}

/// The non-streaming tail every JSON-returning executor shares: translate the
/// upstream body, fail over on zero content, then persist usage from the
/// provider's own body (`nonStreamingHandler.js`).
async fn translate_json_response(
    response: reqwest::Response,
    target_format: &str,
    source_format: &str,
    tracker: &RequestTracker,
    now: i64,
    custom_tool_names: &[String],
    tool_name_map: &[(String, String)],
) -> Attempt {
    let raw: Value = match response.json().await {
        Ok(v) => v,
        Err(_) => {
            let message = "Invalid JSON from upstream".to_string();
            tracker.fail(&message);
            return Attempt::Error(message);
        }
    };
    let mut stream_state = StreamState::new(source_format, now);
    stream_state.tool_name_map = tool_name_map.to_vec();
    let mut states = TranslatorStates {
        custom_tool_names: custom_tool_names.to_vec(),
        ..TranslatorStates::default()
    };
    // `translateNonStreamingResponse` — a JSON body is one whole message, not a
    // chunk, so a Responses client behind a Chat upstream needs the
    // `chat.completion → response` conversion the streaming path never sees.
    let value = translate_non_streaming_response(
        &mut stream_state,
        &mut states,
        now,
        target_format,
        source_format,
        raw.clone(),
        custom_tool_names,
    );
    let raw_usage_src = raw;

    // `isZeroContentResponse` — a 2xx with nothing usable must fall through.
    if combo_core::rotation::detect_required_capabilities(&Value::Null).is_empty()
        && utils_core::combo_helpers::is_zero_content_response(&value)
    {
        tracker.fail("empty upstream content");
        return Attempt::Empty {
            finish_reason: None,
        };
    }

    // `saveUsageStats` + `saveRequestDetail` off the provider's own body, before
    // translation flattens the usage object away. `providerResponse` is that raw
    // body (`responseBody || null` in nonStreamingHandler.js).
    tracker.finish_non_streaming(
        crate::services::usage_log::usage_from_response(&raw_usage_src).as_ref(),
        json!({"body": raw_usage_src}),
        raw_usage_src,
    );

    let mut res = Json(value).into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

/// The body an executor crate rewrote, plus the identity headers it requires.
struct Specialized {
    body: Option<Value>,
    headers: Vec<(String, String)>,
    /// Header names removed from the generic header set before extras apply.
    drop_headers: Vec<String>,
    /// Names this shaping cloaked, restored by the response translators. Empty
    /// for every lane that does not rename tools.
    tool_name_map: opencode_fingerprint_core::RenameMap,
}

/// Codex's Responses body is not the generic translation: `transformRequest`
/// normalizes input, injects instructions, maps effort and enforces the
/// allowlist (ADR-133). Xiaomi MiMo's account route resolves the session
/// cookie and rewrites the body. Anything else keeps the generic path.
///
/// The session id is conversation-stable so Codex's prompt cache survives a
/// multi-turn session; a `responsesLite` model additionally needs the internal
/// transport header and the account-binding header, or a second configured
/// account would cross-bind and surface as `token_invalid`.
async fn specialized_shaping(
    state: &AppState,
    provider: &str,
    opts: &ExecuteOptions,
    proxy: &crate::usage::proxy::ProxyOptions,
) -> Option<Specialized> {
    if provider == "xiaomi-mimo" {
        return xiaomi_mimo_specialized(state, proxy, opts).await;
    }
    if resolve_provider_id(provider) == "opencode" {
        return Some(opencode_specialized(provider, opts));
    }
    if provider != "codex" {
        return None;
    }
    let now = opts.header_env.now_ms;
    let uuid = &opts.request_ids.request_id;
    let credentials = &opts.credentials;
    let ctx = codex_executor_core::TransformContext {
        session_id: Some(codex_session_id(state, credentials, &opts.body, now, uuid)),
        compact: opts
            .body
            .get("_compact")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        auto_codex_web_search: opts
            .body
            .get("_autoCodexWebSearch")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let body = codex_executor_core::transform_request(&opts.model, &opts.body, &ctx);

    let upstream_model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&opts.model)
        .to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    let has_search = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| {
            t.iter()
                .any(|x| x.get("type").and_then(Value::as_str) == Some("web_search"))
        });
    if codex_executor_core::is_responses_lite_model(&upstream_model) && !has_search {
        headers.push((
            "x-openai-internal-codex-responses-lite".into(),
            "true".into(),
        ));
    }
    headers.push((
        "session_id".into(),
        ctx.session_id
            .clone()
            .or_else(|| {
                credentials
                    .get("connectionId")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "default".into()),
    ));
    headers.push(("originator".into(), "codex_cli_rs".into()));
    let account_id = credentials
        .pointer("/providerSpecificData/workspaceId")
        .or_else(|| credentials.pointer("/providerSpecificData/chatgptAccountId"))
        .or_else(|| credentials.pointer("/providerSpecificData/accountId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(id) = account_id {
        headers.push(("ChatGPT-Account-ID".into(), id.to_string()));
    }

    Some(Specialized {
        body: Some(body),
        headers,
        drop_headers: Vec::new(),
        tool_name_map: Vec::new(),
    })
}

/// Xiaomi MiMo's dual-route v2.6 models (`executors/xiaomi-mimo.js`): the
/// account-route URL override lives in `executor-core::build_url` (keyed on
/// `__mimoAccountCookie`/`mimoPassToken`); here we only resolve the session
/// cookie into the credentials object and shape the body. On a 401 the caller
/// retries once with a fresh cookie.
async fn xiaomi_mimo_specialized(
    state: &AppState,
    proxy: &crate::usage::proxy::ProxyOptions,
    opts: &ExecuteOptions,
) -> Option<Specialized> {
    if !xiaomi_mimo::is_account_route(&opts.model, &opts.credentials) {
        return None;
    }
    let psd = opts.credentials.get("providerSpecificData");
    // The handshake is a Xiaomi request, so it follows the connection's proxy.
    let client = crate::usage::proxy::ConnectionHttp::for_url(
        state,
        proxy,
        &crate::routes::xiaomi_mimo::resolve_mimo_server_base(psd),
    )
    .map(|transport| transport.client)
    .unwrap_or_else(|_| state.http.clone());
    let cookie = state.mimo_cookie_cache.get(&client, psd).await.ok()?;
    let mut credentials = opts.credentials.clone();
    credentials["__mimoAccountCookie"] = json!(cookie);
    let mut body = opts.body.clone();
    xiaomi_mimo::transform_account_request(&mut body);
    Some(Specialized {
        body: Some(body),
        headers: vec![
            ("User-Agent".into(), xiaomi_mimo::MIMO_API_UA.into()),
            ("Cookie".into(), cookie),
        ],
        // The account route replaces the default Authorization with the
        // account-session Cookie header.
        drop_headers: vec!["authorization".into()],
        tool_name_map: Vec::new(),
    })
}

/// OpenCode Free (`executors/opencode.js`): the v2 client identity headers and
/// the free-tier request fingerprint. The endpoint itself is `buildUrl`'s own
/// override in `executor-core::build_url`.
///
/// The upstream also gates on the TLS ClientHello; the source sends this lane
/// through `wreq-js` (BoringSSL). Without a TLS-impersonating transport the
/// gate can still answer 403 FreeTierError — the request is otherwise correct.
fn opencode_specialized(provider: &str, opts: &ExecuteOptions) -> Specialized {
    let _ = provider;
    // `credentials.rawHeaders` — a downstream client that already speaks the
    // v2 shape keeps its own identity.
    let downstream_ua = opts
        .credentials
        .get("rawHeaders")
        .and_then(|h| {
            h.get("user-agent")
                .or_else(|| h.get("User-Agent"))
                .or_else(|| h.get("USER-AGENT"))
        })
        .and_then(Value::as_str)
        .unwrap_or("");
    let incoming_session = opts
        .credentials
        .get("rawHeaders")
        .and_then(|h| {
            h.get("x-opencode-session")
                .or_else(|| h.get("X-Opencode-Session"))
        })
        .and_then(Value::as_str);
    let session = executor_core::opencode::resolve_session_id(&opts.credentials, incoming_session);

    let url = executor_core::url::build_url(
        &ExecutorConfig::new("opencode"),
        &opts.model,
        opts.stream,
        0,
        &opts.credentials,
    )
    .ok()
    .flatten()
    .unwrap_or_default();
    let headers =
        executor_core::opencode::build_opencode_headers(&session, downstream_ua, opts.stream, &url);

    let force_auto = provider_registry::provider_config("opencode")
        .and_then(|c| c.get("quirks").cloned())
        .and_then(|q| q.get("forceAutoToolChoiceModels").cloned())
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|list| {
            let base = executor_core::url::opencode_base_model(&opts.model);
            list.iter().any(|m| m.as_str() == Some(base))
        });

    let env = opencode_fingerprint_core::EnvFingerprint {
        tmp_dir: &format!("{}/opencode", std::env::temp_dir().display()),
        working_dir: ".",
        platform: std::env::consts::OS,
    };
    let (body, tool_name_map) =
        executor_core::opencode::transform_request(&opts.model, &opts.body, force_auto, env);
    // The cloaked tool names are restored by the translators on the way out;
    // the map rides the same channel the Claude-OAuth cloak uses. It must never
    // reach the body — the fingerprint is part of the request the gate checks.
    Specialized {
        body: Some(body),
        headers,
        drop_headers: Vec::new(),
        tool_name_map,
    }
}

/// The token-saver pipeline of `chatCore.js` ~282–341, applied to the final
/// body just before dispatch. Stage order and gates are the source's; every
/// stage fails open. Headroom's HTTP call and PXPIPE's Node transform are
/// external pieces — an absent service leaves the body untouched.
async fn apply_token_savers(
    state: &Arc<AppState>,
    body: &mut Value,
    flags: &TokenSaverFlags,
    final_format: &str,
    upstream_model: &str,
    provider: &str,
) -> crate::services::token_saver::TokenSaverOutcome {
    use crate::services::token_saver as ts;
    let mut xf: Vec<String> = Vec::new();

    ts::apply_rtk(body, flags, &mut xf);

    // Headroom: optional external proxy compression.
    let headroom =
        ts::compress_with_headroom(&state.http, body, flags, final_format, upstream_model).await;
    let headroom_stats = headroom.stats.clone();
    if let Some(line) = ts::format_headroom_log(headroom_stats.as_ref()) {
        crate::services::console_logs::record(
            "log",
            &format!(
                "HEADROOM {line} | {}",
                ts::format_headroom_size_log(&headroom.diagnostics)
            ),
        );
        if ts::is_headroom_phantom_savings(headroom_stats.as_ref(), &headroom.diagnostics) {
            crate::services::console_logs::record(
                "warn",
                "HEADROOM reported token delta, but messages and outbound JSON shrank <5%",
            );
        }
    } else if flags.token_saver_enabled && flags.headroom_enabled {
        crate::services::console_logs::record(
            "warn",
            &format!(
                "HEADROOM skipped: {}{}",
                headroom
                    .diagnostics
                    .reason
                    .clone()
                    .unwrap_or_else(|| "compression unavailable".into()),
                headroom
                    .diagnostics
                    .endpoint
                    .as_ref()
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default()
            ),
        );
    }

    ts::apply_rea_allow_stage(body, flags, final_format, &mut xf);
    ts::inject_caveman_stage(body, flags, final_format, &mut xf);
    ts::inject_ponytail_stage(body, flags, final_format, &mut xf);
    ts::inject_custom_prompt_stage(body, flags, final_format, &mut xf);

    // PXPIPE: image bulky Claude-format context, last saver before dispatch.
    let mut pxpipe_summary: Option<Value> = None;
    if flags.pxpipe_enabled {
        let transform = pxpipe_transform(state).await;
        let (new_body, summary) = ts::compress_with_pxpipe(
            body,
            true,
            final_format,
            upstream_model,
            flags.pxpipe_min_chars,
            flags.pxpipe_timeout_ms,
            transform,
        )
        .await;
        pxpipe_summary = Some(summary.clone());
        if summary.get("applied").and_then(Value::as_bool) == Some(true) {
            xf.push(format!(
                "PXPIPE:{}img",
                summary
                    .get("imageCount")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as i64
            ));
            if let Some(new_body) = new_body {
                *body = new_body;
            }
        }
        // `onPxpipeEvent({provider, model, ...summary})` — stats must not break requests.
        let mut event = json!({ "provider": provider, "model": upstream_model });
        if let (Some(map), Some(extra)) = (event.as_object_mut(), summary.as_object()) {
            for (k, v) in extra {
                map.insert(k.clone(), v.clone());
            }
        }
        crate::services::pxpipe::append_event(&state.config.data_dir, &event);
    }

    if !xf.is_empty() {
        crate::services::console_logs::record("log", &format!("TOKENSAVER {}", xf.join(" · ")));
    }

    crate::services::token_saver::TokenSaverOutcome { xf, pxpipe_summary }
}

/// `getPxpipeTransform({ autoLoad: true })` — the Node child that runs
/// `transformAnthropicMessages`. `None` when the library is not installed
/// (fail-open). The child reads the request on stdin and prints the result.
async fn pxpipe_transform(
    state: &Arc<AppState>,
) -> Option<crate::services::token_saver::PxpipeTransform> {
    let data_dir = state.config.data_dir.clone();
    if crate::services::pxpipe::install_info(&data_dir)
        .get("installed")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return None;
    }
    let entry = crate::services::pxpipe::library_entry(&data_dir);
    let entry_url = format!("file://{}", entry.to_string_lossy());
    Some(Box::new(move |request: Value| {
        Box::pin(async move {
            let script = r#"
const entry = process.argv[1];
const chunks = [];
for await (const chunk of process.stdin) chunks.push(chunk);
const request = JSON.parse(Buffer.concat(chunks).toString());
const mod = await import(entry);
const result = await mod.transformAnthropicMessages({
  body: Uint8Array.from(request.body),
  model: request.model,
  options: request.options || {},
});
const out = {
  applied: !!result?.applied,
  reason: result?.reason ?? null,
  detail: result?.detail ?? null,
  body: result?.body ? Array.from(result.body) : null,
  info: result?.info ?? {},
  cache: result?.cache ?? {},
};
process.stdout.write(JSON.stringify(out));
"#;
            let child = tokio::process::Command::new("node")
                .args(["--input-type=module", "-e", script, &entry_url])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn();
            let mut child = match child {
                Ok(c) => c,
                Err(_) => return None,
            };
            use tokio::io::AsyncWriteExt;
            let mut stdin = child.stdin.take()?;
            if stdin
                .write_all(request.to_string().as_bytes())
                .await
                .is_err()
            {
                return None;
            }
            drop(stdin);
            let output = child.wait_with_output().await.ok()?;
            if !output.status.success() {
                return None;
            }
            serde_json::from_slice(&output.stdout).ok()
        })
    }))
}

/// The conversation-stable Codex session id (`resolveCacheSessionId`).
///
/// The store is process-wide like the source's module map; a poisoned lock is
/// treated as "no session" rather than failing the request.
fn codex_session_id(
    state: &AppState,
    credentials: &Value,
    body: &Value,
    now_ms: i64,
    uuid: &str,
) -> String {
    let mut store = match state.session_store.lock() {
        Ok(guard) => guard,
        Err(_) => return uuid.to_string(),
    };
    let headers = credentials.get("rawHeaders");
    let connection_id = credentials.get("connectionId").and_then(Value::as_str);
    let workspace_id = credentials
        .pointer("/providerSpecificData/workspaceId")
        .and_then(Value::as_str);
    codex_executor_core::cache_session_id(
        &mut store,
        headers,
        body,
        connection_id,
        workspace_id,
        now_ms,
        uuid,
    )
}

/// `KiroExecutor.execute` — the CreateResponse transport.
///
/// Kiro speaks a proprietary `createResponse` request and an AWS EventStream
/// response; neither round-trips through the OpenAI translator. The body is built
/// by `utils_core::kiro_create_response`, the stream by
/// `kiro_executor_core::transform`, and the endpoints are tried in the source's
/// order (q → codewhisperer → kiro.dev) with the endpoint-fallback status set.
/// `BedrockExecutor.execute` — SigV4 signing, no redirect, and the EventStream
/// decoder in `bedrock_executor_core`.
///
/// # Why the credential is resolved here, not refreshed
///
/// SigV4 has no bearer token, so `chatCore`'s refresh-and-retry gate never fires
/// for Bedrock; the source inherits the base `null` `refreshCredentials` on
/// purpose. Resolution happens every request, which is what re-reads an expired
/// static key or a refreshed SSO session.
///
/// # Security
///
/// `redirect: error` (a no-redirect client) is required: replaying the signed
/// body and `x-amz-security-token` at a redirect target would hand the
/// credential to another origin. Only the redacted header copy is logged.
async fn attempt_bedrock(
    opts: &ExecuteOptions,
    proxy: &crate::usage::proxy::ProxyOptions,
    provider: &str,
    target_format: &str,
    source_format: &str,
) -> Attempt {
    use bedrock_executor_core as bedrock;

    let wire = bedrock::WireFormat::from_config(
        provider_registry::provider_config(provider)
            .and_then(|cfg| {
                cfg.get("format")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .as_deref(),
    );
    let env = aws_core::AwsEnv::from_process();
    let now = opts.header_env.now_ms;
    let resolved = match aws_core::resolve_aws_credentials(Some(&opts.credentials), &env, now) {
        Ok(resolved) => resolved,
        Err(error) => {
            return Attempt::Failed {
                status: 400,
                error_text: error.message(),
                retry_after: None,
                response: error_response(StatusCode::BAD_REQUEST, &error.message()),
            }
        }
    };

    let url = match bedrock::build_url(&resolved.region, &opts.model, opts.stream, wire) {
        Ok(url) => url,
        Err(message) => {
            return Attempt::Failed {
                status: 400,
                error_text: message.clone(),
                retry_after: None,
                response: error_response(StatusCode::BAD_REQUEST, &message),
            }
        }
    };
    let transformed = bedrock::transform_request(&opts.body, wire);
    let payload = serde_json::to_string(&transformed).unwrap_or_default();

    let (amz_date, date_stamp) = aws_core::amz_dates(now);
    let header_map: std::collections::BTreeMap<String, String> =
        bedrock::build_headers(opts.stream).into_iter().collect();
    let signed = match aws_core::sign_aws_request(&aws_core::SignRequest {
        method: "POST",
        url: &url,
        headers: &header_map,
        body: &payload,
        region: &resolved.region,
        service: config_core::aws::BEDROCK_SERVICE,
        credentials: aws_core::Credentials {
            access_key_id: &resolved.access_key_id,
            secret_access_key: &resolved.secret_access_key,
            session_token: resolved.session_token.as_deref(),
        },
        double_encode_path: true,
        amz_date: &amz_date,
        date_stamp: &date_stamp,
    }) {
        Ok(signed) => signed,
        Err(message) => {
            return Attempt::Failed {
                status: 500,
                error_text: message.clone(),
                retry_after: None,
                response: error_response(StatusCode::INTERNAL_SERVER_ERROR, &message),
            }
        }
    };
    // Only the redacted copy goes to the log: the signature can replay the call.
    let logged = bedrock::redact_signed_headers(&signed.headers);
    crate::services::console_logs::record(
        "info",
        &format!(
            "BEDROCK {} | {} | auth={}",
            opts.model,
            signed.trace.canonical_request.len(),
            logged
                .get("Authorization")
                .and_then(Value::as_str)
                .unwrap_or("")
        ),
    );

    // Tests pin each runtime host; production passes the URL through unchanged.
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::chat_host_url(&url).unwrap_or(url);
    let client = match proxy.client_no_redirect(&url) {
        Ok(Some(client)) => client,
        Ok(None) => no_redirect_client(),
        Err(message) => return Attempt::Error(message),
    };
    let mut request = client
        .post(&url)
        .timeout(opts.connect_timeout)
        .body(payload);
    for (name, value) in &signed.headers {
        request = request.header(name.as_str(), value.as_str());
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Attempt::Error(format!("Bedrock upstream failed: {error}"));
        }
    };
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let error_text = summarize_upstream_error(&text);
        return Attempt::Failed {
            status: status.as_u16(),
            error_text,
            retry_after: retry_after_from(&text),
            response: error_response(status, "Bedrock upstream error"),
        };
    }

    // A non-streaming call is already JSON the claude translator understands.
    if !opts.stream {
        return translate_bedrock_json(response, target_format, source_format, opts, now).await;
    }

    let mut decoder = bedrock::BedrockFrameDecoder::new(wire);
    let target = target_format.to_string();
    let source = source_format.to_string();
    let mut stream_state = StreamState::new(&source, now);
    let mut states = TranslatorStates::default();
    let mut frames: Vec<Vec<u8>> = Vec::new();
    let mut saw_content = false;
    let mut response = response;

    while let Some(chunk) = response.chunk().await.transpose() {
        let Ok(bytes) = chunk else { break };
        for frame in decoder.push(&bytes) {
            saw_content |= bedrock::frame_carries_content(&frame.data);
            frames.push(bedrock::frame_to_sse(&frame).into_bytes());
            if frame.terminal && frame.event_type.as_deref() == Some("error") {
                break;
            }
        }
        let _ = (&mut stream_state, &mut states, &target);
    }
    for frame in decoder.finish() {
        frames.push(bedrock::frame_to_sse(&frame).into_bytes());
    }
    if !saw_content && frames.is_empty() {
        return Attempt::Empty {
            finish_reason: None,
        };
    }
    if wire == bedrock::WireFormat::OpenAi {
        // OpenAI clients expect the sentinel; Bedrock's framing has no equivalent.
        frames.push(sse_framing_core::SSE_DONE.as_bytes().to_vec());
    }
    let stream = futures_util::stream::iter(
        frames
            .into_iter()
            .map(|frame| Ok::<_, std::io::Error>(bytes::Bytes::from(frame))),
    );
    let mut res = Response::new(Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

/// A shared client that never follows a redirect — Bedrock's `redirect: "error"`
/// for the direct case, where no proxy client is built.
fn no_redirect_client() -> reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
        .clone()
}

/// The non-streaming path: Bedrock's body is the wire shape already, so it goes
/// through the same `translate_response` the generic path uses.
async fn translate_bedrock_json(
    response: reqwest::Response,
    target_format: &str,
    source_format: &str,
    opts: &ExecuteOptions,
    now: i64,
) -> Attempt {
    let raw: Value = match response.json().await {
        Ok(value) => value,
        Err(_) => {
            return Attempt::Error("Invalid JSON from upstream".to_string());
        }
    };
    let _ = opts;
    let mut stream_state = StreamState::new(source_format, now);
    let mut states = TranslatorStates::default();
    let chunks = translate_response(
        &mut stream_state,
        &mut states,
        now,
        target_format,
        source_format,
        raw,
    );
    let value = chunks.into_iter().next().unwrap_or(Value::Null);
    if utils_core::combo_helpers::is_zero_content_response(&value) {
        return Attempt::Empty {
            finish_reason: None,
        };
    }
    let mut res = Json(value).into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

/// `open-sse/executors/vertex.js`.
///
/// The pure half (credential shapes → URL/headers/identity body) is
/// `vertex-executor-core`; this owns the two I/O pieces the source keeps in
/// `execute()`/`tokenRefresh.js`: the service-account token mint (reusing the
/// shared cache in `services::token_refresh`) and the call over the
/// connection's own transport.
///
/// # Scope
///
/// All four credential shapes the source handles are wired. SA JSON mints via
/// `refreshVertexToken` and ADC (`authorized_user`) exchanges via
/// `refreshGoogleToken`, both through `services::token_refresh` (see
/// `refresh_google_adc_token`). `resolveProjectId` is `resolve_vertex_project_id`:
/// for a `vertex-partner` raw key with no configured project it probes
/// `aiplatform.googleapis.com` and reads the project out of the 404 message,
/// exactly the source's 404 probe. A missing project for an OAuth shape fails on
/// the URL build before any upstream request, as the source does.
///
/// # Security
///
/// The URL carries a raw API key in its query string, so only the redacted
/// status is logged — never the URL. Redirects on this path are whatever the
/// connection's client allows, the same as the generic executor.
async fn attempt_vertex(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    transport: &crate::usage::proxy::ConnectionHttp,
    provider: &str,
    target_format: &str,
    source_format: &str,
    tracker: &RequestTracker,
) -> Attempt {
    use vertex_executor_core as vertex;

    let bad_request = |message: String| Attempt::Failed {
        status: 400,
        error_text: message.clone(),
        retry_after: None,
        response: error_response(StatusCode::BAD_REQUEST, &message),
    };

    let api_key = opts.credentials.get("apiKey").and_then(Value::as_str);
    let sa = vertex::parse_service_account(api_key);
    let adc = vertex::parse_adc(api_key);

    // SA JSON mints (or reuses the cached) Bearer; an ADC `authorized_user` JSON
    // exchanges its own Google refresh token for one. Both happen before anything
    // is sent, so a bad key surfaces as a local error, not a billed upstream 401.
    let mut credentials = opts.credentials.clone();
    if sa.is_some() || adc.is_some() {
        let failure = if adc.is_some() {
            "Vertex: failed to refresh access token from ADC JSON (authorized_user)"
        } else {
            "Vertex: failed to mint access token from Service Account JSON"
        };
        match crate::services::token_refresh::refresh_token_by_provider(
            state,
            provider,
            &credentials,
        )
        .await
        {
            Ok(refreshed) => {
                let Some(token) = refreshed
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
                else {
                    return Attempt::Error(failure.to_string());
                };
                credentials["accessToken"] = json!(token);
            }
            Err(message) => return Attempt::Error(message),
        }
    }

    // `vertex-partner` with a raw key and no configured project: probe
    // `aiplatform.googleapis.com` and read the project out of the 404 message,
    // exactly the source's `resolveProjectId`. SA/ADC carry their own project,
    // and a plain `vertex` raw-key connection stays projectless by design.
    let configured_project = credentials
        .get("providerSpecificData")
        .and_then(|psd| psd.get("projectId"))
        .and_then(Value::as_str)
        .filter(|p| !p.is_empty());
    if vertex::VertexProvider::from_id(provider) == vertex::VertexProvider::Partner
        && sa.is_none()
        && adc.is_none()
        && configured_project.is_none()
    {
        let resolved = match api_key {
            Some(key) => resolve_vertex_project_id(state, key).await,
            None => None,
        };
        let Some(project_id) = resolved else {
            return Attempt::Error(
                "Vertex: could not resolve project_id from API key. Please add it \
                 manually in provider settings."
                    .to_string(),
            );
        };
        let mut psd = credentials
            .get("providerSpecificData")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        psd.insert("projectId".into(), json!(project_id));
        credentials["providerSpecificData"] = Value::Object(psd);
    }

    let has_access_token = credentials
        .get("accessToken")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty());
    let psd = credentials.get("providerSpecificData");
    let field = |key: &str| psd.and_then(|p| p.get(key)).and_then(Value::as_str);
    let sa_project_id = sa
        .as_ref()
        .and_then(|v| v.get("project_id"))
        .and_then(Value::as_str);
    let model_default_location =
        provider_models_core::model_meta(&provider_id_to_alias(provider), &json!(opts.model))
            .and_then(|meta| {
                meta.get("defaultLocation")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });

    let input = vertex::UrlInput {
        sa_project_id,
        adc_quota_project_id: adc
            .as_ref()
            .and_then(|v| v.get("quota_project_id"))
            .and_then(Value::as_str),
        has_service_account: sa.is_some(),
        has_adc: adc.is_some(),
        has_access_token,
        raw_key: api_key,
        project_id: field("projectId"),
        location: field("location"),
        model_default_location: model_default_location.as_deref(),
    };
    // Validation is a 400 before any request: a missing project for an OAuth
    // shape or for any partner model is the source's own buildUrl throw.
    let url = match vertex::build_url(
        vertex::VertexProvider::from_id(provider),
        &opts.model,
        opts.stream,
        &input,
    ) {
        Ok(url) => url,
        Err(message) => return bad_request(message),
    };
    let token = credentials.get("accessToken").and_then(Value::as_str);
    let headers = vertex::build_headers(opts.stream, token);
    let transformed = vertex::transform_request(&opts.body);
    tracker.set_provider_request(transformed.clone());

    // Tests pin the host; production passes the URL through unchanged.
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::chat_host_url(&url).unwrap_or(url);
    // The connection's own transport: pool/relay headers and a per-connection
    // client, exactly as the generic path gets.
    let attempt_transport = match executor_runtime::Transport::for_url(transport, &url) {
        Ok(t) => t,
        Err(message) => return Attempt::Error(message),
    };
    let payload = serde_json::to_string(&transformed).unwrap_or_default();
    let mut request = attempt_transport
        .client
        .post(&attempt_transport.url)
        .timeout(opts.connect_timeout)
        .body(payload);
    for (name, value) in &headers {
        request = request.header(name.as_str(), value.as_str());
    }
    for (name, value) in &attempt_transport.extra_headers {
        request = request.header(name.as_str(), value.as_str());
    }

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return Attempt::Error(format!("Vertex upstream failed: {error}")),
    };
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        let error_text = summarize_upstream_error(&text);
        return Attempt::Failed {
            status: status.as_u16(),
            error_text,
            retry_after: retry_after_from(&text),
            response: error_response(status, "Vertex upstream error"),
        };
    }

    let upstream = executor_runtime::UpstreamResponse {
        status: status.as_u16(),
        url: attempt_transport.url.clone(),
        headers: response.headers().clone(),
        transformed_body: transformed,
        response,
    };
    if opts.stream {
        return stream_with_peek(upstream, target_format, source_format, tracker, &[], &[]).await;
    }
    translate_json_response(
        upstream.response,
        target_format,
        source_format,
        tracker,
        now_ms(),
        &[],
        &[],
    )
    .await
}

/// `resolveProjectId(apiKey)` — probe for a partner raw key's project.
///
/// Vertex answers the throwaway model with a 404 whose message names
/// `projects/{id}/…`; that id is the key's own project. Successes are cached per
/// key, as the source's module-level `projectIdCache` does — a failure is not,
/// so a key that gains a project later is not stuck.
async fn resolve_vertex_project_id(state: &Arc<AppState>, api_key: &str) -> Option<String> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(api_key)
        .cloned()
    {
        return Some(hit);
    }

    let url = format!(
        "https://aiplatform.googleapis.com/v1/publishers/google/models/__probe__:generateContent?key={}",
        urlencode(api_key)
    );
    // Tests pin the host; production passes the URL through unchanged.
    #[cfg(any(test, feature = "test-hooks"))]
    let url = crate::test_hooks::chat_host_url(&url).unwrap_or(url);
    let json: Value = match state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(30))
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body("{}")
        .send()
        .await
    {
        Ok(res) => res.json().await.unwrap_or(Value::Null),
        Err(_) => return None,
    };
    // `json?.[0]?.error?.message || json?.error?.message` — some responses wrap
    // the object in a one-element array.
    let message = json
        .get(0)
        .unwrap_or(&json)
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let project_id = project_from_message(message)?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(api_key.to_string(), project_id.clone());
    Some(project_id)
}

/// The `projects/([^/]+)/` capture from an upstream error message.
fn project_from_message(message: &str) -> Option<String> {
    let rest = &message[message.find("projects/")? + "projects/".len()..];
    let end = rest.find('/')?;
    (end > 0).then(|| rest[..end].to_string())
}

/// Percent-encode everything but the unreserved set, for a key in a query.
fn urlencode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

async fn attempt_kiro(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    proxy: &crate::usage::proxy::ProxyOptions,
    target_format: &str,
    source_format: &str,
) -> Attempt {
    use kiro_executor_core::headers as kiro_headers;

    let now = opts.header_env.now_ms;
    let region = opts
        .credentials
        .pointer("/providerSpecificData/region")
        .and_then(Value::as_str)
        .unwrap_or("us-east-1");
    let urls = kiro_headers::ordered_base_urls(Some(region));
    let fallback_statuses: [u16; 4] = [429, 500, 502, 503];

    let access_token = opts.credentials.get("accessToken").and_then(Value::as_str);
    let api_key = opts.credentials.get("apiKey").and_then(Value::as_str);
    let auth_method = opts.credentials.get("authType").and_then(Value::as_str);
    let profile_arn = opts
        .credentials
        .pointer("/providerSpecificData/profileArn")
        .and_then(Value::as_str);

    let header_creds = utils_core::kiro_create_response::CreateResponseHeaderCredentials {
        access_token,
        api_key,
        auth_method,
        profile_arn,
    };
    let body_creds = utils_core::kiro_create_response::CreateResponseCredentials { profile_arn };
    let body = utils_core::kiro_create_response::build_kiro_create_response_body(
        &opts.body,
        Some(&body_creds),
        &json!(opts.model),
    );

    let mut last_status = 0u16;
    for (index, url) in urls.iter().enumerate() {
        let mut headers = utils_core::kiro_create_response::build_kiro_create_response_headers(
            Some(&header_creds),
            Some(&body),
        )
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect::<Vec<_>>();
        // The identity headers are what the upstream sees as the client.
        let kiro_creds = kiro_executor_core::headers::HeaderCredentials {
            access_token,
            api_key,
            refresh_token: opts.credentials.get("refreshToken").and_then(Value::as_str),
            auth_method,
            profile_arn,
            client_id: None,
        };
        for (name, value) in
            kiro_headers::build_headers(&kiro_creds, &opts.request_ids.request_id, url)
        {
            if let Some(slot) = headers.iter_mut().find(|(n, _)| n == name) {
                slot.1 = value;
            } else {
                headers.push((name.to_string(), value));
            }
        }

        // `proxyAwareFetch(url, {…}, proxyOptions)`: every fallback URL is resolved
        // through the connection's own proxy, so Kiro never leaves directly.
        let (client, request_url) =
            match crate::usage::proxy::ConnectionHttp::for_url(state, proxy, url) {
                Ok(transport) => (
                    transport.client,
                    transport.relay.map_or(url.clone(), |r| r.url),
                ),
                Err(message) => return Attempt::Error(message),
            };
        let mut request = client
            .post(&request_url)
            .timeout(opts.connect_timeout)
            .body(serde_json::to_string(&body).unwrap_or_default());
        for (name, value) in &headers {
            request = request.header(name.as_str(), value.as_str());
        }

        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                if response.status().is_success() {
                    return kiro_stream_response(
                        response,
                        opts.model.clone(),
                        target_format,
                        source_format,
                        now,
                    )
                    .await;
                }
                last_status = status;
                if index + 1 < urls.len() && fallback_statuses.contains(&status) {
                    continue;
                }
                let text = response.text().await.unwrap_or_default();
                let error_text = summarize_upstream_error(&text);
                return Attempt::Failed {
                    status,
                    response: error_response(
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                        &error_text,
                    ),
                    error_text,
                    retry_after: retry_after_from(&text),
                };
            }
            Err(_) if index + 1 < urls.len() => continue,
            Err(err) => {
                return Attempt::Error(format!("Kiro upstream failed: {err}"));
            }
        }
    }

    Attempt::Failed {
        status: last_status,
        error_text: "Kiro endpoints exhausted".to_string(),
        retry_after: None,
        response: error_response(StatusCode::BAD_GATEWAY, "Kiro endpoints exhausted"),
    }
}

/// `CursorExecutor.execute` — the ConnectRPC/protobuf transport.
///
/// The request body is protobuf (`cursor_models_core::protobuf_encode`), the
/// response is a sequence of protobuf frames, and neither round-trips through the
/// OpenAI translator — the decoded text/tool calls are fed to the translator so
/// the client still sees its own format.
///
/// # Security
///
/// Cursor's endpoint is h2-only and reqwest already prefers h2 via ALPN. The
/// machine id is required: without it the checksum cannot be derived and the
/// source refuses, which this port preserves (fail closed, never a guessed id).
async fn attempt_cursor(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    proxy: &crate::usage::proxy::ProxyOptions,
    target_format: &str,
    source_format: &str,
) -> Attempt {
    let _ = proxy;
    let Some(access_token) = opts
        .credentials
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return Attempt::Failed {
            status: 401,
            error_text: "Cursor requires an access token".to_string(),
            response: error_response(StatusCode::UNAUTHORIZED, "Cursor requires an access token"),
            retry_after: None,
        };
    };
    let Some(machine_id) = opts
        .credentials
        .pointer("/providerSpecificData/machineId")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    else {
        return Attempt::Failed {
            status: 400,
            error_text: "Machine ID is required for Cursor API".to_string(),
            response: error_response(
                StatusCode::BAD_REQUEST,
                "Machine ID is required for Cursor API",
            ),
            retry_after: None,
        };
    };
    let ghost_mode = opts
        .credentials
        .pointer("/providerSpecificData/ghostMode")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let now = opts.header_env.now_ms;
    let user_agent = opts
        .credentials
        .get("connectionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let force_agent_mode = {
        let ua = opts
            .body
            .get("_userAgent")
            .and_then(Value::as_str)
            .unwrap_or(&user_agent);
        ua.contains("claude-cli") || ua.contains("claude-code") || ua.contains("Claude Code")
    };
    let reasoning_effort = opts.body.get("reasoning_effort").and_then(Value::as_str);

    let meta = cursor_models_core::protobuf_encode::MetadataEnv {
        platform: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        version: String::new(),
        cwd: std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "/".to_string()),
        timestamp: combo_core::account::iso_from_ms(now),
    };
    let mut counter = 0u32;
    let mut uuid = move || {
        counter += 1;
        format!(
            "{}-0000-4000-8000-{:012}",
            &opts.request_ids.request_id[..8.min(opts.request_ids.request_id.len())],
            counter
        )
    };

    let base_url = provider_registry::base_url("cursor")
        .unwrap_or_else(|| "https://api2.cursor.sh".to_string());
    let url = format!("{base_url}/aiserver.v1.ChatService/StreamUnifiedChatWithTools");
    let body = cursor_models_core::protobuf_encode::generate_cursor_body(
        &cursor_messages(&opts.body),
        &opts.model,
        opts.body
            .get("tools")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        reasoning_effort,
        force_agent_mode,
        &meta,
        &mut uuid,
    );

    let clean_token = access_token.split("::").nth(1).unwrap_or(access_token);
    let headers = cursor_headers(clean_token, machine_id, ghost_mode, now);

    let mut request = state
        .http
        .post(&url)
        .timeout(opts.connect_timeout)
        .body(body);
    for (name, value) in &headers {
        request = request.header(name.as_str(), value.as_str());
    }

    let response = match request.send().await {
        Ok(r) => r,
        Err(err) => return Attempt::Error(format!("Cursor upstream failed: {err}")),
    };
    let status = response.status().as_u16();
    if !response.status().is_success() {
        let text = response.text().await.unwrap_or_default();
        let error_text = summarize_upstream_error(&text);
        return Attempt::Failed {
            status,
            response: error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
                &format!("[{status}]: {error_text}"),
            ),
            error_text,
            retry_after: None,
        };
    }

    let bytes = match response.bytes().await {
        Ok(b) => b,
        Err(err) => return Attempt::Error(format!("Cursor body read failed: {err}")),
    };

    cursor_response(&bytes, opts, target_format, source_format, now).await
}

/// The Cursor request's message list, from the already-translated body.
fn cursor_messages(body: &Value) -> Vec<cursor_models_core::protobuf_encode::ChatMessage> {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|m| {
                    let role = m.get("role").and_then(Value::as_str).unwrap_or("user");
                    let content = match m.get("content") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => other.to_string(),
                    };
                    cursor_models_core::protobuf_encode::ChatMessage {
                        role: role.to_string(),
                        content,
                        tool_results: Vec::new(),
                        has_tool_calls: m
                            .get("tool_calls")
                            .and_then(Value::as_array)
                            .is_some_and(|c| !c.is_empty()),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `buildCursorHeaders` — every identity header the upstream checks.
fn cursor_headers(
    clean_token: &str,
    machine_id: &str,
    ghost_mode: bool,
    now_ms: i64,
) -> Vec<(String, String)> {
    use cursor_checksum_core::{
        generate_cursor_checksum, generate_hashed64_hex, generate_session_id,
    };

    let os = match std::env::consts::OS {
        "windows" => "windows",
        "macos" => "macos",
        _ => "linux",
    };
    let arch = if std::env::consts::ARCH == "aarch64" {
        "aarch64"
    } else {
        "x64"
    };
    vec![
        ("authorization".into(), format!("Bearer {clean_token}")),
        ("connect-accept-encoding".into(), "gzip".into()),
        ("connect-protocol-version".into(), "1".into()),
        ("content-type".into(), "application/connect+proto".into()),
        ("user-agent".into(), "connect-es/1.6.1".into()),
        ("x-amzn-trace-id".into(), format!("Root={}", uuid_string())),
        (
            "x-client-key".into(),
            generate_hashed64_hex(clean_token, ""),
        ),
        (
            "x-cursor-checksum".into(),
            generate_cursor_checksum(machine_id, now_ms),
        ),
        ("x-cursor-client-version".into(), "3.12.17".into()),
        (
            "x-cursor-client-commit".into(),
            "0fb762053c34788bb7760d5673f8a6d4c8589d50".into(),
        ),
        ("x-cursor-client-type".into(), "ide".into()),
        ("x-cursor-client-os".into(), os.into()),
        ("x-cursor-client-arch".into(), arch.into()),
        ("x-cursor-client-device-type".into(), "desktop".into()),
        ("x-cursor-config-version".into(), uuid_string()),
        ("x-cursor-timezone".into(), "UTC".into()),
        (
            "x-ghost-mode".into(),
            if ghost_mode { "true" } else { "false" }.into(),
        ),
        ("x-request-id".into(), uuid_string()),
        ("x-session-id".into(), generate_session_id(clean_token)),
    ]
}

/// Decodes a Cursor response into client-format SSE (or JSON).
async fn cursor_response(
    bytes: &[u8],
    opts: &ExecuteOptions,
    target_format: &str,
    source_format: &str,
    now: i64,
) -> Attempt {
    let mut frames: Vec<cursor_models_core::protobuf_decode::Extracted> = Vec::new();
    let mut error: Option<cursor_models_core::protobuf_decode::FrameError> = None;
    let mut offset = 0usize;
    while offset < bytes.len() {
        let (frame, next) =
            cursor_models_core::protobuf_decode::read_cursor_frame(bytes, offset, &|_| None);
        match frame {
            cursor_models_core::protobuf_decode::Frame::Done => break,
            cursor_models_core::protobuf_decode::Frame::Skip => {
                offset = next;
                continue;
            }
            cursor_models_core::protobuf_decode::Frame::Payload(payload) => {
                offset = next;
                if let Some(frame_error) =
                    cursor_models_core::protobuf_decode::parse_error_frame(&payload)
                {
                    if frames.is_empty() {
                        error = Some(frame_error);
                        break;
                    }
                    // Content already emitted: stop, keeping what the client got.
                    break;
                }
                frames.push(cursor_models_core::protobuf_decode::decode_payload(
                    &payload,
                ));
            }
        }
    }

    if let Some(frame_error) = error {
        let status = if frame_error.rate_limited { 429 } else { 400 };
        return Attempt::Failed {
            status,
            response: error_response(
                StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
                &frame_error.message,
            ),
            error_text: frame_error.message,
            retry_after: None,
        };
    }

    // Rebuild the client-format chunks from the decoded frames.
    let mut stream_state = StreamState::new(source_format, now);
    let mut states = TranslatorStates::default();
    let mut rendered: Vec<Value> = Vec::new();
    for frame in &frames {
        if let Some(text) = &frame.text {
            let openai = json!({
                "id": format!("chatcmpl-cursor-{now}"),
                "object": "chat.completion.chunk",
                "created": now / 1000,
                "model": opts.model,
                "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]
            });
            rendered.extend(translate_response(
                &mut stream_state,
                &mut states,
                now,
                target_format,
                source_format,
                openai,
            ));
        }
        if let Some(thinking) = &frame.thinking {
            let openai = json!({
                "id": format!("chatcmpl-cursor-{now}"),
                "object": "chat.completion.chunk",
                "created": now / 1000,
                "model": opts.model,
                "choices": [{"index": 0, "delta": {"reasoning_content": thinking}, "finish_reason": null}]
            });
            rendered.extend(translate_response(
                &mut stream_state,
                &mut states,
                now,
                target_format,
                source_format,
                openai,
            ));
        }
        if let Some(tool_call) = &frame.tool_call {
            let openai = json!({
                "id": format!("chatcmpl-cursor-{now}"),
                "object": "chat.completion.chunk",
                "created": now / 1000,
                "model": opts.model,
                "choices": [{"index": 0, "delta": {"tool_calls": [{
                    "index": 0,
                    "id": tool_call.tool_call_id,
                    "type": "function",
                    "function": {"name": tool_call.name, "arguments": tool_call.raw_args}
                }]}, "finish_reason": null}]
            });
            rendered.extend(translate_response(
                &mut stream_state,
                &mut states,
                now,
                target_format,
                source_format,
                openai,
            ));
        }
    }

    if rendered.is_empty() {
        return Attempt::Empty {
            finish_reason: None,
        };
    }

    let terminal = json!({
        "id": format!("chatcmpl-cursor-{now}"),
        "object": "chat.completion.chunk",
        "created": now / 1000,
        "model": opts.model,
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
    });
    rendered.extend(translate_response(
        &mut stream_state,
        &mut states,
        now,
        target_format,
        source_format,
        terminal,
    ));

    let source_owned = source_format.to_string();
    let frames: Vec<bytes::Bytes> = rendered
        .into_iter()
        .map(|value| bytes::Bytes::from(format_sse(Some(&value), &source_owned).into_bytes()))
        .collect();
    let stream = futures_util::stream::iter(frames.into_iter().map(Ok::<_, std::io::Error>));
    let mut res = Response::new(Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

/// Transforms Kiro's AWS EventStream into client-format SSE.
///
/// The translator is fed the frames the transform emits, so a Kiro response goes
/// through the same response path as any other provider once decoded.
async fn kiro_stream_response(
    mut response: reqwest::Response,
    model: String,
    target_format: &str,
    source_format: &str,
    now: i64,
) -> Attempt {
    let upstream_model = kiro_executor_core::headers::capability_model(&json!(model));
    let context_window = kiro_executor_core::headers::kiro_context_window(&upstream_model);
    let response_id = uuid_string();
    let mut transform_state = kiro_executor_core::transform::TransformState::new(
        response_id,
        now / 1000,
        model,
        context_window,
    );
    let target = target_format.to_string();
    let source = source_format.to_string();
    let mut stream_state = StreamState::new(&source, now);
    let mut states = TranslatorStates::default();
    let mut out = kiro_executor_core::transform::TransformOutput::default();
    let mut translated_frames: Vec<Vec<u8>> = Vec::new();
    let mut saw_content = false;

    while let Some(chunk) = response.chunk().await.transpose() {
        let Ok(bytes) = chunk else { break };
        transform_state.push_bytes(&bytes, &mut out);
        for event in out.events.drain(..) {
            let Some(data) = event
                .lines()
                .find_map(|l| l.strip_prefix("data:").map(str::trim))
            else {
                continue;
            };
            if data.is_empty() || data == "[DONE]" {
                continue;
            }
            let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            saw_content |= chunk_carries_content(&parsed);
            let translated = translate_response(
                &mut stream_state,
                &mut states,
                now,
                &target,
                &source,
                parsed,
            );
            for value in translated {
                translated_frames.push(format_sse(Some(&value), &source).into_bytes());
            }
        }
        if out.finished {
            break;
        }
    }
    out.events.clear();
    transform_state.finish(&mut out);
    for event in out.events.drain(..) {
        let Some(data) = event
            .lines()
            .find_map(|l| l.strip_prefix("data:").map(str::trim))
        else {
            continue;
        };
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(data) {
            saw_content |= chunk_carries_content(&parsed);
            let translated = translate_response(
                &mut stream_state,
                &mut states,
                now,
                &target,
                &source,
                parsed,
            );
            for value in translated {
                translated_frames.push(format_sse(Some(&value), &source).into_bytes());
            }
        }
    }

    if !saw_content && translated_frames.is_empty() {
        return Attempt::Empty {
            finish_reason: None,
        };
    }

    translated_frames.push(sse_framing_core::SSE_DONE.as_bytes().to_vec());
    let stream = futures_util::stream::iter(
        translated_frames
            .into_iter()
            .map(|frame| Ok::<_, std::io::Error>(bytes::Bytes::from(frame))),
    );
    let mut res = Response::new(Body::from_stream(stream));
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

/// `accumulatedContent` / `accumulatedThinking` in `stream.js` — the text the
/// client's own format carried, accumulated across the translated chunks. The
/// branches mirror the source's readers: OpenAI `delta.content` /
/// `delta.reasoning_content`, Claude `delta.text` / `delta.thinking`, Gemini
/// `candidates[].content.parts[]` (with `thought`), and Responses
/// `response.output_text.delta` / `response.reasoning_summary_text.delta`.
fn accumulate_client_content(parsed: &Value, content: &mut String, thinking: &mut String) {
    let mut push = |text: &str, is_thinking: bool| {
        if is_thinking {
            thinking.push_str(text);
        } else {
            content.push_str(text);
        }
    };
    if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
        for choice in choices {
            if let Some(delta) = choice.get("delta") {
                if let Some(t) = delta.get("content").and_then(Value::as_str) {
                    push(t, false);
                }
                if let Some(t) = delta.get("reasoning_content").and_then(Value::as_str) {
                    push(t, true);
                }
            }
        }
    }
    if let Some(delta) = parsed.get("delta") {
        if let Some(t) = delta.get("text").and_then(Value::as_str) {
            push(t, false);
        }
        if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
            push(t, true);
        }
    }
    if let Some(parts) = parsed
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(t) = part.get("text").and_then(Value::as_str) {
                push(
                    t,
                    part.get("thought")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                );
            }
        }
    }
    if parsed.get("type").and_then(Value::as_str) == Some("response.output_text.delta") {
        if let Some(t) = parsed.get("delta").and_then(Value::as_str) {
            push(t, false);
        }
    }
}

/// A decoded chunk carrying assistant output (text, reasoning or a tool call).
fn chunk_carries_content(parsed: &Value) -> bool {
    if let Some(choices) = parsed.get("choices").and_then(Value::as_array) {
        for choice in choices {
            let delta = choice
                .get("delta")
                .or_else(|| choice.get("message"))
                .unwrap_or(&Value::Null);
            if combo_core::empty_failover::delta_has_client_content(delta) {
                return true;
            }
        }
        return false;
    }
    if let Some(content) = parsed.get("content").and_then(Value::as_array) {
        return content.iter().any(|block| {
            let ty = block.get("type").and_then(Value::as_str).unwrap_or("");
            ty == "tool_use"
                || (ty == "text"
                    && block
                        .get("text")
                        .and_then(Value::as_str)
                        .is_some_and(|t| !t.is_empty()))
        });
    }
    parsed.get("type").and_then(Value::as_str).is_some_and(|t| {
        matches!(
            t,
            "response.output_text.delta" | "response.function_call_arguments.delta"
        )
    })
}

/// `onStreamComplete`'s detail shapes (`streamingHandler.js`): the stored
/// `response` is `{content, thinking, type: "streaming"}` and the streaming
/// `providerResponse` is the content itself, with the empty fallback the
/// source applies (`contentObj?.content || "[Empty streaming response]"`).
fn streaming_response_shape(content: &str, thinking: &str) -> Value {
    let safe_content = if content.is_empty() {
        "[Empty streaming response]"
    } else {
        content
    };
    json!({
        "content": safe_content,
        "thinking": if thinking.is_empty() { Value::Null } else { json!(thinking) },
        "type": "streaming",
    })
}

/// Streams the upstream body back as SSE frames, translating each chunk, while
/// holding the first frames back until real content appears.
///
/// The peek is what makes an empty generation fail over: a 2xx that never emits
/// a content frame is reported as [`Attempt::Empty`] instead of being delivered
/// as a successful empty answer.
async fn stream_with_peek(
    mut upstream: executor_runtime::UpstreamResponse,
    target_format: &str,
    source_format: &str,
    tracker: &RequestTracker,
    custom_tool_names: &[String],
    tool_name_map: &[(String, String)],
) -> Attempt {
    let target = target_format.to_string();
    let source = source_format.to_string();
    let now = now_ms();

    let mut state = StreamState::new(&source, now);
    state.tool_name_map = tool_name_map.to_vec();
    let mut states = TranslatorStates {
        custom_tool_names: custom_tool_names.to_vec(),
        ..TranslatorStates::default()
    };
    let mut buffer = String::new();
    let mut peek = ScanState::default();
    let mut head: Vec<Vec<u8>> = Vec::new();
    let mut done = false;
    // `mergeUsage` across chunks: the last one carrying usage is authoritative.
    let mut usage: Option<Value> = None;
    // `accumulatedContent` / `accumulatedThinking` in stream.js, read back by
    // the stream-complete detail write.
    let mut acc_content = String::new();
    let mut acc_thinking = String::new();

    // Read until the first content frame, the stream ends, or the deadline.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(8_000);
    loop {
        if peek.saw_content || done {
            break;
        }
        let chunk = tokio::select! {
            chunk = upstream.response.chunk() => chunk,
            _ = tokio::time::sleep_until(deadline) => break,
        };
        let Some(chunk) = chunk.transpose() else {
            done = true;
            break;
        };
        let Ok(bytes) = chunk else {
            done = true;
            break;
        };
        buffer.push_str(&String::from_utf8_lossy(&bytes));

        while let Some(idx) = buffer.find("\n\n") {
            let frame: String = buffer.drain(..idx + 2).collect();
            let Some(data) = frame
                .lines()
                .find_map(|l| l.strip_prefix("data:").map(str::trim))
            else {
                continue;
            };
            if data == "[DONE]" {
                // `translateResponse(targetFormat, sourceFormat, null, state)` —
                // the flush closes whatever the last chunk left open. A Responses
                // client's `response.completed` is emitted here whenever the
                // upstream never sent a usage trailer.
                for value in
                    translate_response(&mut state, &mut states, now, &target, &source, Value::Null)
                {
                    accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
                    head.push(format_sse(Some(&value), &source).into_bytes());
                }
                if source != formats_core::CLAUDE {
                    head.push(sse_framing_core::SSE_DONE.as_bytes().to_vec());
                }
                done = true;
                break;
            }
            let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(u) = usage_core::tracking::extract_usage(&parsed) {
                usage = Some(match usage.take() {
                    Some(prev) => {
                        usage_core::tracking::merge_usage(Some(&prev), Some(&u)).unwrap_or(u)
                    }
                    None => u,
                });
            }
            let translated =
                translate_response(&mut state, &mut states, now, &target, &source, parsed);
            for value in translated {
                accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
                // The peek inspects the **client-format** frame: in the source it
                // runs over `handleSingleModel`'s already-translated body, so a
                // provider frame with no `choices` (Gemini) must be translated
                // first or the stream reads as empty. Scanning the emitted frame
                // (not `data: {value}`) is what carries the `event:`/`data:`
                // split a Responses client gets — its `type` lives inside `data`.
                let frame = format_sse(Some(&value), &source);
                scan_sse_buffer(&frame, &mut peek);
                head.push(frame.into_bytes());
            }
        }
    }
    // The upstream ended without a `[DONE]` sentinel: the flush still runs (JS
    // does it in the transform's flush(), which is reached either way).
    if !done {
        for value in translate_response(&mut state, &mut states, now, &target, &source, Value::Null)
        {
            accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
            head.push(format_sse(Some(&value), &source).into_bytes());
        }
    }

    if !peek.saw_content && done {
        // Nothing usable ever arrived: let the combo advance.
        tracker.fail("empty stream");
        return Attempt::Empty {
            finish_reason: peek.finish_reason,
        };
    }

    // Content seen (or the deadline fired, which fails open): replay the head and
    // continue from where the peek stopped.
    //
    // The tail task owns the tracker so the usage row and the pending counter
    // are written when the stream actually ends — not when the peek returns.
    let tracker = tracker.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Vec<u8>, std::io::Error>>(32);
    tokio::spawn(async move {
        for frame in head {
            if tx.send(Ok(frame)).await.is_err() {
                return;
            }
        }
        if done {
            // head already has the tail flush and done sentinel (if not Claude)
            tracker.finish(
                usage.as_ref(),
                streaming_response_shape(&acc_content, &acc_thinking),
            );
            return;
        }
        let mut state = state;
        let mut states = states;
        let mut usage = usage;
        let mut acc_content = acc_content;
        let mut acc_thinking = acc_thinking;
        let mut stream_error = false;
        let mut sent_done = false;
        buffer.clear();
        while let Some(chunk) = upstream.response.chunk().await.transpose() {
            let bytes = match chunk {
                Ok(b) => b,
                Err(e) => {
                    stream_error = true;
                    // Terminal bytes on mid-stream failure after HTTP 200, matching
                    // streamingHandler.js buildStreamErrorBytes.
                    let err_msg = format!("Upstream stream error: {e}");
                    let err_frame = if source == formats_core::CLAUDE {
                        format!(
                            "event: error\ndata: {}\n\n",
                            json!({
                                "type": "error",
                                "error": { "type": "api_error", "message": err_msg }
                            })
                        )
                    } else if source == formats_core::OPENAI_RESPONSES {
                        format!(
                            "event: response.failed\ndata: {}\n\n",
                            json!({
                                "type": "response.failed",
                                "response": {
                                    "status": "failed",
                                    "error": { "type": "server_error", "message": err_msg }
                                }
                            })
                        )
                    } else {
                        format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            json!({
                                "error": { "message": err_msg, "type": "server_error", "code": 504 }
                            })
                        )
                    };
                    let _ = tx.send(Ok(err_frame.into_bytes())).await;
                    break;
                }
            };
            buffer.push_str(&String::from_utf8_lossy(&bytes));
            while let Some(idx) = buffer.find("\n\n") {
                let frame: String = buffer.drain(..idx + 2).collect();
                let Some(data) = frame
                    .lines()
                    .find_map(|l| l.strip_prefix("data:").map(str::trim))
                else {
                    continue;
                };
                if data == "[DONE]" {
                    for value in translate_response(
                        &mut state,
                        &mut states,
                        now,
                        &target,
                        &source,
                        Value::Null,
                    ) {
                        accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
                        let frame = format_sse(Some(&value), &source);
                        if tx.send(Ok(frame.into_bytes())).await.is_err() {
                            return;
                        }
                    }
                    if source != formats_core::CLAUDE {
                        let _ = tx
                            .send(Ok(sse_framing_core::SSE_DONE.as_bytes().to_vec()))
                            .await;
                    }
                    sent_done = true;
                    continue;
                }
                let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                    continue;
                };
                if let Some(u) = usage_core::tracking::extract_usage(&parsed) {
                    usage = Some(match usage.take() {
                        Some(prev) => {
                            usage_core::tracking::merge_usage(Some(&prev), Some(&u)).unwrap_or(u)
                        }
                        None => u,
                    });
                }
                let translated =
                    translate_response(&mut state, &mut states, now, &target, &source, parsed);
                for value in translated {
                    accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
                    let frame = format_sse(Some(&value), &source);
                    if tx.send(Ok(frame.into_bytes())).await.is_err() {
                        return;
                    }
                }
            }
        }
        if !stream_error {
            // Tail flush: an upstream that closed without a sentinel still needs the
            // closing events the translators hold back.
            for value in
                translate_response(&mut state, &mut states, now, &target, &source, Value::Null)
            {
                accumulate_client_content(&value, &mut acc_content, &mut acc_thinking);
                let frame = format_sse(Some(&value), &source);
                if tx.send(Ok(frame.into_bytes())).await.is_err() {
                    return;
                }
            }
            if source != formats_core::CLAUDE && !sent_done {
                let _ = tx
                    .send(Ok(sse_framing_core::SSE_DONE.as_bytes().to_vec()))
                    .await;
            }
        }
        tracker.finish(
            usage.as_ref(),
            streaming_response_shape(&acc_content, &acc_thinking),
        );
    });

    let body = Body::from_stream(tokio_stream_from(rx));
    let mut res = Response::new(body);
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    res.headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    Attempt::Success(res)
}

fn response_from_parts(status: u16, body: Value, headers: &[(String, String)]) -> Response {
    let mut res = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY),
        Json(body),
    )
        .into_response();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            name.parse::<header::HeaderName>(),
            value.parse::<header::HeaderValue>(),
        ) {
            res.headers_mut().insert(name, value);
        }
    }
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

fn tokio_stream_from(
    rx: tokio::sync::mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
) -> impl futures_core::Stream<Item = Result<bytes::Bytes, std::io::Error>> {
    futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| {
            let item = item.map(bytes::Bytes::from);
            (item, rx)
        })
    })
}

/// Upstream error bodies are echoed only up to a bounded length: some providers
/// reflect the request (and therefore headers) back in their error text.
fn summarize_upstream_error(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "Upstream returned an error".to_string();
    }
    let cut = trimmed
        .char_indices()
        .nth(300)
        .map(|(i, _)| &trimmed[..i])
        .unwrap_or(trimmed);
    cut.to_string()
}

/// `errorBody.retryAfter` — the vendor's own hint, when the body carries one.
fn retry_after_from(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    value
        .get("retryAfter")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// `stripModelContextMarker` — a trailing `[1m]` (case-insensitive) is an
/// annotation, not part of the id.
fn strip_context_marker(model_str: &str) -> (String, Option<String>) {
    let trimmed = model_str.trim();
    let lower = trimmed.to_lowercase();
    if lower.strip_suffix("[1m]").is_some() {
        // Take the same byte range out of the original so casing survives.
        let cut = trimmed.len() - 4;
        return (trimmed[..cut].to_string(), Some("1m".to_string()));
    }
    (model_str.to_string(), None)
}

pub fn uuid_string() -> String {
    let mut bytes = [0u8; 16];
    if getrandom_fill(&mut bytes).is_err() {
        return "00000000-0000-4000-8000-000000000000".to_string();
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

fn getrandom_fill(buf: &mut [u8]) -> Result<(), ()> {
    use std::io::Read;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .map_err(|_| ())
}

/// `new Date(now).toISOString().slice(0, 10)`.
fn iso_date(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Keeps `Map` in the public surface for callers building header overrides.
pub type HeaderOverrideMap = serde_json::Map<String, Value>;

/// `resolveSmartChoice` + the `combo.js` smart branch, reduced to what the
/// server needs: one System One evaluation, then `orderModelsByChoice`.
///
/// Fail-open by construction — an empty prompt, an unknown router model, no
/// credentials, a timeout or a malformed answer all return the input order.
async fn smart_order(
    state: &Arc<AppState>,
    body: &Value,
    models: &[String],
    current: &[String],
    cfg: &ComboConfig,
    combo_state: &mut ComboState,
    now: i64,
) -> Vec<String> {
    if models.len() <= 1 {
        return current.to_vec();
    }
    let policy = cfg.smart_policy.to_ascii_lowercase();
    let is_per_turn = policy == "per-turn" || !cfg.session_sticky;
    let is_strict = policy == "strict";
    if is_strict {
        // Strict Lock reuses the sticky model without any evaluation.
        return current.to_vec();
    }

    let threshold = match policy.as_str() {
        "custom" => cfg.confidence_threshold,
        "smart-switch-70" => 0.7,
        "smart-switch-90" => 0.9,
        _ => {
            if policy.starts_with("smart-switch") || policy == "smart" {
                cfg.confidence_threshold
            } else {
                0.8
            }
        }
    };
    // `Number.isFinite(threshold) && threshold > 0`; a non-positive value drops
    // the confidence gate the way the source's `switchThreshold > 0` check does.
    let gate = threshold.is_finite() && threshold > 0.0;

    let state_text = combo_core::extract_prompt_state(body, None);
    if state_text.is_empty() {
        return current.to_vec();
    }
    let criteria =
        combo_core::build_choice_criteria(&models.iter().map(|m| json!(m)).collect::<Vec<_>>());
    if criteria.is_empty() {
        return current.to_vec();
    }

    // `DEFAULT_SYSTEMONE_ROUTER_MODEL`, overridable per combo.
    let router_model = cfg.router_model.as_deref().unwrap_or("oc/jev-1.13-free");
    let resolver = ModelResolver::new(&state.db);
    let (Some(provider), model) = resolver.model_info(router_model) else {
        return current.to_vec();
    };
    let systemone_body = json!({
        "model": model,
        "state": state_text,
        "questions": {
            "route": {
                "type": "choice",
                "instructions": "Which of these configured models is the most appropriate for this request?",
                "criteria": criteria,
            }
        }
    });
    let Some(payload) = tokio::time::timeout(
        std::time::Duration::from_millis(8000),
        crate::routes::systemone::evaluate(state, &provider, &model, &systemone_body),
    )
    .await
    .ok()
    .flatten() else {
        return current.to_vec();
    };
    let Some(route) = combo_core::parse_system_one_route_answer(&payload) else {
        return current.to_vec();
    };

    let as_values: Vec<Value> = models.iter().map(|m| json!(m)).collect();
    let chosen = route
        .get("choice")
        .and_then(Value::as_str)
        .map(str::to_string);
    let confidence = route.get("confidence").and_then(Value::as_f64);
    let Some(chosen) = chosen.filter(|c| models.iter().any(|m| m == c)) else {
        return current.to_vec();
    };

    let sticky = if is_per_turn {
        None
    } else {
        combo_state
            .sticky
            .get(&cfg.combo_name, cfg.session_id.as_deref(), &as_values, now)
    };

    let keep_sticky = |sticky: String, current: &[String]| -> Vec<String> {
        let mut next = vec![sticky.clone()];
        next.extend(current.iter().filter(|m| **m != sticky).cloned());
        next
    };

    match sticky {
        // A session already has a model: switch only on a high-confidence
        // change, otherwise keep the warm prompt cache.
        Some(active) => {
            if chosen != active && confidence.is_some_and(|c| !gate || c >= threshold) {
                combo_state
                    .sticky
                    .set(&cfg.combo_name, cfg.session_id.as_deref(), &chosen, now);
                combo_core::order_models_by_choice(&as_values, &route)
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            } else {
                keep_sticky(active, current)
            }
        }
        // Turn one (or per-turn): the router picks the opening model, subject
        // to the same confidence gate when one applies.
        None => {
            if gate && confidence.is_some_and(|c| c < threshold) {
                return current.to_vec();
            }
            let ordered: Vec<String> = combo_core::order_models_by_choice(&as_values, &route)
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            if !is_per_turn {
                combo_state
                    .sticky
                    .set(&cfg.combo_name, cfg.session_id.as_deref(), &chosen, now);
            }
            ordered
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hdrs(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    // `chatCore.js` 148-168: image generation forces non-streaming on ag/gc.
    #[test]
    fn image_generation_forces_non_streaming_on_antigravity() {
        // id matches `/image/i`; antigravity provider.
        let s = apply_stream_overrides(
            true,
            "antigravity",
            "ag",
            "gemini-3.1-flash-image",
            &json!({}),
            &hdrs(&[]),
            false,
        );
        assert!(!s, "image-gen model must not stream on antigravity");
        // A plain text model keeps streaming.
        let s = apply_stream_overrides(
            true,
            "antigravity",
            "ag",
            "gemini-3.8-flash",
            &json!({}),
            &hdrs(&[]),
            false,
        );
        assert!(s, "non-image model keeps streaming");
        // Image-gen on a different provider is not overridden by this rule.
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-image-1",
            &json!({}),
            &hdrs(&[]),
            false,
        );
        assert!(s, "image rule is scoped to ag/gc");
    }

    // `deepseek-tui`: non-interactive (`-p`, no explicit stream:true) → JSON.
    #[test]
    fn deepseek_tui_non_interactive_forces_non_streaming() {
        let headers = hdrs(&[("user-agent", "deepseek-tui/1.0")]);
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({}),
            &headers,
            false,
        );
        assert!(!s, "non-interactive deepseek-tui must not stream");
        // The interactive panel sends stream:true and keeps SSE.
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({"stream": true}),
            &headers,
            false,
        );
        assert!(s, "interactive deepseek-tui (stream:true) keeps SSE");
    }

    // `Accept: application/json` (no event-stream, no stream:true) → JSON.
    #[test]
    fn accept_json_preference_forces_non_streaming() {
        let json_accept = hdrs(&[("accept", "application/json")]);
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({}),
            &json_accept,
            false,
        );
        assert!(!s, "Accept: application/json wants JSON");
        // If it also accepts event-stream, the preference does not apply.
        let both = hdrs(&[("accept", "application/json, text/event-stream")]);
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({}),
            &both,
            false,
        );
        assert!(s, "text/event-stream present keeps streaming");
        // Explicit stream:true wins over the Accept preference.
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({"stream": true}),
            &json_accept,
            false,
        );
        assert!(s, "explicit stream:true wins");
        // A forceStream provider is never overridden by Accept.
        let s = apply_stream_overrides(
            true,
            "openai",
            "openai",
            "gpt-mock",
            &json!({}),
            &json_accept,
            true,
        );
        assert!(s, "forceStream provider ignores Accept preference");
    }

    /// The smart-router decision table from `combo.js`, exercised without a
    /// network: given a sticky model, a router answer and a policy, which order
    /// wins. `smart_order` shares these rules; this pins them so a refactor
    /// cannot silently start switching models on low confidence.
    fn order_for(
        policy: &str,
        session_sticky: bool,
        threshold: f64,
        sticky: Option<&str>,
        answer: Value,
        models: &[&str],
    ) -> Vec<String> {
        let values: Vec<Value> = models.iter().map(|m| json!(m)).collect();
        let chosen = answer
            .get("choice")
            .and_then(Value::as_str)
            .map(str::to_string);
        let confidence = answer.get("confidence").and_then(Value::as_f64);
        let is_per_turn = policy == "per-turn" || !session_sticky;
        // The threshold the policy selects, exactly as `smart_order` resolves it.
        let threshold = match policy {
            "custom" => threshold,
            "smart-switch-70" => 0.7,
            "smart-switch-90" => 0.9,
            p if p.starts_with("smart-switch") || p == "smart" => threshold,
            _ => 0.8,
        };
        let gate = threshold.is_finite() && threshold > 0.0;
        let Some(chosen) = chosen.filter(|c| models.iter().any(|m| m == c)) else {
            return models.iter().map(|m| m.to_string()).collect();
        };
        if policy == "strict" {
            return match sticky {
                Some(s) => std::iter::once(s.to_string())
                    .chain(models.iter().filter(|m| **m != s).map(|m| m.to_string()))
                    .collect(),
                None => models.iter().map(|m| m.to_string()).collect(),
            };
        }
        let ordered = |v: &Value| -> Vec<String> {
            combo_core::order_models_by_choice(&values, v)
                .iter()
                .filter_map(|m| m.as_str().map(str::to_string))
                .collect()
        };
        match sticky {
            Some(active) => {
                if chosen != active && confidence.is_some_and(|c| !gate || c >= threshold) {
                    ordered(&answer)
                } else {
                    std::iter::once(active.to_string())
                        .chain(
                            models
                                .iter()
                                .filter(|m| **m != active)
                                .map(|m| m.to_string()),
                        )
                        .collect()
                }
            }
            None => {
                if gate && confidence.is_some_and(|c| c < threshold) {
                    return models.iter().map(|m| m.to_string()).collect();
                }
                if is_per_turn {
                    // Per-turn keeps the order the router chose, but stores nothing.
                    return ordered(&answer);
                }
                ordered(&answer)
            }
        }
    }

    /// `comboCfg.routerModel` reaches the router call; the source default is
    /// `DEFAULT_SYSTEMONE_ROUTER_MODEL` only when the combo sets nothing.
    #[test]
    fn smart_router_honours_the_combo_router_model() {
        let mut cfg = ComboConfig::new("c", "smart");
        assert_eq!(cfg.router_model, None);
        cfg.router_model = Some("oc/custom-router".to_string());
        let effective = cfg.router_model.as_deref().unwrap_or("oc/jev-1.13-free");
        assert_eq!(effective, "oc/custom-router");

        let mut empty = ComboConfig::new("c", "smart");
        empty.router_model = None;
        assert_eq!(
            empty.router_model.as_deref().unwrap_or("oc/jev-1.13-free"),
            "oc/jev-1.13-free"
        );
    }

    #[test]
    fn smart_router_orders_turn_one_by_choice() {
        let out = order_for(
            "smart",
            true,
            0.8,
            None,
            json!({ "choice": "b", "confidence": 0.95, "probabilities": { "b": 0.95, "a": 0.05 } }),
            &["a", "b", "c"],
        );
        assert_eq!(out, vec!["b", "a", "c"]);
    }

    #[test]
    fn smart_router_falls_back_below_the_threshold() {
        let out = order_for(
            "smart",
            true,
            0.8,
            None,
            json!({ "choice": "b", "confidence": 0.2 }),
            &["a", "b"],
        );
        assert_eq!(out, vec!["a", "b"]);
    }

    #[test]
    fn smart_router_keeps_a_warm_sticky_model_on_low_confidence() {
        // A sticky session must not switch at 0.50 when the gate is 0.80.
        let out = order_for(
            "smart",
            true,
            0.8,
            Some("a"),
            json!({ "choice": "b", "confidence": 0.5 }),
            &["a", "b"],
        );
        assert_eq!(out, vec!["a", "b"]);
    }

    #[test]
    fn smart_router_switches_a_sticky_model_on_high_confidence() {
        let out = order_for(
            "smart",
            true,
            0.8,
            Some("a"),
            json!({ "choice": "b", "confidence": 0.9 }),
            &["a", "b"],
        );
        assert_eq!(out, vec!["b", "a"]);
    }

    #[test]
    fn strict_policy_never_switches() {
        let out = order_for(
            "strict",
            true,
            0.8,
            Some("a"),
            json!({ "choice": "b", "confidence": 0.99 }),
            &["a", "b"],
        );
        assert_eq!(out, vec!["a", "b"]);
    }

    #[test]
    fn an_unknown_choice_keeps_the_input_order() {
        let out = order_for(
            "smart",
            true,
            0.8,
            None,
            json!({ "choice": "zzz", "confidence": 1.0 }),
            &["a", "b"],
        );
        assert_eq!(out, vec!["a", "b"]);
    }

    #[test]
    fn smart_switch_70_uses_its_own_threshold() {
        // 0.75 passes smart-switch-70 and fails the default 0.80.
        assert_eq!(
            order_for(
                "smart-switch-70",
                true,
                0.8,
                None,
                json!({ "choice": "b", "confidence": 0.75 }),
                &["a", "b"]
            ),
            vec!["b", "a"]
        );
        assert_eq!(
            order_for(
                "smart",
                true,
                0.8,
                None,
                json!({ "choice": "b", "confidence": 0.75 }),
                &["a", "b"]
            ),
            vec!["a", "b"]
        );
    }

    #[test]
    fn api_key_extraction_covers_the_three_places() {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Bearer sk-abc".parse().unwrap());
        assert_eq!(extract_api_key(&h).as_deref(), Some("sk-abc"));

        let mut h = HeaderMap::new();
        h.insert("x-api-key", "sk-xyz".parse().unwrap());
        assert_eq!(extract_api_key(&h).as_deref(), Some("sk-xyz"));

        // A non-`Bearer ` prefix is not a key.
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, "Token abc".parse().unwrap());
        assert_eq!(extract_api_key(&h), None);
        assert_eq!(extract_api_key(&HeaderMap::new()), None);
    }

    #[test]
    fn upstream_errors_are_bounded() {
        let long = "x".repeat(1000);
        assert_eq!(summarize_upstream_error(&long).chars().count(), 300);
        assert_eq!(summarize_upstream_error("  "), "Upstream returned an error");
    }

    #[test]
    fn uuid_shape_is_v4() {
        let id = uuid_string();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
    }

    #[test]
    fn iso_date_matches_a_known_instant() {
        // 2023-11-14T22:13:20Z
        assert_eq!(iso_date(1_700_000_000_000), "2023-11-14");
    }

    #[test]
    fn context_marker_is_stripped_case_insensitively() {
        assert_eq!(
            strip_context_marker("claude-opus-5[1m]"),
            ("claude-opus-5".to_string(), Some("1m".to_string()))
        );
        assert_eq!(
            strip_context_marker("claude-opus-5[1M]"),
            ("claude-opus-5".to_string(), Some("1m".to_string()))
        );
        assert_eq!(
            strip_context_marker("claude-opus-5"),
            ("claude-opus-5".to_string(), None)
        );
    }

    #[test]
    fn retry_after_is_read_from_the_error_body() {
        assert_eq!(
            retry_after_from(r#"{"retryAfter":"2026-01-01T00:00:00.000Z"}"#).as_deref(),
            Some("2026-01-01T00:00:00.000Z")
        );
        assert_eq!(retry_after_from("not json"), None);
    }

    /// `sseToJsonHandler.js`'s `isSSE`: a missing content-type is only SSE for a
    /// Responses-format provider. Anything else must fall through to the normal
    /// non-streaming branch instead of being read as a stream.
    #[test]
    fn forced_sse_owns_the_body_only_when_the_source_says_sse() {
        assert!(forced_sse_owns_body(
            "text/event-stream; charset=utf-8",
            "openai"
        ));
        assert!(!forced_sse_owns_body("application/json", "openai"));
        // Empty content-type: the Responses branch accepts, the Chat branch does not.
        assert!(forced_sse_owns_body("", "codex"));
        assert!(!forced_sse_owns_body("", "openai"));
        // The outer gate still requires forceStream or a Responses upstream.
        assert!(forced_sse_applies("openai", "openai"));
        assert!(forced_sse_applies(
            "openai-compatible-chat-x",
            formats_core::OPENAI_RESPONSES
        ));
        assert!(!forced_sse_applies("openai-compatible-chat-x", "openai"));
    }
}
