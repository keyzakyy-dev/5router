//! `handleComboChat` / `handleFusionChat` — the combo loop, its request-scoped
//! vs account-scoped error split, and the fusion panel/judge flow (ADR-132).
//!
//! The pure helpers (capability detection, reordering, rotation, sticky sessions,
//! empty-stream scanning) live in `combo-core`; this module sequences them around
//! a single-model call and owns the response shapes.
//!
//! # Two failure questions, kept separate
//!
//! `checkFallbackError` answers "is the **credential** at fault?" (account
//! rotation). `requestScoped` answers "is the **request** what this member
//! rejected?" (combo rotation). A context overflow or a validation 400 means the
//! credential is healthy but this member cannot serve this request, so the combo
//! still advances — without cooling the account down, which would evict a healthy
//! connection from rotation.
//!
//! # Empty streams
//!
//! A 2xx is necessary but not sufficient. The stream is peeked for real content
//! before the candidate is committed; an empty generation advances to the next
//! member unless the finish reason is `content_filter` (a legitimate empty
//! answer) or this was the last candidate.
//!
//! # Security notes
//!
//! * Fusion forces panel calls non-streaming with `tools` stripped, and flattens
//!   tool turns to prose so a panel model cannot emit tool calls the judge would
//!   then act on.
//! * Source models are anonymized in the judge prompt: `[Source N]`, never a
//!   model id, so the judge weighs substance rather than brand.
//! * All three response builders keep the CORS headers the chat route advertises.

use std::sync::Arc;

use combo_core::rotation::ComboRotation;
use combo_core::sticky::StickyComboStore;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::state::AppState;

/// The outcome of one combo member's call.
pub enum Attempt {
    /// A 2xx whose body was confirmed to carry content.
    Success(AxumResponse),
    /// A 2xx that carried no usable content (already consumed).
    Empty { finish_reason: Option<String> },
    /// A non-2xx the caller should classify.
    Failed {
        status: u16,
        error_text: String,
        retry_after: Option<String>,
        response: AxumResponse,
    },
    /// The call itself threw.
    Error(String),
}

/// The opaque response the chat route hands back to axum.
pub type AxumResponse = axum::response::Response;

/// Per-request combo configuration, assembled from settings by the caller.
#[derive(Debug, Clone)]
pub struct ComboConfig {
    pub combo_name: String,
    pub strategy: String,
    pub sticky_limit: Value,
    pub auto_switch: bool,
    pub session_id: Option<String>,
    pub smart_policy: String,
    pub session_sticky: bool,
    pub confidence_threshold: f64,
    /// `comboCfg.routerModel` — the model that classifies the request. `None`
    /// means the source default (`DEFAULT_SYSTEMONE_ROUTER_MODEL`).
    pub router_model: Option<String>,
}

impl ComboConfig {
    pub fn new(combo_name: &str, strategy: &str) -> Self {
        ComboConfig {
            combo_name: combo_name.to_string(),
            strategy: strategy.to_string(),
            sticky_limit: json!(1),
            auto_switch: true,
            session_id: None,
            smart_policy: "smart".to_string(),
            session_sticky: true,
            confidence_threshold: 0.8,
            router_model: None,
        }
    }
}

/// In-process combo state the source keeps in module maps.
#[derive(Default)]
pub struct ComboState {
    pub rotation: ComboRotation,
    pub sticky: StickyComboStore,
}

/// `normalizeStickyLimit` and the capability float, applied to the member list.
pub fn order_members(
    models: &[String],
    body: &Value,
    cfg: &ComboConfig,
    state: &mut ComboState,
    now_ms: i64,
) -> Vec<String> {
    let mut rotated = state.rotation.rotate(
        models,
        Some(&cfg.combo_name),
        &cfg.strategy,
        &cfg.sticky_limit,
    );

    if cfg.auto_switch {
        let required = combo_core::detect_required_capabilities(body);
        if !required.is_empty() {
            rotated = combo_core::reorder_by_capabilities(&rotated, &required);
        }
    }
    // Sticky-session ordering for a `smart` combo without the router call: the
    // recorded model floats first so its prompt cache stays warm.
    if cfg.strategy == "smart" && cfg.session_sticky {
        let as_values: Vec<Value> = rotated.iter().map(|m| json!(m)).collect();
        if let Some(sticky) = state.sticky.get(
            &cfg.combo_name,
            cfg.session_id.as_deref(),
            &as_values,
            now_ms,
        ) {
            let mut next: Vec<String> = vec![sticky.clone()];
            next.extend(rotated.into_iter().filter(|m| *m != sticky));
            rotated = next;
        }
    }
    rotated
}

/// Runs the combo loop. `call` performs one member's upstream round trip.
///
/// Wall-clock delays for a transient 502/503/504 are honoured with
/// `tokio::time::sleep`, matching the source's `setTimeout` before falling
/// through.
pub async fn run_combo<F, Fut>(
    body: &Value,
    models: &[String],
    cfg: &ComboConfig,
    state: &mut ComboState,
    now_ms: i64,
    mut call: F,
) -> ComboOutcome
where
    F: FnMut(Value, String) -> Fut,
    Fut: std::future::Future<Output = Attempt>,
{
    let rotated = order_members(models, body, cfg, state, now_ms);
    let last_index = rotated.len().saturating_sub(1);

    let mut last_error: Option<String> = None;
    let mut last_status: Option<u16> = None;
    let mut earliest_retry_after: Option<String> = None;
    let mut request_scoped: Option<AxumResponse> = None;

    for (i, model) in rotated.iter().enumerate() {
        match call(body.clone(), model.clone()).await {
            Attempt::Success(res) => return ComboOutcome::Response(res),
            Attempt::Empty { finish_reason } => {
                let label = finish_reason.clone().unwrap_or_else(|| "no-content".into());
                let no_retry = combo_core::is_no_retry_finish(finish_reason.as_deref());
                if no_retry || i == last_index {
                    // A legitimate empty class or the last candidate: return it.
                    return ComboOutcome::EmptyExhausted { finish_reason };
                }
                if cfg.strategy == "smart" {
                    state
                        .sticky
                        .clear(Some(&cfg.combo_name), cfg.session_id.as_deref());
                }
                last_error = Some(format!("empty generation ({label})"));
                last_status.get_or_insert(502);
            }
            Attempt::Failed {
                status,
                error_text,
                retry_after,
                response,
            } => {
                if cfg.strategy == "smart" {
                    // The model that failed was the sticky one: re-evaluate next turn.
                    let as_values: Vec<Value> = rotated.iter().map(|m| json!(m)).collect();
                    if state
                        .sticky
                        .get(
                            &cfg.combo_name,
                            cfg.session_id.as_deref(),
                            &as_values,
                            now_ms,
                        )
                        .as_deref()
                        == Some(model.as_str())
                    {
                        state
                            .sticky
                            .clear(Some(&cfg.combo_name), cfg.session_id.as_deref());
                    }
                }

                if let Some(retry) = retry_after.clone() {
                    let better = earliest_retry_after
                        .as_ref()
                        .map(|current| retry.as_str() < current.as_str())
                        .unwrap_or(true);
                    if better {
                        earliest_retry_after = Some(retry);
                    }
                }

                let (provider, _, _) = crate::chat::model::parse_model(model);
                let decision = config_core::error_rules::check_fallback_error(
                    status,
                    Some(&error_text),
                    0,
                    provider.as_deref(),
                );

                if !decision.should_fallback && !decision.request_scoped {
                    return ComboOutcome::Response(response);
                }

                if decision.request_scoped {
                    last_error = Some(error_text);
                    last_status.get_or_insert(status);
                    if request_scoped.is_none() {
                        request_scoped = Some(response);
                    }
                    continue;
                }

                // A transient upstream gets a short grace period before the next
                // member is tried, so a briefly-overloaded provider can recover.
                if decision.cooldown_ms > 0
                    && decision.cooldown_ms <= 5_000
                    && matches!(status, 502..=504)
                {
                    tokio::time::sleep(std::time::Duration::from_millis(
                        decision.cooldown_ms as u64,
                    ))
                    .await;
                }

                last_error = Some(error_text);
                last_status.get_or_insert(status);
            }
            Attempt::Error(message) => {
                last_error = Some(message);
                last_status.get_or_insert(500);
            }
        }
    }

    // A member rejected the request itself: hand back its own status and body
    // rather than a synthesized 200-shaped error.
    if let Some(response) = request_scoped {
        return ComboOutcome::Response(response);
    }

    combo_core::account::format_retry_after(
        earliest_retry_after
            .as_ref()
            .map(|s| Value::String(s.clone()))
            .as_ref(),
        now_ms,
    );

    let all_disabled = last_error
        .as_deref()
        .is_some_and(|e| e.to_lowercase().contains("no credentials"));
    let status = if all_disabled {
        503
    } else {
        last_status.unwrap_or(503)
    };
    ComboOutcome::AllFailed {
        status,
        message: last_error.unwrap_or_else(|| "All combo models unavailable".into()),
        retry_after: earliest_retry_after,
    }
}

/// What a combo run produced.
pub enum ComboOutcome {
    /// A response to hand to the client unchanged.
    Response(AxumResponse),
    /// Every candidate was empty and none may be retried.
    EmptyExhausted { finish_reason: Option<String> },
    /// No candidate served the request.
    AllFailed {
        status: u16,
        message: String,
        retry_after: Option<String>,
    },
}

/// Builds the fusion judge body: a synthesized user turn carrying the panel's
/// anonymized answers.
pub fn fusion_judge_body(body: &Value, answers: &[(String, String)]) -> Value {
    combo_core::append_user_turn(body, &combo_core::build_judge_prompt(answers))
}

/// `flattenToolHistory` on whichever array the format uses, for panel calls.
pub fn fusion_panel_body(body: &Value) -> Value {
    let mut panel = body.as_object().cloned().unwrap_or_default();
    panel.insert("stream".into(), json!(false));
    panel.remove("tools");
    panel.remove("tool_choice");
    panel.remove("stream_options");
    let flattened = if let Some(messages) = body.get("messages") {
        Some(("messages", combo_core::flatten_tool_history(messages)))
    } else {
        body.get("input")
            .map(|input| ("input", combo_core::flatten_tool_history(input)))
    };
    if let Some((key, value)) = flattened {
        panel.insert(key.to_string(), value);
    }
    Value::Object(panel)
}

/// Reads an assistant answer out of a panel response body.
pub fn panel_answer(body: &Value) -> Option<String> {
    let text = combo_core::extract_panel_text(body);
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// `collectPanel` — quorum-grace over already-started panel futures.
///
/// A dropped straggler loses nothing: its call keeps running and is ignored,
/// exactly as `withTimeout` does in the source.
pub async fn collect_panel<F>(
    calls: Vec<F>,
    min_panel: usize,
    grace: std::time::Duration,
    hard: std::time::Duration,
) -> Vec<Option<Value>>
where
    F: std::future::Future<Output = Option<Value>>,
{
    let total = calls.len();
    let mut out: Vec<Option<Value>> = vec![None; total];
    let mut pending = futures_util::stream::iter(
        calls
            .into_iter()
            .enumerate()
            .map(|(i, fut)| async move { (i, fut.await) }),
    )
    .buffer_unordered(total.max(1));

    let mut settled = 0usize;
    let mut ok = 0usize;
    let hard_deadline = tokio::time::Instant::now() + hard;
    let mut grace_deadline: Option<tokio::time::Instant> = None;

    loop {
        if settled >= total {
            break;
        }
        let wait_until = grace_deadline.unwrap_or(hard_deadline).min(hard_deadline);
        tokio::select! {
            next = pending.next() => {
                match next {
                    Some((i, value)) => {
                        if value.is_some() { ok += 1; }
                        out[i] = value;
                        settled += 1;
                        if ok >= min_panel && grace_deadline.is_none() {
                            grace_deadline = Some(tokio::time::Instant::now() + grace);
                        }
                    }
                    None => break,
                }
            }
            _ = tokio::time::sleep_until(wait_until) => break,
        }
    }

    out
}

/// CORS headers every chat-path response carries.
pub fn cors_headers() -> [(axum::http::header::HeaderName, &'static str); 3] {
    [
        (axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, OPTIONS",
        ),
        (axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ]
}

/// A JSON error response in the shape the combo loop synthesizes.
pub fn error_json(status: u16, message: &str) -> AxumResponse {
    use axum::response::IntoResponse;
    let mut res = (
        axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        axum::Json(json!({"error": {"message": message}})),
    )
        .into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

/// An empty-but-valid SSE stream, used when a peek could not replay the body.
pub fn empty_sse() -> AxumResponse {
    use axum::response::IntoResponse;
    let mut res = (
        axum::http::StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/event-stream; charset=utf-8",
        )],
        sse_framing_core::SSE_DONE.to_string(),
    )
        .into_response();
    for (name, value) in cors_headers() {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

/// The shared combo state, one per process (the source's module maps).
pub fn shared_state() -> Arc<std::sync::Mutex<ComboState>> {
    Arc::new(std::sync::Mutex::new(ComboState::default()))
}

/// Unused-value guard so `AppState` stays in this module's signature for callers
/// that thread it through for logging.
pub fn _state(_: &AppState) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_body_strips_tools_and_stream_options() {
        let body = json!({
            "model": "x",
            "messages": [{"role": "user", "content": "q"}],
            "tools": [{"t": 1}],
            "tool_choice": "auto",
            "stream_options": {"include_usage": true},
            "stream": true
        });
        let panel = fusion_panel_body(&body);
        assert_eq!(panel["stream"], false);
        assert!(panel.get("tools").is_none());
        assert!(panel.get("tool_choice").is_none());
        assert!(panel.get("stream_options").is_none());
        // The message list survives.
        assert_eq!(panel["messages"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn panel_body_flattens_responses_input() {
        let body = json!({
            "input": [{"role": "tool", "content": "r"}],
            "stream": true
        });
        let panel = fusion_panel_body(&body);
        assert_eq!(panel["input"][0]["role"], "assistant");
        assert_eq!(panel["input"][0]["content"], "[Tool result: r]");
    }

    #[test]
    fn judge_body_appends_a_user_turn() {
        let body = json!({"messages": [{"role": "user", "content": "q"}]});
        let judge = fusion_judge_body(&body, &[("a".into(), "ans".into())]);
        assert_eq!(judge["messages"].as_array().unwrap().len(), 2);
        assert!(judge["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("[Source 1]"));
    }

    #[tokio::test]
    async fn panel_collect_returns_after_quorum_grace() {
        let slow = async {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            Some(json!({"v": 99}))
        };
        let out = collect_panel(
            vec![
                Box::pin(async { Some(json!({"v": 1})) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>>>>,
                Box::pin(async { Some(json!({"v": 2})) }),
                Box::pin(slow),
            ],
            2,
            std::time::Duration::from_millis(20),
            std::time::Duration::from_secs(5),
        )
        .await;
        // Quorum reached, grace expired: the straggler is dropped, not awaited.
        assert!(out[0].is_some() && out[1].is_some());
        assert!(out[2].is_none());
    }

    #[tokio::test]
    async fn panel_collect_waits_for_a_full_panel_when_fast() {
        let out = collect_panel(
            vec![
                Box::pin(async { Some(json!(1)) })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>>>>,
                Box::pin(async { Some(json!(2)) }),
            ],
            2,
            std::time::Duration::from_millis(50),
            std::time::Duration::from_secs(5),
        )
        .await;
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(Option::is_some));
    }

    #[test]
    fn order_members_floats_a_capable_model_first() {
        let models: Vec<String> = vec!["oc/glm-4.6".into(), "oa/gpt-5".into()];
        let body = json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "x"}}
        ]}]});
        let mut shared = ComboState::default();
        let cfg = ComboConfig::new("c", "fallback");
        let ordered = order_members(&models, &body, &cfg, &mut shared, 0);
        assert_eq!(ordered.len(), 2);
        // `oa/gpt-5` is the vision-capable member; it must float to the front.
        assert_eq!(ordered[0], "oa/gpt-5");
    }
}
