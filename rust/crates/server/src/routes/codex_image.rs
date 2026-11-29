//! `open-sse/handlers/imageProviders/codex.js` — Codex OAuth image generation.
//!
//! | JS | Rust |
//! |---|---|
//! | `resolveChatgptPlanType` / `canUseCredentials` | [`resolve_chatgpt_plan_type`] / [`can_use_credentials`] |
//! | `buildUrl` + `buildBody` (native / Responses) | [`plan_transport`] |
//! | `buildFallbackBody` (`gpt-6-sol` → `gpt-5.6-terra`) | [`build_fallback_body`] |
//! | `parseStream` + `buildSseResponse` | [`parse_stream`] / [`build_sse_response`] |
//!
//! # Security notes
//!
//! * Every upstream URL comes from the provider registry (or its fixed default);
//!   nothing from the request body reaches the URL.
//! * Reference images stay inside the JSON body and are never fetched server-side.
//! * Tokens, account ids, and plan claims come from stored connection metadata
//!   and are never echoed in responses, errors, or logs.

use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde_json::{json, Map, Value};

use crate::routes::media_v1::{error_response, ImageFailure, ImageTransport};
use crate::state::AppState;

const FALLBACK_RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const FALLBACK_IMAGES_GENERATIONS_URL: &str =
    "https://chatgpt.com/backend-api/codex/images/generations";
const FALLBACK_CLI_VERSION: &str = "0.167.1";

pub const ORIGINATOR: &str = "codex_cli_rs";
const MODEL_SUFFIX: &str = "-image";
const REF_DETAIL: &str = "high";
const IMAGES_MAIN_MODEL: &str = "gpt-6-sol";
const IMAGES_FALLBACK_MAIN_MODEL: &str = "gpt-5.6-terra";

const TOOL_IMAGE_MODELS: [&str; 7] = [
    "gpt-image-1.5",
    "gpt-image-2",
    "gpt-image-2.5",
    "gpt-image-2.5-flare",
    "gpt-image-2.5-sunburst",
    "gpt-image-2.6-flare",
    "gpt-image-2.6-sunburst",
];

fn cli_version() -> String {
    provider_registry::provider_config("codex")
        .and_then(|c| {
            c.get("cliVersion")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| FALLBACK_CLI_VERSION.to_string())
}

pub fn responses_url() -> String {
    provider_registry::base_url("codex").unwrap_or_else(|| FALLBACK_RESPONSES_URL.to_string())
}

pub fn images_generations_url() -> String {
    provider_registry::media_config("codex")
        .and_then(|m| {
            m.pointer("/imageConfig/baseUrl")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| FALLBACK_IMAGES_GENERATIONS_URL.to_string())
}

pub fn images_edits_url() -> String {
    let gens = images_generations_url();
    if let Some(prefix) = gens.strip_suffix("/generations") {
        format!("{prefix}/edits")
    } else {
        gens
    }
}

fn is_tool_model(model: &str) -> bool {
    TOOL_IMAGE_MODELS.contains(&model)
}

fn openai_auth_claims(token: &str) -> Option<Value> {
    if token.split('.').count() != 3 {
        return None;
    }
    let payload = crate::routes::oauth::jwt_payload(token)?;
    payload.get("https://api.openai.com/auth").cloned()
}

pub fn decode_account_id(id_token: &str) -> Option<String> {
    openai_auth_claims(id_token)?
        .get("chatgpt_account_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// `resolveChatgptPlanType(creds)` — live token claims first, stored value last.
pub fn resolve_chatgpt_plan_type(creds: &Value) -> Option<String> {
    let claim = |key: &str| {
        creds
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .and_then(openai_auth_claims)
            .and_then(|auth| {
                auth.get("chatgpt_plan_type")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            })
    };
    claim("accessToken")
        .or_else(|| claim("idToken"))
        .or_else(|| {
            creds
                .pointer("/providerSpecificData/chatgptPlanType")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
        })
}

/// `canUseCredentials(creds)` — ChatGPT Free accounts lack the image tool upstream.
pub fn can_use_credentials(creds: &Value) -> bool {
    resolve_chatgpt_plan_type(creds).as_deref() != Some("free")
}

fn strip_image_suffix(model: &str) -> &str {
    model.strip_suffix(MODEL_SUFFIX).unwrap_or(model)
}

fn resolve_models(model: &str) -> (String, Option<String>) {
    if is_tool_model(model) {
        (IMAGES_MAIN_MODEL.to_string(), Some(model.to_string()))
    } else {
        (strip_image_suffix(model).to_string(), None)
    }
}

fn has_image_refs(body: &Value) -> bool {
    body.get("image").is_some_and(db_repos::js_truthy)
        || body
            .get("images")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty())
}

pub fn has_native_output_controls(model: &str, body: &Value) -> bool {
    let n_ok = match body.get("n") {
        None | Some(Value::Null) => true,
        Some(Value::Number(n)) => n.as_f64() == Some(1.0),
        Some(_) => false,
    };
    let size_ok = match body.get("size") {
        None | Some(Value::Null) => true,
        Some(v) => !db_repos::js_truthy(v) || v.as_str() == Some("auto"),
    };
    let format_ok = match body.get("output_format") {
        None | Some(Value::Null) => true,
        Some(v) => {
            !db_repos::js_truthy(v) || v.as_str().is_some_and(|f| f.eq_ignore_ascii_case("png"))
        }
    };
    let background_ok = match body.get("background") {
        None | Some(Value::Null) => true,
        Some(v) => !db_repos::js_truthy(v) || matches!(v.as_str(), Some("auto" | "opaque")),
    };
    let quality_ok = match body.get("quality") {
        None | Some(Value::Null) => true,
        Some(v) => {
            !db_repos::js_truthy(v)
                || matches!(v.as_str(), Some("auto" | "low" | "medium" | "high"))
        }
    };
    let compression_ok = body.get("output_compression").is_none_or(Value::is_null);

    is_tool_model(model)
        && n_ok
        && size_ok
        && format_ok
        && background_ok
        && quality_ok
        && compression_ok
}

pub fn should_use_native_generation(model: &str, body: &Value) -> bool {
    !has_image_refs(body) && has_native_output_controls(model, body)
}

pub fn should_use_native_edit(model: &str, body: &Value) -> bool {
    has_image_refs(body) && has_native_output_controls(model, body)
}

fn to_data_url(input: &Value) -> Option<String> {
    let text = input.as_str()?;
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("data:image/")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return Some(text.to_string());
    }
    Some(format!("data:image/png;base64,{text}"))
}

fn collect_image_refs(body: &Value) -> Vec<String> {
    let mut refs = Vec::new();
    if let Some(items) = body.get("images").and_then(Value::as_array) {
        for item in items {
            if let Some(url) = to_data_url(item) {
                refs.push(url);
            }
        }
    }
    if let Some(url) = to_data_url(body.get("image").unwrap_or(&Value::Null)) {
        refs.push(url);
    }
    refs
}

fn build_content(prompt: &str, refs: &[String], detail: &str) -> Value {
    let mut content = Vec::new();
    for (index, url) in refs.iter().enumerate() {
        content.push(
            json!({"type": "input_text", "text": format!("<image name=image{}>", index + 1)}),
        );
        content.push(json!({"type": "input_image", "image_url": url, "detail": detail}));
        content.push(json!({"type": "input_text", "text": "</image>"}));
    }
    content.push(json!({"type": "input_text", "text": prompt}));
    Value::Array(content)
}

fn native_str_field(body: &Value, key: &str, default: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

fn native_generation_body(model: &str, body: &Value) -> Value {
    json!({
        "model": model,
        "prompt": body.get("prompt").cloned().unwrap_or(Value::Null),
        "n": 1,
        "size": "auto",
        "quality": native_str_field(body, "quality", "auto"),
        "background": native_str_field(body, "background", "auto"),
        "output_format": "png",
    })
}

fn native_edit_body(model: &str, body: &Value) -> Value {
    let images: Vec<Value> = collect_image_refs(body)
        .into_iter()
        .map(|url| json!({"image_url": url}))
        .collect();
    json!({
        "model": model,
        "prompt": body.get("prompt").cloned().unwrap_or(Value::Null),
        "images": images,
        "n": 1,
        "size": "auto",
        "quality": native_str_field(body, "quality", "auto"),
        "background": native_str_field(body, "background", "auto"),
    })
}

pub fn build_body(model: &str, body: &Value) -> Value {
    if should_use_native_generation(model, body) {
        return native_generation_body(model, body);
    }
    if should_use_native_edit(model, body) {
        return native_edit_body(model, body);
    }

    let refs = collect_image_refs(body);
    let detail = body
        .get("image_detail")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(REF_DETAIL);
    let (responses_model, tool_model) = resolve_models(model);
    let output_format = body
        .get("output_format")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| "png".to_string());

    let mut tool = Map::new();
    tool.insert("type".into(), json!("image_generation"));
    tool.insert("output_format".into(), json!(output_format));
    if let Some(tool_model) = &tool_model {
        tool.insert(
            "action".into(),
            json!(if refs.is_empty() { "generate" } else { "edit" }),
        );
        tool.insert("model".into(), json!(tool_model));
    }
    for key in ["size", "quality", "background"] {
        if let Some(value) = body
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            tool.insert(key.into(), json!(value));
        }
    }

    json!({
        "model": responses_model,
        "instructions": "",
        "input": [{
            "type": "message",
            "role": "user",
            "content": build_content(
                body.get("prompt").and_then(Value::as_str).unwrap_or(""),
                &refs,
                detail,
            ),
        }],
        "tools": [Value::Object(tool)],
        "tool_choice": match &tool_model {
            Some(_) => json!({"type": "image_generation"}),
            None => json!("auto"),
        },
        "parallel_tool_calls": false,
        "prompt_cache_key": db_repos::new_id(),
        "stream": true,
        "store": false,
        "reasoning": Value::Null,
    })
}

/// `buildFallbackBody(requestBody, status, errorText)` — only retries hosted
/// `gpt-image-*` requests once on `gpt-5.6-terra` when the account rejects `gpt-6-sol`.
pub fn build_fallback_body(request_body: &Value, status: u16, error_text: &str) -> Option<Value> {
    let hosted = request_body.get("model").and_then(Value::as_str) == Some(IMAGES_MAIN_MODEL)
        && request_body
            .pointer("/tools/0/model")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty());
    if status != 400 || !hosted {
        return None;
    }
    if !error_text
        .to_ascii_lowercase()
        .contains("model is not supported when using codex")
    {
        return None;
    }
    let mut next = request_body.clone();
    next["model"] = json!(IMAGES_FALLBACK_MAIN_MODEL);
    Some(next)
}

pub fn headers(creds: &Value, request_body: &Value) -> Vec<(String, String)> {
    let is_native = request_body.get("prompt").is_some_and(db_repos::js_truthy)
        && !request_body.get("input").is_some_and(db_repos::js_truthy);
    let accept = if is_native {
        "application/json"
    } else {
        "text/event-stream, application/json"
    };
    let account_id = creds
        .pointer("/providerSpecificData/chatgptAccountId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            creds
                .get("idToken")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .and_then(decode_account_id)
        })
        .unwrap_or_default();
    let access_token = creds
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("");
    let version = cli_version();
    vec![
        ("accept".into(), accept.into()),
        ("authorization".into(), format!("Bearer {access_token}")),
        ("chatgpt-account-id".into(), account_id),
        ("content-type".into(), "application/json".into()),
        ("originator".into(), ORIGINATOR.into()),
        ("session_id".into(), db_repos::new_id()),
        ("user-agent".into(), format!("codex_cli_rs/{version}")),
        ("version".into(), version),
        ("x-client-request-id".into(), db_repos::new_id()),
    ]
}

pub struct CodexAttempt {
    pub url: String,
    pub body: Value,
    pub native: bool,
}

pub fn plan_transport(model: &str, body: &Value) -> CodexAttempt {
    if should_use_native_generation(model, body) {
        CodexAttempt {
            url: images_generations_url(),
            body: native_generation_body(model, body),
            native: true,
        }
    } else if should_use_native_edit(model, body) {
        CodexAttempt {
            url: images_edits_url(),
            body: native_edit_body(model, body),
            native: true,
        }
    } else {
        CodexAttempt {
            url: responses_url(),
            body: build_body(model, body),
            native: false,
        }
    }
}

pub fn transport_of(attempt: &CodexAttempt) -> ImageTransport {
    if attempt.native {
        ImageTransport::JsonBody
    } else {
        ImageTransport::EventStream
    }
}

pub fn normalize_responses_usage(raw: &Value) -> Option<Value> {
    if !raw.is_object() {
        return None;
    }
    let as_safe = |v: Option<&Value>| v.and_then(Value::as_i64).filter(|n| *n >= 0);
    let input = as_safe(raw.get("input_tokens").or_else(|| raw.get("prompt_tokens")))?;
    let output = as_safe(
        raw.get("output_tokens")
            .or_else(|| raw.get("completion_tokens")),
    )?;
    let total = raw
        .get("total_tokens")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .unwrap_or(input + output);
    let mut usage = json!({
        "prompt_tokens": input,
        "completion_tokens": output,
        "total_tokens": total,
    });
    if let Some(cached) = raw
        .pointer("/input_tokens_details/cached_tokens")
        .or_else(|| raw.pointer("/prompt_tokens_details/cached_tokens"))
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
    {
        usage["cached_tokens"] = json!(cached);
    }
    if let Some(reasoning) = raw
        .pointer("/output_tokens_details/reasoning_tokens")
        .or_else(|| raw.pointer("/completion_tokens_details/reasoning_tokens"))
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
    {
        usage["reasoning_tokens"] = json!(reasoning);
    }
    Some(usage)
}

#[derive(Debug, Clone)]
pub struct StreamErrorDetail {
    pub message: String,
    pub code: Option<String>,
    pub error_type: Option<String>,
    pub param: Option<String>,
}

impl StreamErrorDetail {
    fn plain(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: None,
            error_type: None,
            param: None,
        }
    }

    fn from_upstream(data: &Value, event: &str) -> Self {
        let source = if data.get("error").is_some_and(|v| !v.is_null()) {
            data.get("error").cloned().unwrap_or(Value::Null)
        } else if data
            .pointer("/response/error")
            .is_some_and(|v| !v.is_null())
        {
            data.pointer("/response/error")
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            data.clone()
        };
        let message = source
            .get("message")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| format!("Codex upstream failed ({event})"));
        let str_opt = |key: &str| source.get(key).and_then(Value::as_str).map(String::from);
        Self {
            message,
            code: str_opt("code"),
            error_type: str_opt("type"),
            param: str_opt("param"),
        }
    }

    fn to_sse_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("message".into(), json!(self.message));
        if let Some(code) = &self.code {
            obj.insert("code".into(), json!(code));
        }
        if let Some(ty) = &self.error_type {
            obj.insert("type".into(), json!(ty));
        }
        if let Some(param) = &self.param {
            obj.insert("param".into(), json!(param));
        }
        Value::Object(obj)
    }
}

pub struct StreamResult {
    pub image_b64: Option<String>,
    pub usage: Option<Value>,
    pub error: Option<StreamErrorDetail>,
}

fn extract_stream_error(data: &Value) -> Option<String> {
    if let Some(text) = data.as_str() {
        return Some(text.to_string());
    }
    for pointer in [
        "/error/message",
        "/response/error/message",
        "/item/error/message",
        "/response/status_details/error/message",
    ] {
        if let Some(message) = data.pointer(pointer).and_then(Value::as_str) {
            return Some(message.to_string());
        }
    }
    if let Some(message) = data.get("error").and_then(Value::as_str) {
        return Some(message.to_string());
    }
    data.get("message")
        .and_then(Value::as_str)
        .map(String::from)
}

enum ParsedEvent {
    Progress { stage: String, bytes_received: u64 },
    PartialImage { b64_json: String, index: Value },
}

/// Incrementally drive a `/responses` SSE body, forwarding `progress` and
/// `partial_image` callbacks live as each SSE event arrives.
async fn parse_stream_with(
    res: reqwest::Response,
    mut on_event: impl FnMut(ParsedEvent),
) -> StreamResult {
    let mut buffer = String::new();
    let mut image_b64: Option<String> = None;
    let mut upstream_error: Option<StreamErrorDetail> = None;
    let mut assistant_text = String::new();
    let mut bytes_received: u64 = 0;
    let mut last_progress = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    let mut usage: Option<Value> = None;

    let mut stream = res.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return StreamResult {
                image_b64,
                usage,
                error: Some(StreamErrorDetail::plain("Stream read failed")),
            };
        };
        bytes_received += chunk.len() as u64;
        let text = String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
        buffer.push_str(&text);

        while let Some(sep) = buffer.find("\n\n") {
            let block = buffer[..sep].to_string();
            buffer.drain(..sep + 2);

            let mut event_name: Option<String> = None;
            let mut data_str = String::new();
            for line in block.split('\n') {
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = Some(rest.trim().to_string());
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_str.push_str(rest.trim());
                }
            }
            let Some(event_name) = event_name else {
                continue;
            };

            if last_progress.elapsed() > Duration::from_millis(200) {
                last_progress = Instant::now();
                on_event(ParsedEvent::Progress {
                    stage: event_name.clone(),
                    bytes_received,
                });
            }

            if (event_name == "error" || event_name == "response.failed") && !data_str.is_empty() {
                let data: Value = serde_json::from_str(&data_str).unwrap_or(Value::Null);
                return StreamResult {
                    image_b64,
                    usage,
                    error: Some(StreamErrorDetail::from_upstream(&data, &event_name)),
                };
            }

            if event_name == "response.image_generation_call.partial_image" && !data_str.is_empty()
            {
                if let Ok(data) = serde_json::from_str::<Value>(&data_str) {
                    if let Some(b64) = data.get("partial_image_b64").and_then(Value::as_str) {
                        if !b64.is_empty() {
                            let index = data
                                .get("partial_image_index")
                                .cloned()
                                .unwrap_or(Value::Null);
                            on_event(ParsedEvent::PartialImage {
                                b64_json: b64.to_string(),
                                index,
                            });
                        }
                    }
                }
            }

            if event_name == "response.output_text.delta" && !data_str.is_empty() {
                if let Ok(data) = serde_json::from_str::<Value>(&data_str) {
                    if let Some(delta) = data.get("delta").and_then(Value::as_str) {
                        assistant_text.push_str(delta);
                    }
                }
            }

            if event_name == "response.output_item.done" && !data_str.is_empty() {
                if let Ok(data) = serde_json::from_str::<Value>(&data_str) {
                    let item = data.get("item").cloned().unwrap_or(Value::Null);
                    match item.get("type").and_then(Value::as_str) {
                        Some("image_generation_call") => {
                            if let Some(result) = item
                                .get("result")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                image_b64 = Some(result.to_string());
                            } else if let Some(msg) = extract_stream_error(&item) {
                                upstream_error = Some(StreamErrorDetail::plain(msg));
                            }
                        }
                        Some("message") => {
                            let text = item
                                .get("content")
                                .and_then(Value::as_array)
                                .map(|parts| {
                                    parts
                                        .iter()
                                        .filter_map(|part| {
                                            part.as_str().map(String::from).or_else(|| {
                                                part.get("text")
                                                    .or_else(|| part.get("output_text"))
                                                    .and_then(Value::as_str)
                                                    .map(String::from)
                                            })
                                        })
                                        .collect::<Vec<_>>()
                                        .join(" ")
                                })
                                .filter(|s| !s.is_empty());
                            if let Some(text) = text {
                                assistant_text = text;
                            }
                        }
                        _ => {}
                    }
                }
            }

            if (event_name == "response.completed" || event_name == "response.done")
                && !data_str.is_empty()
            {
                if let Ok(data) = serde_json::from_str::<Value>(&data_str) {
                    let raw_usage = data
                        .pointer("/response/usage")
                        .or_else(|| data.get("usage"))
                        .cloned();
                    if let Some(parsed) = raw_usage.as_ref().and_then(normalize_responses_usage) {
                        usage = Some(parsed);
                    }
                    let output = data
                        .pointer("/response/output")
                        .or_else(|| data.get("output"))
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for item in &output {
                        if item.get("type").and_then(Value::as_str) == Some("image_generation_call")
                        {
                            if let Some(result) = item
                                .get("result")
                                .and_then(Value::as_str)
                                .filter(|s| !s.is_empty())
                            {
                                image_b64 = Some(result.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    if image_b64.is_none() && upstream_error.is_none() && !assistant_text.trim().is_empty() {
        let trimmed: String = assistant_text.trim().chars().take(300).collect();
        upstream_error = Some(StreamErrorDetail::plain(format!(
            "Codex returned text instead of an image: \"{trimmed}\""
        )));
    }

    StreamResult {
        image_b64,
        usage,
        error: upstream_error,
    }
}

pub async fn parse_stream(res: reqwest::Response) -> StreamResult {
    parse_stream_with(res, |_| {}).await
}

pub fn sse_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("Content-Type", "text/event-stream"),
        ("Cache-Control", "no-cache, no-transform"),
        ("Connection", "keep-alive"),
        ("X-Accel-Buffering", "no"),
        ("Access-Control-Allow-Origin", "*"),
    ]
}

fn sse_frame(event: &str, data: &Value) -> Bytes {
    Bytes::from(format!("event: {event}\ndata: {data}\n\n"))
}

pub fn native_sse_response(result: &Value) -> Response {
    let body = format!("event: done\ndata: {result}\n\n");
    let mut res = (axum::http::StatusCode::OK, body).into_response();
    for (name, value) in [
        ("Content-Type", "text/event-stream"),
        ("Cache-Control", "no-cache, no-transform"),
        ("Access-Control-Allow-Origin", "*"),
    ] {
        res.headers_mut().insert(
            axum::http::HeaderName::try_from(name).unwrap(),
            value.parse().unwrap(),
        );
    }
    res
}

pub struct SsePipe {
    pub state: std::sync::Arc<AppState>,
    pub provider: String,
    pub model: String,
    pub connection_id: Option<String>,
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
}

/// Live-stream `progress`, `partial_image`, `done`, and `error` SSE frames to
/// the client while the upstream `/responses` call generates the image.
pub fn build_sse_response(pipe: SsePipe, res: reqwest::Response) -> Response {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Bytes>();

    tokio::spawn(async move {
        let result = parse_stream_with(res, |ev| {
            let frame = match ev {
                ParsedEvent::Progress {
                    stage,
                    bytes_received,
                } => sse_frame(
                    "progress",
                    &json!({"stage": stage, "bytesReceived": bytes_received}),
                ),
                ParsedEvent::PartialImage { b64_json, index } => sse_frame(
                    "partial_image",
                    &json!({"b64_json": b64_json, "index": index}),
                ),
            };
            let _ = tx.send(frame);
        })
        .await;

        if let Some(b64) = result.image_b64 {
            if let Some(usage) = &result.usage {
                crate::services::usage_log::record_usage(
                    &pipe.state,
                    &pipe.provider,
                    &pipe.model,
                    pipe.connection_id.as_deref(),
                    pipe.api_key.as_deref(),
                    pipe.endpoint.as_deref(),
                    usage,
                    "success",
                );
            }
            if let Some(id) = pipe.connection_id.as_deref() {
                let conn = crate::chat::accounts::connection_for(&pipe.state.db, id)
                    .unwrap_or(Value::Null);
                let _ = crate::chat::accounts::clear_account_error(
                    &pipe.state,
                    Some(id),
                    &conn,
                    Some(&pipe.model),
                );
            }
            let created = chrono::Utc::now().timestamp();
            let _ = tx.send(sse_frame(
                "done",
                &json!({"created": created, "data": [{"b64_json": b64}]}),
            ));
        } else {
            let detail = result.error.unwrap_or_else(|| {
                StreamErrorDetail::plain(
                    "Codex completed without an image. No upstream image result was provided.",
                )
            });
            let _ = tx.send(sse_frame("error", &detail.to_sse_json()));
        }
    });

    let stream = async_stream::stream! {
        while let Some(chunk) = rx.recv().await {
            yield Ok::<Bytes, std::convert::Infallible>(chunk);
        }
    };

    let mut res = Body::from_stream(stream).into_response();
    for (name, value) in sse_headers() {
        res.headers_mut().insert(
            axum::http::HeaderName::try_from(name).unwrap(),
            value.parse().unwrap(),
        );
    }
    res
}

pub fn native_payload(payload: &Value) -> Result<Value, ImageFailure> {
    let data = payload
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let has_image = data.iter().any(|item| {
        item.get("b64_json")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
            || item
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
    });
    if !has_image {
        let error = payload.get("error").cloned().unwrap_or(Value::Null);
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Codex Images API returned no image.");
        return Err(ImageFailure {
            status: 502,
            message: message.to_string(),
            raw_response: None,
            resets_at_ms: None,
        });
    }
    let created = payload
        .get("created")
        .and_then(Value::as_i64)
        .filter(|c| *c != 0)
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    Ok(json!({"created": created, "data": data}))
}

pub fn failure(status: u16, message: impl Into<String>) -> ImageFailure {
    ImageFailure {
        status,
        message: message.into(),
        raw_response: None,
        resets_at_ms: None,
    }
}

pub fn failure_response(failure: ImageFailure) -> Response {
    if let Some(raw) = failure.raw_response {
        return *raw;
    }
    error_response(
        axum::http::StatusCode::from_u16(failure.status)
            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        &failure.message,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account_token(plan: &str, account: &str) -> String {
        use base64::Engine;
        let payload = json!({
            "https://api.openai.com/auth": {
                "chatgpt_plan_type": plan,
                "chatgpt_account_id": account,
            }
        });
        let encode = |v: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap())
        };
        format!(
            "{}.{}.sig",
            encode(&json!({"alg": "none"})),
            encode(&payload)
        )
    }

    #[test]
    fn plan_type_reads_live_claims_before_the_stored_value() {
        let token = account_token("plus", "acc-1");
        assert_eq!(
            resolve_chatgpt_plan_type(&json!({"accessToken": token})),
            Some("plus".into())
        );
        assert_eq!(
            resolve_chatgpt_plan_type(&json!({"providerSpecificData": {"chatgptPlanType": "pro"}})),
            Some("pro".into())
        );
        assert_eq!(
            resolve_chatgpt_plan_type(&json!({"accessToken": "nope"})),
            None
        );
    }

    #[test]
    fn free_accounts_are_skipped_but_unknown_plans_pass() {
        let free = account_token("free", "acc-2");
        assert!(!can_use_credentials(&json!({"accessToken": free})));
        assert!(can_use_credentials(&json!({})));
    }

    #[test]
    fn native_generation_needs_a_tool_model_and_default_controls() {
        assert!(should_use_native_generation(
            "gpt-image-2",
            &json!({"prompt": "x"})
        ));
        assert!(should_use_native_generation(
            "gpt-image-2",
            &json!({"prompt": "x", "n": 1, "size": "auto", "output_format": "PNG", "quality": "high"})
        ));
        assert!(!should_use_native_generation(
            "gpt-image-2",
            &json!({"n": 2})
        ));
        assert!(!should_use_native_generation(
            "gpt-image-2",
            &json!({"size": "1024x1024"})
        ));
        assert!(!should_use_native_generation(
            "gpt-image-2",
            &json!({"output_format": "webp"})
        ));
        assert!(!should_use_native_generation(
            "gpt-image-2",
            &json!({"quality": "ultra"})
        ));
        assert!(!should_use_native_generation(
            "gpt-image-2",
            &json!({"output_compression": 80})
        ));
        assert!(!should_use_native_generation(
            "gpt-6-sol-image",
            &json!({"prompt": "x"})
        ));
    }

    #[test]
    fn refs_route_to_the_native_edit_endpoint() {
        let body = json!({"prompt": "x", "image": "https://example.com/a.png"});
        assert!(should_use_native_edit("gpt-image-2", &body));
        assert!(!should_use_native_generation("gpt-image-2", &body));
        assert_eq!(plan_transport("gpt-image-2", &body).url, images_edits_url());
        let plain = json!({"prompt": "x"});
        assert_eq!(
            plan_transport("gpt-image-2", &plain).url,
            images_generations_url()
        );
        assert_eq!(
            plan_transport("gpt-6-sol-image", &plain).url,
            responses_url()
        );
    }

    #[test]
    fn hosted_tool_body_matches_the_source() {
        let body = build_body(
            "gpt-image-2.5",
            &json!({
                "prompt": "a cat",
                "images": ["https://example.com/ref.png"],
                "size": "1024x1024",
                "quality": "high"
            }),
        );
        assert_eq!(body["model"], json!(IMAGES_MAIN_MODEL));
        assert_eq!(body["tools"][0]["model"], json!("gpt-image-2.5"));
        assert_eq!(body["tools"][0]["action"], json!("edit"));
        assert_eq!(body["tools"][0]["quality"], json!("high"));
        assert_eq!(body["tool_choice"], json!({"type": "image_generation"}));
        let content = body["input"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["text"], json!("<image name=image1>"));
        assert_eq!(content[1]["type"], json!("input_image"));
        assert_eq!(content[1]["detail"], json!("high"));
        assert_eq!(content[3]["text"], json!("a cat"));
        let virtual_model = build_body("gpt-6-sol-image", &json!({"prompt": "a cat"}));
        assert_eq!(virtual_model["model"], json!("gpt-6-sol"));
        assert_eq!(virtual_model["tool_choice"], json!("auto"));
        assert!(virtual_model["tools"][0].get("model").is_none());
    }

    #[test]
    fn native_bodies_are_stable() {
        let gen = build_body("gpt-image-2", &json!({"prompt": "x", "quality": "low"}));
        assert_eq!(
            gen,
            json!({
                "model": "gpt-image-2",
                "prompt": "x",
                "n": 1,
                "size": "auto",
                "quality": "low",
                "background": "auto",
                "output_format": "png",
            })
        );
        let edit = build_body(
            "gpt-image-2",
            &json!({"prompt": "x", "images": ["abc123"], "background": "opaque"}),
        );
        assert_eq!(
            edit["images"][0]["image_url"],
            json!("data:image/png;base64,abc123")
        );
        assert_eq!(edit["background"], json!("opaque"));
        assert!(edit.get("output_format").is_none());
    }

    #[test]
    fn fallback_only_rewrites_an_unsupported_hosted_model() {
        let hosted = json!({"model": IMAGES_MAIN_MODEL, "tools": [{"model": "gpt-image-2"}]});
        let err = "model is not supported when using Codex with a ChatGPT account";
        let next = build_fallback_body(&hosted, 400, err).expect("fallback applies");
        assert_eq!(next["model"], json!(IMAGES_FALLBACK_MAIN_MODEL));
        assert!(build_fallback_body(&hosted, 401, err).is_none());
        assert!(build_fallback_body(&json!({"model": "gpt-6-sol-image"}), 400, err).is_none());
        assert!(build_fallback_body(&json!({"model": IMAGES_MAIN_MODEL}), 400, err).is_none());
        assert!(build_fallback_body(&hosted, 400, "quota").is_none());
    }

    #[test]
    fn usage_requires_safe_integers() {
        assert_eq!(
            normalize_responses_usage(&json!({"input_tokens": 10, "output_tokens": 5})),
            Some(json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}))
        );
        assert!(
            normalize_responses_usage(&json!({"input_tokens": -1, "output_tokens": 5})).is_none()
        );
        assert!(
            normalize_responses_usage(&json!({"input_tokens": "10", "output_tokens": 5})).is_none()
        );
        assert!(normalize_responses_usage(&json!([])).is_none());
    }

    #[test]
    fn native_payload_rejects_an_empty_result() {
        let ok = native_payload(&json!({"created": 1, "data": [{"b64_json": "AAA"}]}))
            .expect("valid payload");
        assert_eq!(ok["data"][0]["b64_json"], json!("AAA"));
        let err = native_payload(&json!({"data": []})).expect_err("empty payload is a failure");
        assert_eq!(err.status, 502);
        let err = native_payload(&json!({"error": {"message": "bad key"}}))
            .expect_err("error payload is a failure");
        assert!(err.message.contains("bad key"), "{}", err.message);
    }

    fn sse_body(chunks: &[&str]) -> Vec<u8> {
        chunks
            .iter()
            .map(|c| c.as_bytes())
            .collect::<Vec<_>>()
            .concat()
    }

    async fn stream_response(body: Vec<u8>) -> reqwest::Response {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(head.as_bytes()).await;
                let _ = socket.write_all(&body).await;
            }
        });
        reqwest::Client::new()
            .get(format!("http://{addr}"))
            .send()
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn stream_parses_partial_image_and_final_result() {
        let res = stream_response(sse_body(&[
            "event: response.image_generation_call.partial_image\ndata: {\"partial_image_b64\":\"PARTIAL\",\"partial_image_index\":0}\n\n",
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"FINAL\"}}\n\n",
            "event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":3,\"output_tokens\":4}}}\n\n",
        ]))
        .await;
        let result = parse_stream(res).await;
        assert_eq!(result.image_b64.as_deref(), Some("FINAL"));
        assert_eq!(
            result.usage,
            Some(json!({"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}))
        );
        assert!(result.error.is_none());
    }

    #[tokio::test]
    async fn stream_reports_upstream_failure_and_text_instead_of_an_image() {
        let res = stream_response(sse_body(&[
            "event: response.failed\ndata: {\"response\":{\"error\":{\"message\":\"boom\",\"code\":\"x\"}}}\n\n",
        ]))
        .await;
        let result = parse_stream(res).await;
        assert!(result.image_b64.is_none());
        assert_eq!(
            result.error.as_ref().map(|e| e.message.as_str()),
            Some("boom")
        );

        let res = stream_response(sse_body(&[
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"I cannot draw that.\"}]}}\n\n",
            "event: response.completed\ndata: {\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":5}}}\n\n",
        ]))
        .await;
        let result = parse_stream(res).await;
        let message = result.error.expect("text-only stream is an error").message;
        assert!(
            message.starts_with("Codex returned text instead of an image: \""),
            "{message}"
        );
        assert!(message.contains("I cannot draw that."), "{message}");
    }

    #[tokio::test]
    async fn build_sse_response_delivers_partial_and_done_events() {
        let state = crate::test_support::state();
        let res_in = stream_response(sse_body(&[
            "event: response.image_generation_call.partial_image\ndata: {\"partial_image_b64\":\"PARTIAL\",\"partial_image_index\":0}\n\n",
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"FINAL\"}}\n\n",
        ]))
        .await;
        let res = build_sse_response(
            SsePipe {
                state,
                provider: "codex".into(),
                model: "gpt-image-2".into(),
                connection_id: None,
                api_key: None,
                endpoint: None,
            },
            res_in,
        );
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.contains("event: partial_image"), "{text}");
        assert!(text.contains("\"b64_json\":\"PARTIAL\""), "{text}");
        assert!(text.contains("event: done"), "{text}");
        assert!(text.contains("\"b64_json\":\"FINAL\""), "{text}");
        assert!(!text.contains("event: error"), "{text}");
    }
}
