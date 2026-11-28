//! `open-sse/executors/perplexity-web.js` — the Perplexity Web executor.
//!
//! The source runs a plain `fetch` (no browser, no TLS impersonation): one
//! `POST text/event-stream` to `/rest/sse/perplexity_ask` carrying a session
//! cookie, then a state machine over the SSE events. Both halves are ported:
//! [`perplexity_web_core`] owns the pure shaping, this module owns the socket
//! and the OpenAI-shaped response the gateway returns.
//!
//! # Why this one is portable and `muse-web` is not
//!
//! `muse-web`, `chatgpt-web` and `gemini-web` drive a real Chromium through
//! Playwright (DOM measurement, JS challenges), and `grok-web` needs wreq-js's
//! TLS fingerprint. Perplexity answers a plain HTTPS POST with an SSE body, so
//! it needs none of that.
//!
//! # Security notes
//!
//! * The session cookie (`__Secure-next-auth.session-token`) is read from the
//!   stored connection and sent only to `www.perplexity.ai`. It is never logged
//!   and never returned.
//! * The upstream body is built here from the translated messages; nothing from
//!   the client's headers reaches it.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use crate::state::AppState;
use executor_runtime::ExecuteOptions;

/// `PPLX_SSE_ENDPOINT`.
fn endpoint() -> String {
    provider_registry::base_url("perplexity-web")
        .unwrap_or_else(|| "https://www.perplexity.ai/rest/sse/perplexity_ask".to_string())
}

/// `execute({model, body, stream, credentials, signal, log})`.
pub async fn attempt_perplexity_web(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    stream: bool,
) -> Attempt {
    let messages = opts.body.get("messages");
    let Some(messages) = messages.filter(|m| m.as_array().is_some_and(|a| !a.is_empty())) else {
        return Attempt::Failed {
            status: 400,
            error_text: "Missing or empty messages array".into(),
            response: error_response(
                axum::http::StatusCode::BAD_REQUEST,
                "Missing or empty messages array",
            ),
            retry_after: None,
        };
    };

    let thinking = opts.body.get("thinking").and_then(Value::as_bool) == Some(true)
        || opts
            .body
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .is_some_and(|effort| effort != "none");
    let (mode, model_pref) = perplexity_web_core::resolve_mode(&opts.model, thinking);

    let parsed = perplexity_web_core::parse_openai_messages(Some(messages));
    let follow_up_uuid = state
        .perplexity_sessions
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .lookup(&parsed.history, opts.header_env.now_ms);
    let query = perplexity_web_core::build_query(
        &parsed,
        follow_up_uuid.as_deref(),
        opts.body.get("tools"),
    );
    if query.trim().is_empty() {
        return Attempt::Failed {
            status: 400,
            error_text: "Empty query after processing".into(),
            response: error_response(
                axum::http::StatusCode::BAD_REQUEST,
                "Empty query after processing",
            ),
            retry_after: None,
        };
    }

    let request_body = perplexity_web_core::build_request_body(
        &query,
        &mode,
        &model_pref,
        follow_up_uuid.as_deref(),
        &db_repos::new_id(),
        &db_repos::new_id(),
        "",
    );

    let url = endpoint();
    let mut request = state
        .http
        .post(&url)
        .timeout(std::time::Duration::from_secs(120))
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("Origin", "https://www.perplexity.ai")
        .header("Referer", "https://www.perplexity.ai/")
        .header("User-Agent", perplexity_web_core::PPLX_USER_AGENT)
        .header("X-App-ApiClient", "default")
        .header("X-App-ApiVersion", perplexity_web_core::PPLX_API_VERSION);
    if let Some(token) = opts
        .credentials
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        request = request.bearer_auth(token);
    } else if let Some(cookie) = opts
        .credentials
        .get("apiKey")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
    {
        request = request.header(
            "Cookie",
            format!("__Secure-next-auth.session-token={cookie}"),
        );
    }
    request = request.body(serde_json::to_string(&request_body).unwrap_or_default());

    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => {
            return Attempt::Failed {
                status: 502,
                error_text: format!("Perplexity connection failed: {error}"),
                response: error_response(
                    axum::http::StatusCode::BAD_GATEWAY,
                    &format!("Perplexity connection failed: {error}"),
                ),
                retry_after: None,
            }
        }
    };

    let status = response.status().as_u16();
    if !response.status().is_success() {
        let error_text = match status {
            401 | 403 => {
                "Perplexity auth failed — session cookie may be expired. Re-paste your __Secure-next-auth.session-token.".to_string()
            }
            429 => "Perplexity rate limited. Wait a moment and retry.".to_string(),
            _ => format!("Perplexity returned HTTP {status}"),
        };
        return Attempt::Failed {
            status,
            response: error_response(
                axum::http::StatusCode::from_u16(status)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                &error_text,
            ),
            error_text,
            retry_after: None,
        };
    }

    // The answer is consumed whole: the source also finishes the upstream
    // stream before it writes the client response, so a mid-stream error can
    // still become a 502 for a non-streaming caller.
    let body = match response.text().await {
        Ok(text) => text,
        Err(error) => {
            return Attempt::Failed {
                status: 502,
                error_text: format!("Perplexity body read failed: {error}"),
                response: error_response(
                    axum::http::StatusCode::BAD_GATEWAY,
                    &format!("Perplexity body read failed: {error}"),
                ),
                retry_after: None,
            }
        }
    };

    let id = format!(
        "chatcmpl-pplx-{}",
        &db_repos::new_id()[..12.min(db_repos::new_id().len())]
    );
    let created = opts.header_env.now_ms / 1000;

    match run_extraction(&body) {
        Extraction::Failed(message) => Attempt::Failed {
            status: 502,
            error_text: message.clone(),
            response: error_response(axum::http::StatusCode::BAD_GATEWAY, &message),
            retry_after: None,
        },
        Extraction::Done {
            answer,
            thinking,
            backend_uuid,
        } => {
            let cleaned = perplexity_web_core::clean_response(&answer, true);
            state
                .perplexity_sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .store(
                    &parsed.history,
                    &parsed.current_msg,
                    &cleaned,
                    backend_uuid.as_deref(),
                    opts.header_env.now_ms,
                );
            let reasoning = if thinking.is_empty() {
                None
            } else {
                Some(thinking.join("\n"))
            };
            let response = if stream {
                streaming_response(&id, created, &opts.model, &cleaned, reasoning.as_deref())
            } else {
                non_streaming_response(
                    &id,
                    created,
                    &opts.model,
                    &cleaned,
                    reasoning.as_deref(),
                    &parsed.current_msg,
                )
            };
            Attempt::Success(response)
        }
    }
}

/// The result of walking the SSE body.
enum Extraction {
    Done {
        answer: String,
        thinking: Vec<String>,
        backend_uuid: Option<String>,
    },
    Failed(String),
}

/// `readPplxSseEvents` + `extractContent`, over an already-read body.
fn run_extraction(body: &str) -> Extraction {
    let mut state = perplexity_web_core::ExtractState::default();
    let mut thinking: Vec<String> = Vec::new();
    let mut data_lines: Vec<String> = Vec::new();

    let flush = |data_lines: &mut Vec<String>| -> Option<String> {
        if data_lines.is_empty() {
            return None;
        }
        let payload = data_lines.join("\n");
        data_lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(trimmed.to_string())
    };

    for raw_line in body.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            if let Some(payload) = flush(&mut data_lines) {
                if payload == "[DONE]" {
                    return finish(state, thinking);
                }
                if let Ok(event) = serde_json::from_str::<Value>(&payload) {
                    match apply_event(&mut state, &event, &mut thinking) {
                        EventFlow::Continue => {}
                        EventFlow::Stop => return finish(state, thinking),
                        EventFlow::Error(message) => return Extraction::Failed(message),
                    }
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        }
        if line == "event: end_of_stream" {
            return finish(state, thinking);
        }
    }

    // The tail: a body with no trailing blank line still carries one payload.
    let tail = body
        .trim_end()
        .rsplit('\n')
        .next()
        .unwrap_or("")
        .trim_start_matches("data:")
        .trim_start()
        .to_string();
    if !tail.is_empty() {
        data_lines.push(tail);
    }
    if let Some(payload) = flush(&mut data_lines) {
        if payload != "[DONE]" {
            if let Ok(event) = serde_json::from_str::<Value>(&payload) {
                if let EventFlow::Error(message) = apply_event(&mut state, &event, &mut thinking) {
                    return Extraction::Failed(message);
                }
            }
        }
    }
    finish(state, thinking)
}

enum EventFlow {
    Continue,
    Stop,
    Error(String),
}

fn apply_event(
    state: &mut perplexity_web_core::ExtractState,
    event: &Value,
    thinking: &mut Vec<String>,
) -> EventFlow {
    for chunk in state.apply(event) {
        match chunk {
            perplexity_web_core::Chunk::Error(message) => return EventFlow::Error(message),
            perplexity_web_core::Chunk::Thinking(text) => thinking.push(text),
            perplexity_web_core::Chunk::Delta { .. } | perplexity_web_core::Chunk::Done { .. } => {}
        }
    }
    if event
        .get("final")
        .is_some_and(|v| v.as_bool() == Some(true))
        || event.get("status").and_then(Value::as_str) == Some("COMPLETED")
    {
        return EventFlow::Stop;
    }
    EventFlow::Continue
}

fn finish(state: perplexity_web_core::ExtractState, thinking: Vec<String>) -> Extraction {
    Extraction::Done {
        answer: state.full_answer.clone(),
        thinking,
        backend_uuid: state.backend_uuid.clone(),
    }
}

/// `buildStreamingResponse` — role chunk, content deltas, stop, `[DONE]`.
fn streaming_response(
    id: &str,
    created: i64,
    model: &str,
    answer: &str,
    thinking: Option<&str>,
) -> axum::response::Response {
    use axum::body::Body;
    use bytes::Bytes;
    use futures_util::stream;

    let mut frames: Vec<Bytes> = Vec::new();
    let chunk = |delta: Value, finish: Value| {
        sse_framing_core::format_sse(
            Some(&json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "system_fingerprint": Value::Null,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "logprobs": Value::Null}],
            })),
            "openai",
        )
    };
    frames.push(Bytes::from(chunk(
        json!({"role": "assistant"}),
        Value::Null,
    )));
    if let Some(thinking) = thinking {
        frames.push(Bytes::from(chunk(
            json!({"reasoning_content": format!("{thinking}\n")}),
            Value::Null,
        )));
    }
    // `cleanResponse(delta, false)` still strips the protocol markers, so the
    // text is streamed clean even though whitespace is preserved.
    let cleaned = perplexity_web_core::clean_response(answer, false);
    if !cleaned.is_empty() {
        frames.push(Bytes::from(chunk(json!({"content": cleaned}), Value::Null)));
    }
    frames.push(Bytes::from(chunk(json!({}), json!("stop"))));
    frames.push(Bytes::from("data: [DONE]\n\n"));

    let stream = stream::iter(frames.into_iter().map(Ok::<_, std::io::Error>));
    let mut response = axum::response::Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
    );
    response
}

/// `buildNonStreamingResponse` — one `chat.completion` with both blocks.
fn non_streaming_response(
    id: &str,
    created: i64,
    model: &str,
    answer: &str,
    thinking: Option<&str>,
    current_msg: &str,
) -> axum::response::Response {
    let prompt_tokens = current_msg.chars().count().div_ceil(4);
    let completion_tokens = answer.chars().count().div_ceil(4);
    let mut message = serde_json::Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(answer));
    if let Some(thinking) = thinking {
        message.insert("reasoning_content".into(), json!(thinking));
    }
    let body = json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "system_fingerprint": Value::Null,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": "stop",
            "logprobs": Value::Null,
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        },
    });
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extraction_reads_markdown_blocks_from_a_real_body_shape() {
        let body = concat!(
            "data: {\"backend_uuid\":\"b-1\",\"blocks\":[{\"intended_usage\":\"markdown\",",
            "\"markdown_block\":{\"progress\":\"IN_PROGRESS\",\"chunks\":[\"Hi\"]}}]}\n\n",
            "data: {\"blocks\":[{\"intended_usage\":\"markdown\",",
            "\"markdown_block\":{\"progress\":\"DONE\",\"chunks\":[\"Hi there\"]}}]}\n\n",
            "data: [DONE]\n\n"
        );
        match run_extraction(body) {
            Extraction::Done {
                answer,
                backend_uuid,
                ..
            } => {
                assert_eq!(answer, "Hi there");
                assert_eq!(backend_uuid.as_deref(), Some("b-1"));
            }
            Extraction::Failed(message) => panic!("unexpected failure: {message}"),
        }
    }

    #[test]
    fn an_error_event_becomes_a_failure() {
        let body = "data: {\"error_code\":\"X\",\"error_message\":\"denied\"}\n\n";
        match run_extraction(body) {
            Extraction::Failed(message) => assert_eq!(message, "denied"),
            Extraction::Done { .. } => panic!("expected a failure"),
        }
    }
}
