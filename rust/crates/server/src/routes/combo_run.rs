//! Combo expansion for the two media lanes whose provider IS the model:
//! `/v1/search` and `/v1/web/fetch`. Port of `handleComboChat` in
//! `open-sse/services/combo.js` as `search.js:85` and `fetch.js:handleFetch`
//! use it — same ordering, same fallback decisions, same terminal shapes as the
//! chat combo path.

use std::future::Future;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::Value;

use crate::state::AppState;

use super::media_v1::error_response;

/// `isZeroContentResponse`. Only the shapes that can actually carry a zero
/// answer are checked — a search/fetch envelope never matches.
fn is_zero_content(data: &Value) -> bool {
    if let Some(choices) = data.get("choices").and_then(Value::as_array) {
        let Some(choice) = choices.first() else {
            return true;
        };
        let msg = choice.get("message").or_else(|| choice.get("delta"));
        let content = msg.and_then(|m| m.get("content"));
        let has_content = match content {
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            _ => false,
        };
        let has_tools = msg
            .and_then(|m| m.get("tool_calls"))
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
            || msg
                .and_then(|m| m.get("function_call"))
                .map(db_repos::js_truthy)
                .unwrap_or(false);
        let has_reasoning = msg
            .and_then(|m| m.get("reasoning_content"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
        let finish = choice.get("finish_reason").and_then(Value::as_str);
        let normal_finish = matches!(
            finish,
            Some("stop" | "length" | "tool_calls" | "function_call")
        );
        if !has_content && !has_tools && !has_reasoning && !normal_finish {
            return true;
        }
    }
    if let Some(content) = data.get("content").and_then(Value::as_array) {
        let has_content = content.iter().any(|c| {
            (c.get("type").and_then(Value::as_str) == Some("text")
                && c.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.trim().is_empty()))
                || c.get("type").and_then(Value::as_str) == Some("tool_use")
        });
        let stop = data.get("stop_reason").and_then(Value::as_str);
        if !has_content && !matches!(stop, Some(s) if s != "in_progress" && s != "incomplete") {
            return true;
        }
    }
    false
}

/// `handleComboChat` for the media lanes. `single` runs one member and returns
/// that member's own response, status and body intact.
pub(super) async fn run_combo<F, Fut>(
    state: &Arc<AppState>,
    body: &Value,
    combo_name: &str,
    models: Vec<String>,
    single: F,
) -> Response
where
    F: Fn(&Value, String) -> Fut,
    Fut: Future<Output = Response>,
{
    let settings =
        db_repos::settings::get_settings(&state.db, None).unwrap_or(serde_json::json!({}));
    let specific = settings
        .get("comboStrategies")
        .and_then(|s| s.get(combo_name))
        .cloned()
        .unwrap_or(Value::Null);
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
        .unwrap_or(serde_json::json!(1));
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
    let mut request_scoped: Option<Response> = None;

    for (i, model_str) in ordered.iter().enumerate() {
        let res = single(body, model_str.clone()).await;
        let status = res.status().as_u16();

        if (200..300).contains(&status) {
            // A 2xx on a non-final seat still has to carry content.
            if i != last_index
                && res
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("application/json"))
            {
                let (parts, bytes) = res.into_parts();
                let bytes = axum::body::to_bytes(bytes, usize::MAX)
                    .await
                    .unwrap_or_default();
                if let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) {
                    if is_zero_content(&parsed) {
                        last_error = Some("Zero usable content".into());
                        last_status = Some(200);
                        continue;
                    }
                }
                return Response::from_parts(parts, Body::from(bytes));
            }
            return res;
        }

        let (parts, bytes) = res.into_parts();
        let bytes = axum::body::to_bytes(bytes, usize::MAX)
            .await
            .unwrap_or_default();
        let parsed: Option<Value> = serde_json::from_slice(&bytes).ok();
        let error_text = parsed
            .as_ref()
            .and_then(|b| {
                b.pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| b.get("error").and_then(Value::as_str).map(str::to_string))
                    .or_else(|| b.get("message").and_then(Value::as_str).map(str::to_string))
            })
            .unwrap_or_else(|| String::from_utf8_lossy(&bytes).to_string());
        if let Some(retry) = parsed.as_ref().and_then(|b| b.get("retryAfter")) {
            let retry = match retry {
                Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            };
            if let Some(retry) = retry.filter(|r| !r.is_empty()) {
                let better = earliest_retry_after
                    .as_ref()
                    .map(|cur| retry < *cur)
                    .unwrap_or(true);
                if better {
                    earliest_retry_after = Some(retry);
                }
            }
        }

        let reconstructed = Response::from_parts(parts, Body::from(bytes));
        let decision =
            config_core::error_rules::check_fallback_error(status, Some(&error_text), 0, None);
        if !decision.should_fallback && !decision.request_scoped {
            return reconstructed;
        }
        if decision.request_scoped {
            last_error = Some(error_text);
            last_status.get_or_insert(status);
            if request_scoped.is_none() {
                request_scoped = Some(reconstructed);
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

    if let Some(res) = request_scoped {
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
        let human =
            combo_core::account::format_retry_after(Some(&Value::String(earliest.clone())), now);
        if let Ok(out) =
            error_core::unavailable_response(status, &message, &earliest, &human, &[], now)
        {
            let mut res = (
                StatusCode::from_u16(out.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                Json(out.body),
            )
                .into_response();
            for (name, value) in &out.headers {
                if let (Ok(name), Ok(value)) =
                    (name.parse::<HeaderName>(), value.parse::<HeaderValue>())
                {
                    res.headers_mut().insert(name, value);
                }
            }
            res.headers_mut().insert(
                header::ACCESS_CONTROL_ALLOW_ORIGIN,
                HeaderValue::from_static("*"),
            );
            return res;
        }
    }

    error_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        &message,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_choices_are_zero_content() {
        assert!(is_zero_content(&serde_json::json!({"choices": []})));
        assert!(is_zero_content(&serde_json::json!({
            "choices": [{"message": {"content": ""}, "finish_reason": "in_progress"}]
        })));
        assert!(!is_zero_content(&serde_json::json!({
            "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}]
        })));
        // A search envelope is never zero-content.
        assert!(!is_zero_content(&serde_json::json!({"results": []})));
    }
}
