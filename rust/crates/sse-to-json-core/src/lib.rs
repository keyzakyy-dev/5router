//! Port of the two forced-SSE-to-JSON converters (ADR-067, ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `transformer/streamToJsonConverter.js` | [`stream_to_json`] |
//! | `chatCore/sseToJsonHandler.js` `parseSSEToOpenAIResponse` | [`parse_sse_to_openai_response`] |
//! | `textFromResponsesMessageItem` / `pickAssistantMessageForChatCompletion` | [`pick_assistant_message`] |
//! | `handleForcedSSEToJson` | [`forced_sse_to_json`] |
//!
//! # What "forced" means
//!
//! A provider that always streams (Codex, Responses-API nodes) answers a
//! `stream: false` client with SSE. The source detects that and converts the
//! stream to one JSON body in the client's own format. Two upstream families
//! are handled, and the branch is chosen on the **upstream** format
//! (`targetFormat`), not the client's:
//!
//! * `isResponsesProvider(provider) || targetFormat === openai-responses` →
//!   [`stream_to_json`] builds a Responses body;
//! * everything else → [`parse_sse_to_openai_response`] folds Chat Completions
//!   chunks into one `chat.completion`, which is then cast into the client's
//!   format (Responses, Claude, Gemini family or plain OpenAI).
//!
//! # Deviations
//!
//! * **No I/O.** JS reads a `ReadableStream`; here the decoded text is the
//!   input. The caller's HTTP layer already has it.
//! * **`createErrorResult` is not a `Response`.** [`ForcedSseOutcome::Error`]
//!   carries the status and message; the caller builds the HTTP response, which
//!   is where the CORS headers live anyway.
//! * **The Claude hop is the shared port.** `openai_completion_to_claude_message`
//!   and (for the Responses client) `openai_completion_to_responses` are called,
//!   not reimplemented: the latter already exists for the non-streaming path, and
//!   the only difference here is the fixed `status: "completed"` it takes as a
//!   flag.

pub mod stream_to_json;

use claude_message_core::openai_completion_to_claude_message;
use formats_core::{ANTIGRAVITY, CLAUDE, GEMINI, GEMINI_CLI, OPENAI_RESPONSES};
use js_number_core::{js_json_stringify, js_to_number};
use schema_translator::concerns::reasoning::extract_reasoning_text;
use schema_translator::roles::ROLE_ASSISTANT;
use serde_json::{json, Map, Value};

/// `HTTP_STATUS.BAD_GATEWAY`.
pub const HTTP_BAD_GATEWAY: u16 = 502;

/// `isResponsesProvider(provider)` — `PROVIDERS[provider].format === openai-responses`.
pub fn is_responses_provider(provider: &str) -> bool {
    provider_registry::format(provider).as_deref() == Some(OPENAI_RESPONSES)
}

/// The `addBufferToUsage`-free arm the source uses here: `usage.input_tokens`
/// plus every cache counter it can find.
fn cache_counters(usage: &Value) -> (f64, f64) {
    let read = usage
        .get("cache_read_input_tokens")
        .or_else(|| usage.get("cached_tokens"))
        .map(js_to_number)
        .unwrap_or(0.0);
    let create = usage
        .get("cache_creation_input_tokens")
        .map(js_to_number)
        .unwrap_or(0.0);
    (read, create)
}

/// `parseSSEToOpenAIResponse(rawSSE, fallbackModel)`.
///
/// Returns `Err(error_object)` for a stream that carried an `error` chunk (the
/// source's `{ error }` branch) and `None` when no chunk parsed at all.
pub fn parse_sse_to_openai_response(
    raw_sse: &str,
    fallback_model: &str,
    now_ms: i64,
) -> Result<Option<Value>, Value> {
    let mut chunks: Vec<Value> = Vec::new();
    let mut stream_error: Option<Value> = None;

    for line in raw_sse.split('\n') {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = rest.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        match chunk.get("error").filter(|v| js_truthy(v)) {
            Some(error) => stream_error = Some(error.clone()),
            None => chunks.push(chunk),
        }
    }

    if let Some(error) = stream_error {
        return Err(error);
    }
    if chunks.is_empty() {
        return Ok(None);
    }

    let first = &chunks[0];
    let mut content_parts: Vec<String> = Vec::new();
    let mut reasoning_parts: Vec<String> = Vec::new();
    // `Map<index, {id, type, function}>` in first-seen order, sorted by index at
    // the end — the source's `sort((a, b) => a[0] - b[0])`.
    let mut tool_calls: Vec<(i64, Value)> = Vec::new();
    let mut finish_reason = json!("stop");
    let mut usage: Option<Value> = None;

    for chunk in &chunks {
        let choice = chunk.get("choices").and_then(|c| c.get(0));
        let delta = choice
            .and_then(|c| c.get("delta"))
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!({}));

        if let Some(Value::String(text)) = delta.get("content") {
            if !text.is_empty() {
                content_parts.push(text.clone());
            }
        }
        // `extractReasoningText(delta)` — vendor aliases (`reasoning`,
        // `reasoning_details[]`) count too, or an alias lane's thinking vanishes.
        let reasoning_text = extract_reasoning_text(&delta);
        if !reasoning_text.is_empty() {
            reasoning_parts.push(reasoning_text);
        }
        if let Some(reason) = choice
            .and_then(|c| c.get("finish_reason"))
            .filter(|v| js_truthy(v))
        {
            finish_reason = reason.clone();
        }
        if let Some(u) = chunk.get("usage").filter(|v| js_truthy(v)) {
            if u.is_object() {
                usage = Some(u.clone());
            }
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                let index = match tc.get("index") {
                    Some(Value::Null) | None => 0,
                    Some(other) => js_to_number(other) as i64,
                };
                let slot = match tool_calls.iter().position(|(k, _)| *k == index) {
                    Some(pos) => pos,
                    None => {
                        tool_calls.push((
                            index,
                            json!({
                                "id": "",
                                "type": "function",
                                "function": {"name": "", "arguments": ""},
                            }),
                        ));
                        tool_calls.len() - 1
                    }
                };
                let existing = &mut tool_calls[slot].1;
                if let Some(id) = tc.get("id").filter(|v| js_truthy(v)) {
                    existing["id"] = id.clone();
                }
                // `+=` on the strings: a name or arguments fragment may be split.
                for key in ["name", "arguments"] {
                    if let Some(frag) = tc
                        .get("function")
                        .and_then(|f| f.get(key))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        let prior = existing["function"][key].as_str().unwrap_or("").to_string();
                        existing["function"][key] = json!(format!("{prior}{frag}"));
                    }
                }
            }
        }
    }

    let joined_content = content_parts.join("");
    let mut message = Map::new();
    message.insert("role".into(), json!(ROLE_ASSISTANT));
    // `contentParts.join("") || (toolCallMap.size > 0 ? null : "")`
    message.insert(
        "content".into(),
        if !joined_content.is_empty() {
            json!(joined_content)
        } else if !tool_calls.is_empty() {
            Value::Null
        } else {
            json!("")
        },
    );
    if !reasoning_parts.is_empty() {
        message.insert("reasoning_content".into(), json!(reasoning_parts.join("")));
    }
    if !tool_calls.is_empty() {
        tool_calls.sort_by_key(|(k, _)| *k);
        message.insert(
            "tool_calls".into(),
            Value::Array(tool_calls.into_iter().map(|(_, v)| v).collect()),
        );
    }

    let mut result = Map::new();
    result.insert(
        "id".into(),
        first
            .get("id")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(format!("chatcmpl-{now_ms}"))),
    );
    result.insert("object".into(), json!("chat.completion"));
    result.insert(
        "created".into(),
        first
            .get("created")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(now_ms.div_euclid(1000))),
    );
    result.insert(
        "model".into(),
        first
            .get("model")
            .filter(|v| js_truthy(v))
            .cloned()
            .or_else(|| Some(json!(fallback_model)).filter(js_truthy))
            .unwrap_or_else(|| json!("unknown")),
    );
    result.insert(
        "choices".into(),
        json!([{"index": 0, "message": Value::Object(message), "finish_reason": finish_reason}]),
    );
    if let Some(usage) = usage {
        result.insert("usage".into(), usage);
    }
    Ok(Some(Value::Object(result)))
}

/// `textFromResponsesMessageItem(item)`.
pub fn text_from_responses_message_item(item: &Value) -> String {
    let Some(content) = item.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    if let Some(text) = content
        .iter()
        .find(|c| c.get("type").and_then(Value::as_str) == Some("output_text"))
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
    {
        return text.to_string();
    }
    content
        .iter()
        .find_map(|c| c.get("text").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// `pickAssistantMessageForChatCompletion(output)` — the **last non-empty**
/// message wins, because Codex emits many alternating reasoning/message items and
/// the early message blocks are usually empty.
///
/// Returns `(msg_item, text_content)`; both `None` when the output carries no
/// message item, matching the source's `{msgItem: null, textContent: null}`.
pub fn pick_assistant_message(output: &Value) -> (Option<Value>, Option<String>) {
    let Some(items) = output.as_array() else {
        return (None, None);
    };
    let messages: Vec<&Value> = items
        .iter()
        .filter(|i| i.get("type").and_then(Value::as_str) == Some("message"))
        .collect();
    let Some(last) = messages.last() else {
        return (None, None);
    };
    for item in messages.iter().rev() {
        let text = text_from_responses_message_item(item);
        if !text.is_empty() {
            return (Some((*item).clone()), Some(text));
        }
    }
    (
        Some((*last).clone()),
        Some(text_from_responses_message_item(last)),
    )
}

/// `ForcedSseOutcome` — what `handleForcedSSEToJson` returns.
#[derive(Debug, Clone, PartialEq)]
pub enum ForcedSseOutcome {
    /// The stream yielded a body for the client.
    Body(Value),
    /// `createErrorResult(status, message)` — the caller builds the response.
    Error { status: u16, message: String },
    /// The body was not SSE, so this handler does not own it (`return null`).
    NotSse,
}

/// `handleForcedSSEToJson({...})` minus the I/O and the DB writes.
///
/// Inputs the source reads from the response headers and the request context are
/// arguments here: `content_type`, `provider`, `source_format` (the **client**),
/// `target_format` (the format spoken to the provider), `fallback_model`, and the
/// `customToolNames` set `chatCore` lifted off the translated request body.
#[allow(clippy::too_many_arguments)]
pub fn forced_sse_to_json(
    raw_sse: &str,
    content_type: &str,
    provider: &str,
    source_format: &str,
    target_format: &str,
    fallback_model: &str,
    custom_tool_names: &[String],
    tool_name_map: &opencode_fingerprint_core::RenameMap,
    now_ms: i64,
) -> ForcedSseOutcome {
    // `contentType.includes("text/event-stream") || (contentType === "" && isResponsesProvider(provider))`
    let is_sse = content_type.contains("text/event-stream")
        || (content_type.is_empty() && is_responses_provider(provider));
    if !is_sse {
        return ForcedSseOutcome::NotSse;
    }

    // Branch on the UPSTREAM format: a Responses-API client behind a
    // chat-native forced-streaming provider gets chat chunks, which must go
    // through the standard path below.
    let is_codex_responses_api =
        is_responses_provider(provider) || target_format == OPENAI_RESPONSES;
    if is_codex_responses_api {
        let json_response = stream_to_json::convert_responses_stream_to_json(raw_sse, now_ms);
        // A Responses client gets the body as-is.
        if source_format == OPENAI_RESPONSES {
            return ForcedSseOutcome::Body(restore(json_response, tool_name_map));
        }

        let usage = json_response
            .get("usage")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let (cache_read, cache_create) = cache_counters(&usage);
        let in_tokens =
            usage.get("input_tokens").map(js_to_number).unwrap_or(0.0) + cache_read + cache_create;
        let out_tokens = usage.get("output_tokens").map(js_to_number).unwrap_or(0.0);

        let (_, text_content) =
            pick_assistant_message(json_response.get("output").unwrap_or(&Value::Null));
        let text_content = text_content.unwrap_or_default();

        let func_call_items: Vec<Value> = json_response
            .get("output")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call"))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let tool_calls: Vec<Value> = func_call_items
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                let name = item
                    .get("name")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                let id = item
                    .get("call_id")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| {
                        json!(format!(
                            "call_{}_{now_ms}_{idx}",
                            js_number_core::js_string(&name)
                        ))
                    });
                let arguments = match item.get("arguments") {
                    Some(Value::String(s)) => s.clone(),
                    Some(other) => js_json_stringify(other),
                    None => js_json_stringify(&json!({})),
                };
                json!({
                    "id": id,
                    "type": "function",
                    "function": {"name": name, "arguments": arguments},
                })
            })
            .collect();
        let has_tool_calls = !tool_calls.is_empty();

        let in_int = integral(in_tokens);
        let out_int = integral(out_tokens);
        let cache_details = if cache_read > 0.0 || cache_create > 0.0 {
            let mut details = Map::new();
            if cache_read > 0.0 {
                details.insert("cached_tokens".into(), integral(cache_read));
            }
            if cache_create > 0.0 {
                details.insert("cache_creation_tokens".into(), integral(cache_create));
            }
            json!({"prompt_tokens_details": Value::Object(details)})
        } else {
            json!({})
        };

        let mut final_resp = if source_format == ANTIGRAVITY
            || source_format == GEMINI
            || source_format == GEMINI_CLI
        {
            json!({
                "response": {
                    "candidates": [{
                        "content": {"role": "model", "parts": [{"text": text_content}]},
                        "finishReason": "STOP",
                        "index": 0,
                    }],
                    "usageMetadata": {
                        "promptTokenCount": in_int,
                        "candidatesTokenCount": out_int,
                        "totalTokenCount": integral(in_tokens + out_tokens),
                    },
                    "modelVersion": fallback_model,
                    "responseId": json_response
                        .get("id")
                        .filter(|v| js_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!(format!("resp_{now_ms}"))),
                },
            })
        } else {
            let mut message = Map::new();
            message.insert("role".into(), json!(ROLE_ASSISTANT));
            message.insert(
                "content".into(),
                if !text_content.is_empty() {
                    json!(text_content)
                } else if has_tool_calls {
                    Value::Null
                } else {
                    json!("")
                },
            );
            if has_tool_calls {
                message.insert("tool_calls".into(), Value::Array(tool_calls));
            }
            let status = json_response
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("");
            let response_done = status == "completed" || status == "done";
            let finish_reason = if has_tool_calls {
                "tool_calls".to_string()
            } else if response_done {
                "stop".to_string()
            } else if !status.is_empty() {
                status.to_string()
            } else {
                "stop".to_string()
            };
            let mut usage_obj = Map::new();
            usage_obj.insert("prompt_tokens".into(), in_int);
            usage_obj.insert("completion_tokens".into(), out_int);
            usage_obj.insert("total_tokens".into(), integral(in_tokens + out_tokens));
            if let Some(extra) = cache_details.as_object() {
                for (k, v) in extra {
                    usage_obj.insert(k.clone(), v.clone());
                }
            }
            json!({
                "id": json_response
                    .get("id")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(format!("chatcmpl-{now_ms}"))),
                "object": "chat.completion",
                "created": json_response
                    .get("created_at")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(now_ms.div_euclid(1000))),
                "model": json_response
                    .get("model")
                    .filter(|v| js_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(fallback_model)),
                "choices": [{"index": 0, "message": Value::Object(message), "finish_reason": finish_reason}],
                "usage": Value::Object(usage_obj),
            })
        };

        if source_format == CLAUDE {
            final_resp = openai_completion_to_claude_message(&final_resp, now_ms);
        }
        return ForcedSseOutcome::Body(restore(final_resp, tool_name_map));
    }

    // Standard Chat Completions SSE path.
    match parse_sse_to_openai_response(raw_sse, fallback_model, now_ms) {
        Ok(None) => ForcedSseOutcome::Error {
            status: HTTP_BAD_GATEWAY,
            message: "Invalid SSE response for non-streaming request".to_string(),
        },
        Err(error) => {
            // Structured error chunks may carry the real upstream status; keep it
            // so the account loop locks/falls back on the right status. Anything
            // outside 400..=599 maps to 502.
            let upstream_status = error.get("status").map(js_to_number).unwrap_or(0.0);
            let status =
                if upstream_status.fract() == 0.0 && (400.0..=599.0).contains(&upstream_status) {
                    upstream_status as u16
                } else {
                    HTTP_BAD_GATEWAY
                };
            let message = error
                .get("message")
                .filter(|v| js_truthy(v))
                .map(js_number_core::js_string)
                .unwrap_or_else(|| "Upstream SSE stream failed".to_string());
            ForcedSseOutcome::Error { status, message }
        }
        Ok(Some(parsed)) => {
            let final_body = if source_format == OPENAI_RESPONSES {
                // Inlined in the source too: `chatCompletionToResponses` is the
                // same body `nonStreamingHandler` builds, with a fixed status.
                // Same body `nonStreamingHandler` builds, with a fixed status
                // (the source inlines it to dodge a circular import).
                translator_openai_core::openai_responses::openai_completion_to_responses(
                    &parsed,
                    custom_tool_names,
                    now_ms,
                    true,
                )
            } else if source_format == CLAUDE {
                openai_completion_to_claude_message(&parsed, now_ms)
            } else {
                parsed
            };
            ForcedSseOutcome::Body(restore(final_body, tool_name_map))
        }
    }
}

/// Integral counts must serialise as integers, not `2.0`.
/// `restoreToolNames(payload, toolNameMap)` — the undo half of the Claude
/// OAuth tool cloaking (`sk-ant-oat` providers rename tools on the request, so
/// the response must put the client's own names back).
///
/// The source calls it at each of `sseToJsonHandler.js`'s three success exits;
/// applying it once on the way out is observationally identical because every
/// exit returns immediately after. An empty map is the no-op fast path, which is
/// what keeps every non-cloaked provider byte-identical.
fn restore(body: Value, map: &opencode_fingerprint_core::RenameMap) -> Value {
    opencode_fingerprint_core::restore_tool_names(body, map)
}

fn integral(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn cloaked() -> opencode_fingerprint_core::RenameMap {
        vec![
            ("Read_ide".to_string(), "Read".to_string()),
            ("read_ide".to_string(), "read".to_string()),
        ]
    }

    fn responses_sse(name: &str) -> String {
        [
            json!({"type": "response.created", "response": {"id": "resp_c", "created_at": 5}}),
            json!({"type": "response.output_item.done", "output_index": 0,
                   "item": {"type": "function_call", "call_id": "call_c",
                            "name": name, "arguments": "{}"}}),
        ]
        .iter()
        .map(|d| format!("event: {}\ndata: {d}\n\n", d["type"].as_str().unwrap()))
        .collect()
    }

    fn body_of(outcome: ForcedSseOutcome) -> Value {
        match outcome {
            ForcedSseOutcome::Body(v) => v,
            other => panic!("expected a body, got {other:?}"),
        }
    }

    #[test]
    fn a_cloaked_name_is_restored_on_the_chat_completion_branch() {
        let sse = responses_sse("Read_ide");
        let out = body_of(forced_sse_to_json(
            &sse,
            "text/event-stream",
            "mock",
            "openai",
            "openai-responses",
            "m",
            &[],
            &cloaked(),
            NOW,
        ));
        assert_eq!(
            out["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            json!("Read")
        );
    }

    #[test]
    fn an_empty_map_leaves_the_body_untouched() {
        let sse = responses_sse("Read_ide");
        let with_map = body_of(forced_sse_to_json(
            &sse,
            "text/event-stream",
            "mock",
            "openai-responses",
            "openai-responses",
            "m",
            &[],
            &cloaked(),
            NOW,
        ));
        let without_map = body_of(forced_sse_to_json(
            &sse,
            "text/event-stream",
            "mock",
            "openai-responses",
            "openai-responses",
            "m",
            &[],
            &Vec::new(),
            NOW,
        ));
        // The map only changes the name, and only when it is non-empty.
        assert_eq!(with_map["output"][0]["name"], json!("Read"));
        assert_eq!(without_map["output"][0]["name"], json!("Read_ide"));
    }

    #[test]
    fn an_unmapped_name_survives_the_restore() {
        let sse = responses_sse("delete_file");
        let out = body_of(forced_sse_to_json(
            &sse,
            "text/event-stream",
            "mock",
            "openai-responses",
            "openai-responses",
            "m",
            &[],
            &cloaked(),
            NOW,
        ));
        assert_eq!(out["output"][0]["name"], json!("delete_file"));
    }
}
