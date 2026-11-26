//! Port of the Ollama ↔ OpenAI translator pair (ADR-064).
//!
//! | JS | Rust |
//! |---|---|
//! | `request/openai-to-ollama.js` `openaiToOllamaRequest` | [`openai_to_ollama_request`] |
//! | `response/ollama-to-openai.js` `ollamaToOpenAIResponse` | [`ollama_to_openai_response`] |
//! | `response/ollama-to-openai.js` `ollamaBodyToOpenAI` | [`ollama_body_to_openai`] |
//!
//! Ollama is the one upstream that speaks NDJSON rather than SSE, and whose
//! request format is a flat `{model, messages, stream, options}`. Both directions
//! are pure: the clock (`Date.now()`) and the accumulating state are injected,
//! exactly like `stream_lines` (ADR-057).
//!
//! **Not ported here:** the `register(FORMATS.…)` calls — registration is the
//! engine's wiring (`open-sse/translator/index.js`), which is the Fase 5 front
//! door. The functions are the contract; the registry entry is a table row.

use finish_reason_core::to_openai_finish;
use schema_translator::concerns::chunk::{build_chunk, ChunkMeta};
use schema_translator::concerns::image::parse_data_uri;
use schema_translator::concerns::json::safe_parse_json;
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_TOOL};
use serde_json::{json, Map, Value};
use tool_call_core::fallback_tool_call_id;
use usage_core::to_openai_usage;

/// `OPENAI_BLOCK.FUNCTION`.
const OPENAI_BLOCK_FUNCTION: &str = "function";
/// `OPENAI_BLOCK.TEXT`.
const OPENAI_BLOCK_TEXT: &str = "text";
/// `OPENAI_BLOCK.IMAGE_URL`.
const OPENAI_BLOCK_IMAGE_URL: &str = "image_url";
/// `OPENAI_FINISH.TOOL_CALLS`.
const OPENAI_FINISH_TOOL_CALLS: &str = "tool_calls";

// ---------------------------------------------------------------------------
// request: openai → ollama
// ---------------------------------------------------------------------------

/// `openaiToOllamaRequest(model, body, stream)`.
///
/// Key order is the source's construction order — `model`, `messages`, `stream`,
/// then `options` and its fields as they are added, then `tools`,
/// `tool_choice`. A request body is serialised and compared, so this matters.
///
/// `stream` is passed through verbatim (not coerced to bool): the source writes
/// `stream: stream`, so a caller that omits it leaves `undefined`, which drops
/// the key from the JSON. `None` is that case.
pub fn openai_to_ollama_request(model: &Value, body: &Value, stream: Option<&Value>) -> Value {
    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    result.insert(
        "messages".into(),
        normalize_messages(body.get("messages").unwrap_or(&Value::Null)),
    );
    if let Some(stream) = stream {
        result.insert("stream".into(), stream.clone());
    }

    // `options` is created on first use and keeps its insertion order.
    let mut options = Map::new();
    for (from, to) in [
        ("temperature", "temperature"),
        ("max_tokens", "num_predict"),
        ("top_p", "top_p"),
    ] {
        // `body.x !== undefined` — `null` counts as present and is copied.
        if let Some(value) = body.get(from) {
            options.insert(to.into(), value.clone());
        }
    }
    if !options.is_empty() {
        result.insert("options".into(), Value::Object(options));
    }

    // `if (body.tools && Array.isArray(body.tools))`
    if let Some(tools @ Value::Array(_)) = body.get("tools").filter(|v| js_truthy(v)) {
        result.insert("tools".into(), tools.clone());
    }
    if let Some(choice) = body.get("tool_choice").filter(|v| js_truthy(v)) {
        result.insert("tool_choice".into(), choice.clone());
    }

    Value::Object(result)
}

/// `normalizeMessages(messages)`.
///
/// Two passes, and the first pass is the whole point: an OpenAI tool result
/// carries only `tool_call_id`, while Ollama wants `tool_name`. The map from id
/// to name is built from **every** assistant message first, so a tool result may
/// precede its assistant turn in the array and still resolve.
fn normalize_messages(messages: &Value) -> Value {
    let Value::Array(messages) = messages else {
        // `!Array.isArray(messages)` returns the input unchanged (including
        // `undefined`, which drops the key).
        return messages.clone();
    };

    let mut tool_call_map: Vec<(Value, Value)> = Vec::new();
    for msg in messages {
        if msg.get("role").and_then(Value::as_str) != Some(ROLE_ASSISTANT) {
            continue;
        }
        let Some(Value::Array(calls)) = msg.get("tool_calls").filter(|v| js_truthy(v)) else {
            continue;
        };
        for tc in calls {
            let id = tc.get("id").filter(|v| js_truthy(v));
            let name = tc
                .get("function")
                .and_then(|f| f.get("name"))
                .filter(|v| js_truthy(v));
            if let (Some(id), Some(name)) = (id, name) {
                tool_call_map.push((id.clone(), name.clone()));
            }
        }
    }

    let mut result = Vec::new();
    for msg in messages {
        let role = msg.get("role").and_then(Value::as_str);

        // Tool result: OpenAI shape → Ollama `{role, tool_name, content}`.
        if role == Some(ROLE_TOOL) {
            let content = normalize_content(msg.get("content").unwrap_or(&Value::Null));
            if !js_truthy(&content) {
                continue;
            }
            let tool_name = msg
                .get("tool_call_id")
                .and_then(|id| {
                    tool_call_map
                        .iter()
                        .find(|(k, _)| k == id)
                        .map(|(_, v)| v.clone())
                })
                .or_else(|| msg.get("name").filter(|v| js_truthy(v)).cloned())
                .unwrap_or_else(|| json!("unknown_tool"));

            let mut out = Map::new();
            out.insert("role".into(), json!(ROLE_TOOL));
            out.insert("tool_name".into(), tool_name);
            out.insert("content".into(), content);
            result.push(Value::Object(out));
            continue;
        }

        // Assistant turn with tool calls: arguments become parsed JSON.
        if role == Some(ROLE_ASSISTANT) {
            if let Some(Value::Array(calls)) = msg.get("tool_calls").filter(|v| js_truthy(v)) {
                let content = normalize_content(msg.get("content").unwrap_or(&Value::Null));
                let ollama_calls: Vec<Value> = calls
                    .iter()
                    .map(|tc| {
                        let function = tc.get("function");
                        let name = function
                            .and_then(|f| f.get("name"))
                            .cloned()
                            .unwrap_or_else(|| json!(""));
                        let raw_arguments = function.and_then(|f| f.get("arguments"));
                        let arguments = match raw_arguments {
                            // `typeof x === "string" ? safeParseJSON(x || "{}", {}) : x || {}`
                            Some(Value::String(s)) if !s.is_empty() => {
                                safe_parse_json(&json!(s), &json!({}))
                            }
                            Some(Value::String(_)) => safe_parse_json(&json!("{}"), &json!({})),
                            Some(v) if js_truthy(v) => v.clone(),
                            _ => json!({}),
                        };
                        let index = tc
                            .get("index")
                            .filter(|v| js_truthy(v))
                            .cloned()
                            .unwrap_or_else(|| json!(0));
                        json!({
                            "type": OPENAI_BLOCK_FUNCTION,
                            "function": {
                                "index": index,
                                "name": name,
                                "arguments": arguments,
                            },
                        })
                    })
                    .collect();

                let mut out = Map::new();
                out.insert("role".into(), json!(ROLE_ASSISTANT));
                out.insert("content".into(), content);
                out.insert("tool_calls".into(), Value::Array(ollama_calls));
                result.push(Value::Object(out));
                continue;
            }
        }

        // Ordinary message.
        let content = normalize_content(msg.get("content").unwrap_or(&Value::Null));
        let images = extract_images_from_content(msg.get("content").unwrap_or(&Value::Null));

        // `if (!content && role !== "assistant") continue;`
        if !js_truthy(&content) && role != Some(ROLE_ASSISTANT) {
            continue;
        }

        let mut out = Map::new();
        out.insert(
            "role".into(),
            msg.get("role").cloned().unwrap_or(Value::Null),
        );
        out.insert("content".into(), content);
        if !images.is_empty() {
            out.insert("images".into(), Value::Array(images));
        }
        result.push(Value::Object(out));
    }

    Value::Array(result)
}

/// `normalizeContent(content)` — Ollama only accepts a string.
///
/// Text blocks are joined with `"\n"` (not `""`), and a block whose `text` is
/// falsy is dropped before the join, so `["a", "", "b"]` yields `"a\n\nb"` only
/// if the empty block passes the filter — it does not, giving `"a\nb"`.
fn normalize_content(content: &Value) -> Value {
    match content {
        Value::String(s) => Value::String(s.clone()),
        Value::Array(blocks) => {
            let parts: Vec<String> = blocks
                .iter()
                .filter(|block| {
                    block.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT)
                        && block.get("text").is_some_and(js_truthy)
                })
                .map(|block| js_number_core::js_string(block.get("text").expect("filtered")))
                .collect();
            let joined = parts.join("\n");
            Value::String(if joined.is_empty() {
                // `textParts.join("\n") || ""`
                String::new()
            } else {
                joined
            })
        }
        _ => Value::String(String::new()),
    }
}

/// `extractImagesFromContent(content)` — raw base64 from `data:` URLs only.
fn extract_images_from_content(content: &Value) -> Vec<Value> {
    let Value::Array(blocks) = content else {
        return Vec::new();
    };
    let mut images = Vec::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some(OPENAI_BLOCK_IMAGE_URL) {
            continue;
        }
        let url = match block.get("image_url") {
            // `typeof block.image_url === "string" ? block.image_url : block.image_url?.url`
            Some(Value::String(s)) => Some(s.as_str()),
            Some(other) => other.get("url").and_then(Value::as_str),
            None => None,
        };
        let Some(url) = url.filter(|u| !u.is_empty()) else {
            continue;
        };
        if let Some((_mime, base64)) = parse_data_uri(Some(url)) {
            images.push(Value::String(base64));
        }
    }
    images
}

// ---------------------------------------------------------------------------
// response: ollama → openai
// ---------------------------------------------------------------------------

/// The per-stream state `ollamaToOpenAIResponse` keeps.
#[derive(Debug, Default, Clone)]
pub struct OllamaResponseState {
    /// `state.ollama` — id/created/model, fixed on the first chunk.
    pub ollama: Option<OllamaMeta>,
    pub accumulated_content: String,
    pub accumulated_thinking: String,
    pub had_tool_calls: bool,
    /// `state.model` — the fallback model when the chunk carries none.
    pub model: Option<Value>,
}

/// `state.ollama`.
#[derive(Debug, Clone, PartialEq)]
pub struct OllamaMeta {
    pub id: String,
    pub created: Value,
    pub model: Value,
}

/// `Math.floor(Date.now() / 1000)` for the injected clock.
fn created_seconds(now_ms: i64) -> Value {
    Value::from(now_ms.div_euclid(1000))
}

/// `ollamaToOpenAIResponse(chunk, state)`.
///
/// Returns `None` for a falsy chunk, a chunk without `message`, and a chunk
/// whose content, thinking and tool calls are all empty — the source's three
/// `return null` exits.
pub fn ollama_to_openai_response(
    chunk: &Value,
    state: &mut OllamaResponseState,
    now_ms: i64,
) -> Option<Value> {
    if !is_object_like(chunk) || !js_truthy(chunk) {
        return None;
    }

    if state.ollama.is_none() {
        state.ollama = Some(OllamaMeta {
            id: format!("chatcmpl-{now_ms}"),
            created: created_seconds(now_ms),
            model: chunk
                .get("model")
                .filter(|v| js_truthy(v))
                .cloned()
                .or_else(|| state.model.clone())
                .unwrap_or(Value::Null),
        });
    }
    let meta = state.ollama.clone().expect("set above");

    // Final chunk.
    if chunk.get("done").is_some_and(js_truthy) {
        let usage = to_openai_usage(chunk, "ollama");
        let mut finish_reason =
            to_openai_finish(chunk.get("done_reason"), &json!("ollama")).unwrap_or(Value::Null);
        let done_reason_is_tool_calls = chunk
            .get("done_reason")
            .and_then(Value::as_str)
            .is_some_and(|r| r == OPENAI_FINISH_TOOL_CALLS);
        if done_reason_is_tool_calls || state.had_tool_calls {
            finish_reason = json!(OPENAI_FINISH_TOOL_CALLS);
        }

        let mut out = build_chunk(
            ChunkMeta {
                id: &Value::String(meta.id),
                created: &meta.created,
                model: &meta.model,
            },
            &json!({}),
            Some(&finish_reason),
        );
        // `doneChunk.usage = usage` — assigned even when `usage` is null.
        out.as_object_mut()
            .expect("object")
            .insert("usage".into(), usage.unwrap_or(Value::Null));
        return Some(out);
    }

    let message = chunk.get("message").filter(|v| js_truthy(v))?;
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let thinking = message
        .get("thinking")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default();
    let tool_calls: Option<Vec<Value>> = match message.get("tool_calls") {
        Some(Value::Array(items)) => Some(items.clone()),
        _ => None,
    };

    if content.is_empty() && thinking.is_empty() && tool_calls.is_none() {
        return None;
    }

    if !content.is_empty() {
        state.accumulated_content.push_str(&content);
    }
    if !thinking.is_empty() {
        state.accumulated_thinking.push_str(&thinking);
    }

    // `delta` is built in source order: content, reasoning_content, tool_calls.
    let mut delta = Map::new();
    if !content.is_empty() {
        delta.insert("content".into(), Value::String(content));
    }
    if !thinking.is_empty() {
        delta.insert("reasoning_content".into(), Value::String(thinking));
    }
    if let Some(calls) = tool_calls {
        state.had_tool_calls = true;
        delta.insert(
            "tool_calls".into(),
            Value::Array(convert_tool_calls(&calls, now_ms)),
        );
    }

    Some(build_chunk(
        ChunkMeta {
            id: &Value::String(meta.id),
            created: &meta.created,
            model: &meta.model,
        },
        &Value::Object(delta),
        None,
    ))
}

/// `convertToolCalls(toolCalls)` — Ollama's flat shape to OpenAI's.
///
/// `index: tc.function?.index ?? i` keeps a literal `0` (nullish, not falsy),
/// and `arguments` is re-serialised only when it is not already a string.
pub fn convert_tool_calls(tool_calls: &[Value], now_ms: i64) -> Vec<Value> {
    tool_calls
        .iter()
        .enumerate()
        .map(|(i, tc)| {
            let function = tc.get("function");
            let index = function
                .and_then(|f| f.get("index"))
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| Value::from(i as i64));
            let id = tc
                .get("id")
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| {
                    Value::String(fallback_tool_call_id(Some(&Value::from(i as i64)), now_ms))
                });
            let name = function
                .and_then(|f| f.get("name"))
                .filter(|v| js_truthy(v))
                .cloned()
                .unwrap_or_else(|| json!(""));
            let arguments = match function.and_then(|f| f.get("arguments")) {
                Some(Value::String(s)) => Value::String(s.clone()),
                // `JSON.stringify(tc.function?.arguments || {})`
                Some(v) if js_truthy(v) => Value::String(js_number_core::js_json_stringify(v)),
                _ => Value::String("{}".into()),
            };
            json!({
                "index": index,
                "id": id,
                "type": OPENAI_BLOCK_FUNCTION,
                "function": { "name": name, "arguments": arguments },
            })
        })
        .collect()
}

/// `ollamaBodyToOpenAI(body)` — the non-streaming response.
pub fn ollama_body_to_openai(body: &Value, now_ms: i64) -> Value {
    let msg = body
        .get("message")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let content = msg.get("content").filter(|v| js_truthy(v)).cloned();
    let thinking = msg.get("thinking").filter(|v| js_truthy(v)).cloned();
    let tool_calls = match msg.get("tool_calls") {
        Some(v @ Value::Array(_)) => v.clone(),
        _ => json!([]),
    };
    let calls: Vec<Value> = tool_calls.as_array().cloned().unwrap_or_default();

    let mut message = Map::new();
    message.insert("role".into(), json!(ROLE_ASSISTANT));
    if let Some(content) = content {
        message.insert("content".into(), content);
    }
    if let Some(thinking) = thinking {
        message.insert("reasoning_content".into(), thinking);
    }
    if !calls.is_empty() {
        message.insert(
            "tool_calls".into(),
            Value::Array(convert_tool_calls(&calls, now_ms)),
        );
    }
    // `if (!message.content && !message.tool_calls) message.content = ""`
    if !message.get("content").is_some_and(js_truthy) && message.get("tool_calls").is_none() {
        message.insert("content".into(), json!(""));
    }

    let mut finish_reason =
        to_openai_finish(body.get("done_reason"), &json!("ollama")).unwrap_or(Value::Null);
    if !calls.is_empty() {
        finish_reason = json!(OPENAI_FINISH_TOOL_CALLS);
    }

    json!({
        "id": format!("chatcmpl-{now_ms}"),
        "object": "chat.completion",
        "created": created_seconds(now_ms),
        "model": body.get("model").filter(|v| js_truthy(v)).cloned().unwrap_or_else(|| json!("ollama")),
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": finish_reason,
        }],
        "usage": to_openai_usage(body, "ollama").unwrap_or(Value::Null),
    })
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_object_like(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    #[test]
    fn request_key_order_and_options() {
        let out = openai_to_ollama_request(
            &json!("m"),
            &json!({"messages": [], "temperature": null, "max_tokens": 5}),
            Some(&json!(true)),
        );
        // A `null` temperature is copied (`!== undefined`), `max_tokens` renames.
        assert_eq!(
            out,
            json!({"model": "m", "messages": [], "stream": true,
                   "options": {"temperature": null, "num_predict": 5}})
        );
    }

    #[test]
    fn tool_name_is_resolved_from_a_later_assistant_turn() {
        // The name map is built in a first pass over the whole array, so a tool
        // result before its assistant message still resolves.
        let out = openai_to_ollama_request(
            &json!("m"),
            &json!({"messages": [
                {"role": "assistant", "content": "x", "tool_calls": [{"id": "c1", "function": {"name": "read", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "r"},
            ]}),
            None,
        );
        assert_eq!(out["messages"][1]["tool_name"], json!("read"));
        // `stream: undefined` drops the key rather than writing `null`.
        assert!(out.get("stream").is_none());
    }

    #[test]
    fn empty_tool_content_is_dropped_and_missing_name_defaults() {
        let out = openai_to_ollama_request(
            &json!("m"),
            &json!({"messages": [
                {"role": "tool", "content": ""},
                {"role": "tool", "content": "kept"},
            ]}),
            None,
        );
        assert_eq!(out["messages"].as_array().expect("array").len(), 1);
        assert_eq!(out["messages"][0]["tool_name"], json!("unknown_tool"));
    }

    #[test]
    fn response_state_is_lazily_initialised_from_the_first_chunk() {
        let mut state = OllamaResponseState::default();
        let first = ollama_to_openai_response(
            &json!({"model": "om", "message": {"content": "a"}}),
            &mut state,
            NOW,
        )
        .expect("chunk");
        assert_eq!(first["id"], json!(format!("chatcmpl-{NOW}")));
        assert_eq!(first["created"], json!(1_700_000_000));
        assert_eq!(first["model"], json!("om"));

        // A later chunk without `model` keeps the first one.
        let second =
            ollama_to_openai_response(&json!({"message": {"content": "b"}}), &mut state, NOW)
                .expect("chunk");
        assert_eq!(second["model"], json!("om"));
        assert_eq!(state.accumulated_content, "ab");
    }

    #[test]
    fn done_chunk_overrides_finish_reason_when_tools_were_seen() {
        let mut state = OllamaResponseState::default();
        ollama_to_openai_response(
            &json!({"model": "m", "message": {"tool_calls": [{"function": {"name": "f"}}]}}),
            &mut state,
            NOW,
        );
        let done = ollama_to_openai_response(
            &json!({"done": true, "done_reason": "stop"}),
            &mut state,
            NOW,
        )
        .expect("done");
        assert_eq!(done["choices"][0]["finish_reason"], json!("tool_calls"));
        // Ollama's extractor always answers zeros for a chunk without counts
        // (`toOpenAIUsage({done:true}, "ollama")` is `{0,0,0}` in the source).
        assert_eq!(
            done["usage"],
            json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0})
        );
    }

    #[test]
    fn body_always_has_a_content_key() {
        let out = ollama_body_to_openai(&json!({"message": {}}), NOW);
        assert_eq!(
            out["choices"][0]["message"],
            json!({"role": "assistant", "content": ""})
        );
        assert_eq!(out["model"], json!("ollama"));
        assert_eq!(
            out["usage"],
            json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0})
        );
    }
}
