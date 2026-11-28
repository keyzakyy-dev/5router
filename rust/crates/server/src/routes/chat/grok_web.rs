//! `open-sse/executors/grok-web.js` — grok.com's `conversations/new` endpoint.
//!
//! # Why a browser instead of a TLS client
//!
//! The source sends this request through `wreq-js` with a Chrome TLS profile,
//! because Cloudflare Enterprise rejects a rustls handshake and the
//! `cf_clearance` cookie is bound to the machine that earned it. Driving a real
//! Chromium gets the same guarantees from the thing that produced them: the page
//! is on `grok.com`, so the request it issues carries the browser's TLS
//! fingerprint, its cookie jar and its clearance. Nothing is impersonated.
//!
//! # Flow
//!
//! 1. Seed the pasted cookie jar into a tab and open `grok.com`.
//! 2. Call the endpoint from inside the page with the headers the web app sends
//!    (assembled in [`web_executors_core::grok`]), and read the NDJSON reply.
//! 3. Shape it into an OpenAI completion or an SSE stream.
//!
//! # Security notes
//!
//! * The pasted cookie (which carries `sso` and, when present, `cf_clearance`) is
//!   sent only to `grok.com` and never logged.
//! * The browser is headless, uses a throwaway profile under the temp dir, and is
//!   killed on every exit path.

use std::time::Duration;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use browser_cdp_core::{Browser, Cookie, LaunchOptions};
use executor_runtime::ExecuteOptions;
use web_executors_core::grok::{self, ContentEvent, ToolRegistry};

/// `timeoutMs: 120000` for a chat turn.
const CHAT_TIMEOUT_MS: u64 = 120_000;

/// `execute({model, body, stream, credentials, signal, log})`.
pub async fn attempt_grok_web(opts: &ExecuteOptions, stream: bool) -> Attempt {
    let Some(messages) = opts
        .body
        .get("messages")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
    else {
        return failure(400, "Missing or empty messages array");
    };

    // Client tools ride the manifest + native-card/markup bridge.
    let registry = ToolRegistry::build(&opts.body);
    let message = if registry.enabled {
        let tool_choice = opts
            .body
            .get("tool_choice")
            .cloned()
            .unwrap_or(json!("auto"));
        build_grok_message(messages, &registry, &tool_choice)
    } else {
        grok::parse_openai_messages(messages)
    };
    if message.trim().is_empty() {
        return failure(400, "Empty query after processing");
    }

    let cookie_header = utils_core::web_cookie_auth::build_grok_cookie_header(
        opts.credentials.get("apiKey").and_then(Value::as_str),
    );
    if !grok::has_cookie_header(&cookie_header) {
        return failure(
            401,
            "Grok Web requires the grok.com Cookie header (sso) pasted into the connection",
        );
    }

    let payload = grok::chat_payload(&opts.model, &message);
    let info = grok::model_map(&opts.model);
    let _ = &info;

    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return failure(503, &reason);
    }
    let browser = match Browser::launch(LaunchOptions {
        headless: true,
        user_agent: utils_core::web_identity::GROK_TLS_USER_AGENT.to_string(),
        locale: "en-US".into(),
        timezone: "America/New_York".into(),
        viewport: (2056, 1083),
    })
    .await
    {
        Ok(browser) => browser,
        Err(message) if browser_cdp_core::is_missing_browser(&message) => {
            return failure(
                503,
                "Grok Web needs a Chrome/Chromium binary. Install Google Chrome, set \
                 FIVEROUTER_BROWSER_BIN or CHROME_PATH to an existing Chrome, or run \
                 `npx playwright-core install chromium`.",
            )
        }
        Err(message) => return failure(502, &message),
    };

    // Every pair of the pasted header is seeded, so `sso`, its `sso-rw` partner
    // and any clearance all reach the page.
    for (name, value) in
        utils_core::web_cookie_auth::normalize_cookie_header_input(Some(cookie_header.as_str()))
            .unwrap_or_default()
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
    {
        let mut seeded = Cookie::for_origin(grok::GROK_ORIGIN, name.trim(), value.trim());
        seeded.domain = Some(".grok.com".into());
        let _ = browser.page().set_cookie(&seeded).await;
    }

    let result = async {
        browser
            .page()
            .goto(grok::GROK_ORIGIN, Duration::from_secs(60))
            .await
            .map_err(|error| (502u16, format!("Grok navigation failed: {error}")))?;
        let trace_id = random_hex(16);
        let span_id = random_hex(8);
        let headers = chat_headers(&trace_id, &span_id);
        let script = fetch_script(&payload, &headers, CHAT_TIMEOUT_MS);
        let value = browser
            .page()
            .evaluate(&script, Duration::from_secs(CHAT_TIMEOUT_MS / 1000 + 30))
            .await
            .map_err(|error| (502u16, format!("Grok request failed: {error}")))?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            let status = value.get("status").and_then(Value::as_u64).unwrap_or(502) as u16;
            let body = value
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let message = grok_error_message(status, &body);
            return Err((status, message));
        }
        let body = value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok::<_, (u16, String)>(body)
    }
    .await;
    browser.shutdown().await;

    let body = match result {
        Ok(body) => body,
        Err((status, message)) => return failure(status, &message),
    };

    let model: &str = if opts.model.trim().is_empty() {
        "grok-web"
    } else {
        opts.model.as_str()
    };
    let cid = format!("chatcmpl-grok-{}", &db_repos::new_id()[..12]);
    let created = opts.header_env.now_ms / 1000;
    let is_thinking = grok::model_map(&opts.model).is_thinking;

    let events = grok::extract_content(&body, is_thinking);
    if stream {
        Attempt::Success(sse_response(stream_frames(
            &events, &registry, model, &cid, created,
        )))
    } else {
        non_streaming(events, &registry, model, &cid, created)
    }
}

// ── Media generation ───────────────────────────────────────────────────────

/// `generateMedia({prompt, kind, size, duration, n, credentials})`.
///
/// Image and video both go through `conversations/new`, issued from the page so
/// the TLS session and any Cloudflare clearance are the browser's own.
pub async fn generate_media(
    opts: &ExecuteOptions,
    prompt: &str,
    kind: &str,
    size: Option<&str>,
    duration: Option<f64>,
    count: usize,
) -> Result<Vec<(String, String)>, String> {
    if kind != "image" && kind != "video" {
        return Err("Grok Web supports image and video generation only".into());
    }
    if prompt.trim().is_empty() {
        return Err("prompt is required for media generation".into());
    }
    let cookie_header = utils_core::web_cookie_auth::build_grok_cookie_header(
        opts.credentials.get("apiKey").and_then(Value::as_str),
    );
    if !grok::has_cookie_header(&cookie_header) {
        return Err(
            "Grok Web requires the grok.com Cookie header (sso) pasted into the connection".into(),
        );
    }
    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return Err(reason);
    }

    // Video quota is ~1/day even on paid tiers, so video never loops.
    let iterations = if kind == "video" { 1 } else { count.max(1) };
    let mut results: Vec<(String, String)> = Vec::new();

    for _ in 0..iterations {
        let browser = Browser::launch(LaunchOptions {
            headless: true,
            user_agent: utils_core::web_identity::GROK_TLS_USER_AGENT.to_string(),
            locale: "en-US".into(),
            timezone: "America/New_York".into(),
            viewport: (2056, 1083),
        })
        .await
        .map_err(|error| error.to_string())?;
        for (name, value) in
            utils_core::web_cookie_auth::normalize_cookie_header_input(Some(cookie_header.as_str()))
                .unwrap_or_default()
                .split(';')
                .filter_map(|pair| pair.trim().split_once('='))
        {
            let mut seeded = Cookie::for_origin(grok::GROK_ORIGIN, name.trim(), value.trim());
            seeded.domain = Some(".grok.com".into());
            let _ = browser.page().set_cookie(&seeded).await;
        }

        let payload = if kind == "video" {
            grok::video_payload(prompt, size, duration)
        } else {
            grok::image_payload(prompt, size)
        };
        let timeout_ms = if kind == "video" {
            VIDEO_TURN_TIMEOUT_MS
        } else {
            IMAGE_TURN_TIMEOUT_MS
        };
        let outcome = async {
            browser
                .page()
                .goto(grok::GROK_ORIGIN, Duration::from_secs(60))
                .await
                .map_err(|error| format!("Grok navigation failed: {error}"))?;
            let trace_id = random_hex(16);
            let span_id = random_hex(8);
            let headers = media_headers(&trace_id, &span_id);
            let value = browser
                .page()
                .evaluate(
                    &fetch_script(&payload, &headers, timeout_ms),
                    Duration::from_secs(timeout_ms / 1000 + 30),
                )
                .await
                .map_err(|error| format!("Grok {kind} request failed: {error}"))?;
            if value.get("ok").and_then(Value::as_bool) != Some(true) {
                let status = value.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
                let body = value.get("body").and_then(Value::as_str).unwrap_or("");
                return Err(grok_error_message(status, body));
            }
            let text = value
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            media_from_reply(&browser, &text, kind, timeout_ms).await
        }
        .await;
        browser.shutdown().await;
        results.push(outcome?);
    }
    Ok(results)
}

/// `IMAGE_TURN_TIMEOUT_MS`.
const IMAGE_TURN_TIMEOUT_MS: u64 = 170_000;
/// `VIDEO_TURN_TIMEOUT_MS`.
const VIDEO_TURN_TIMEOUT_MS: u64 = 300_000;

/// The media request's headers — a subset of the chat ones, as in the source.
fn media_headers(trace_id: &str, span_id: &str) -> Value {
    let mut headers = chat_headers(trace_id, span_id);
    headers["Accept"] = json!("text/event-stream");
    headers
}

/// Extract the finished asset from the reply and download it.
async fn media_from_reply(
    browser: &Browser,
    text: &str,
    kind: &str,
    timeout_ms: u64,
) -> Result<(String, String), String> {
    let _ = timeout_ms;
    if kind == "video" {
        let Some(url) = grok::find_video_url(text) else {
            return Err(
                "grok returned no video asset — quota may be exhausted (1 video/day) or the \
                 prompt was moderated"
                    .into(),
            );
        };
        let absolute = if url.starts_with("http") {
            url
        } else {
            format!("https://assets.grok.com/{url}")
        };
        return download_in_page(browser, &absolute, "video/mp4").await;
    }

    // The finished image arrives as a `cardAttachment.jsonData` line whose
    // `image_chunk.progress` reached 100.
    let mut final_chunk: Option<Value> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(outer) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(card) = outer
            .pointer("/result/response/cardAttachment/jsonData")
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Ok(inner) = serde_json::from_str::<Value>(card) else {
            continue;
        };
        if let Some(chunk) = inner.get("image_chunk") {
            let progress = chunk.get("progress").and_then(Value::as_f64).unwrap_or(0.0);
            let url = chunk.get("imageUrl").and_then(Value::as_str).unwrap_or("");
            if progress >= 100.0 && !url.is_empty() {
                final_chunk = Some(chunk.clone());
            }
        }
    }
    let Some(chunk) = final_chunk else {
        return Err(
            "grok returned no completed image chunk — prompt may have been moderated or image \
             generation is unavailable for this account"
                .into(),
        );
    };
    let url = chunk.get("imageUrl").and_then(Value::as_str).unwrap_or("");
    let mime = chunk
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("image/jpeg")
        .to_string();
    download_in_page(browser, &format!("https://assets.grok.com/{url}"), &mime).await
}

/// Fetch an asset from inside the page (same origin rules, same session).
async fn download_in_page(
    browser: &Browser,
    url: &str,
    mime: &str,
) -> Result<(String, String), String> {
    let script = format!(
        r#"(async () => {{
  try {{
    const r = await fetch({url}, {{ credentials: 'include' }});
    if (!r.ok) return {{ ok: false, err: 'status ' + r.status }};
    const b = await r.blob();
    const buf = new Uint8Array(await b.arrayBuffer());
    let s = '';
    for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
    return {{ ok: true, b64: btoa(s) }};
  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}
}})()"#,
        url = serde_json::to_string(url).unwrap_or_default(),
    );
    let value = browser
        .page()
        .evaluate(&script, Duration::from_secs(180))
        .await
        .map_err(|error| format!("download failed: {error}"))?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "download failed: {}",
            value
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        ));
    }
    Ok((
        value
            .get("b64")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        mime.to_string(),
    ))
}

/// `buildGrokMessage(messages, registry, toolChoice)`.
fn build_grok_message(messages: &[Value], registry: &ToolRegistry, tool_choice: &Value) -> String {
    let manifest = registry.manifest(tool_choice);
    let last_user_source = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    let mut extracted: Vec<(String, String)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let role = match message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user")
        {
            "developer" => "system".to_string(),
            other => other.to_string(),
        };
        let mut content = message
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                message
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|parts| {
                        parts
                            .iter()
                            .filter_map(|part| match part {
                                Value::String(text) => Some(text.clone()),
                                other => other
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            })
                            .filter(|text| !text.is_empty())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
            })
            .unwrap_or_default();

        if role == "tool" {
            if last_user_source.is_some_and(|last| index < last) {
                continue;
            }
            let name = message
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown_tool");
            let id = message
                .get("tool_call_id")
                .and_then(Value::as_str)
                .unwrap_or("unknown_call");
            content = format!(
                "CLIENT TOOL RESULT from caller runtime for {name} ({id}). Use this result to \
                 answer; do not call the same tool again:\n{content}"
            );
        } else if role == "assistant" {
            if last_user_source.is_some_and(|last| index < last) {
                continue;
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                let simplified: Vec<Value> = calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.get("id").cloned().unwrap_or(Value::Null),
                            "function": call.get("function").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect();
                content = [
                    content,
                    format!(
                        "Previous assistant tool calls: {}",
                        Value::Array(simplified)
                    ),
                ]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            }
        }
        if content.trim().is_empty() {
            continue;
        }
        extracted.push((role, content));
    }
    let last_user = extracted.iter().rposition(|(role, _)| role == "user");
    let mut parts: Vec<String> = extracted
        .iter()
        .enumerate()
        .map(|(index, (role, text))| {
            if Some(index) == last_user {
                text.clone()
            } else {
                format!("{role}: {text}")
            }
        })
        .collect();
    if !manifest.trim().is_empty() {
        parts.push(manifest.trim().to_string());
    }
    parts.join("\n\n")
}

/// The header map the web app sends.
fn chat_headers(trace_id: &str, span_id: &str) -> Value {
    // `generateStatsigId()` picks one of two error shapes at random.
    let statsig = if rand::random::<bool>() {
        grok::statsig_id(true, &grok::random_string(5, true, rand_f64))
    } else {
        grok::statsig_id(false, &grok::random_string(10, false, rand_f64))
    };
    json!({
        "Accept": "*/*",
        "Accept-Language": "en-US,en;q=0.9",
        "Baggage": grok::BAGGAGE,
        "Cache-Control": "no-cache",
        "Content-Type": "application/json",
        "Origin": grok::GROK_ORIGIN,
        "Pragma": "no-cache",
        "Referer": format!("{}/", grok::GROK_ORIGIN),
        "Sec-Ch-Ua": grok::SEC_CH_UA,
        "Sec-Ch-Ua-Mobile": "?0",
        "Sec-Ch-Ua-Platform": "\"macOS\"",
        "Sec-Fetch-Dest": "empty",
        "Sec-Fetch-Mode": "cors",
        "Sec-Fetch-Site": "same-origin",
        "x-statsig-id": statsig,
        "Browser-Id": db_repos::new_id(),
        "x-xai-request-id": db_repos::new_id(),
        "traceparent": grok::traceparent(trace_id, span_id),
    })
}

fn rand_f64() -> f64 {
    use rand::Rng;
    rand::thread_rng().gen::<f64>()
}

/// `randomHex(bytes)` from `crypto.getRandomValues`.
fn random_hex(bytes: usize) -> String {
    use rand::RngCore;
    let mut buffer = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buffer);
    buffer.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The in-page request.
///
/// Running inside the `grok.com` page is the whole point: the fetch uses the
/// document's own cookies and the browser's TLS stack, which is what Cloudflare
/// validates.
fn fetch_script(payload: &Value, headers: &Value, timeout_ms: u64) -> String {
    format!(
        r#"(async () => {{
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), {timeout_ms});
  try {{
    const response = await fetch({url}, {{
      method: 'POST',
      headers: {headers},
      body: JSON.stringify({payload}),
      signal: controller.signal,
    }});
    const body = await response.text();
    return {{ ok: response.ok, status: response.status, body }};
  }} catch (e) {{
    return {{ ok: false, status: 0, body: String((e && e.message) || e) }};
  }} finally {{
    clearTimeout(timer);
  }}
}})()"#,
        url = serde_json::to_string(grok::GROK_CHAT_API).unwrap_or_default(),
        headers = headers,
        payload = payload,
    )
}

/// The message for a non-2xx reply, naming the Cloudflare case.
fn grok_error_message(status: u16, body: &str) -> String {
    if utils_core::web_identity::is_cloudflare_challenge(body) {
        return "Grok returned a Cloudflare challenge — cf_clearance in the pasted Cookie header \
                no longer matches this machine. Re-copy the full Cookie header from a logged-in \
                grok.com browser on this machine."
            .to_string();
    }
    match status {
        401 | 403 => {
            "Grok auth failed — SSO cookie may be expired. Re-paste your sso cookie value from \
             grok.com."
                .to_string()
        }
        429 => "Grok rate limited. Wait a moment and retry, or rotate cookies.".to_string(),
        0 => format!("Grok connection failed: {body}"),
        other => format!("Grok returned HTTP {other}"),
    }
}

/// The non-streaming completion, with tool calls extracted and markup stripped.
fn non_streaming(
    events: Vec<ContentEvent>,
    registry: &ToolRegistry,
    model: &str,
    cid: &str,
    created: i64,
) -> Attempt {
    let mut full_content = String::new();
    let mut fingerprint = String::new();
    let mut thinking_parts: Vec<String> = Vec::new();
    let mut tool_calls: Vec<Value> = Vec::new();

    for event in events {
        match event {
            ContentEvent::Error(message) => {
                return Attempt::Failed {
                    status: 502,
                    error_text: message.clone(),
                    response: error_response(axum::http::StatusCode::BAD_GATEWAY, &message),
                    retry_after: None,
                }
            }
            ContentEvent::Thinking(text) => thinking_parts.push(text),
            ContentEvent::ToolCard { card, card_id } if registry.enabled => {
                if let Some(call) = grok::map_native_tool_card(&card, &card_id, registry) {
                    tool_calls.push(call);
                }
            }
            ContentEvent::Done { fingerprint: seen } => {
                if !seen.is_empty() {
                    fingerprint = seen;
                }
            }
            ContentEvent::FullMessage(text) => full_content = text,
            ContentEvent::Delta(text) => full_content.push_str(&text),
            _ => {}
        }
    }

    let markup = grok::parse_client_tool_call_markup(&full_content, registry);
    let calls = markup.or_else(|| {
        if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        }
    });
    let mut message = json!({"role": "assistant", "content": full_content});
    if !thinking_parts.is_empty() {
        message["reasoning_content"] = json!(thinking_parts.join("\n"));
    }
    let finish_reason = match calls {
        Some(calls) => {
            message["content"] = json!(strip_tool_markup(&full_content));
            message["tool_calls"] = json!(calls);
            "tool_calls"
        }
        None => "stop",
    };
    // The source estimates both token counts from the answer's own length.
    let tokens = full_content.chars().count().div_ceil(4) as i64;
    Attempt::Success(json_response(json!({
        "id": cid,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "system_fingerprint": if fingerprint.is_empty() { Value::Null } else { json!(fingerprint) },
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason, "logprobs": Value::Null}],
        "usage": {
            "prompt_tokens": tokens,
            "completion_tokens": tokens,
            "total_tokens": tokens * 2,
        },
    })))
}

/// `fullContent.replace(/<tool_call>[\s\S]*?<\/tool_call>/g, "").trim()`.
fn strip_tool_markup(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<tool_call>") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</tool_call>") {
            Some(end) => rest = &rest[start + end + "</tool_call>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// The streaming SSE frames.
fn stream_frames(
    events: &[ContentEvent],
    registry: &ToolRegistry,
    model: &str,
    cid: &str,
    created: i64,
) -> Vec<String> {
    let chunk = |delta: Value, finish: Value, fingerprint: Option<&str>| {
        format!(
            "data: {}\n\n",
            json!({
                "id": cid,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "system_fingerprint": fingerprint.map(|f| json!(f)).unwrap_or(Value::Null),
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "logprobs": Value::Null}],
            })
        )
    };

    let mut frames = vec![chunk(json!({"role": "assistant"}), Value::Null, None)];
    let mut fingerprint = String::new();
    let mut pending = String::new();
    let mut holding = false;
    let mut tool_calls: Vec<Value> = Vec::new();

    for event in events {
        match event {
            ContentEvent::Error(message) => {
                frames.push(chunk(
                    json!({"content": format!("[Error: {message}]")}),
                    Value::Null,
                    None,
                ));
                break;
            }
            ContentEvent::Thinking(text) => frames.push(chunk(
                json!({"reasoning_content": text}),
                Value::Null,
                Some(&fingerprint),
            )),
            ContentEvent::ToolCard { card, card_id } if registry.enabled => {
                if let Some(call) = grok::map_native_tool_card(card, card_id, registry) {
                    tool_calls.push(call);
                }
            }
            ContentEvent::Done { fingerprint: seen } => {
                if !seen.is_empty() {
                    fingerprint = seen.clone();
                }
            }
            ContentEvent::Delta(text) => {
                if registry.enabled {
                    // Hold text back while a `<tool_call>` may still be opening,
                    // keeping a small tail in case the tag splits across chunks.
                    pending.push_str(text);
                    if grok::has_open_tool_call_markup(&pending) {
                        holding = true;
                        continue;
                    }
                    if holding {
                        continue;
                    }
                    let keep = pending.chars().count().min(12);
                    let flush_len = pending.chars().count() - keep;
                    if flush_len > 0 {
                        let flush: String = pending.chars().take(flush_len).collect();
                        pending = pending.chars().skip(flush_len).collect();
                        frames.push(chunk(
                            json!({"content": flush}),
                            Value::Null,
                            Some(&fingerprint),
                        ));
                    }
                } else {
                    frames.push(chunk(
                        json!({"content": text}),
                        Value::Null,
                        Some(&fingerprint),
                    ));
                }
            }
            ContentEvent::FullMessage(text) if registry.enabled => pending = text.clone(),
            _ => {}
        }
    }

    let markup = grok::parse_client_tool_call_markup(&pending, registry);
    let calls = markup.or_else(|| {
        if tool_calls.is_empty() {
            None
        } else {
            Some(tool_calls)
        }
    });
    match calls {
        Some(calls) => {
            for (index, call) in calls.iter().enumerate() {
                let mut entry = call.clone();
                entry["index"] = json!(index);
                frames.push(chunk(
                    json!({"tool_calls": [entry]}),
                    Value::Null,
                    Some(&fingerprint),
                ));
            }
            frames.push(chunk(json!({}), json!("tool_calls"), Some(&fingerprint)));
        }
        None => {
            if !pending.is_empty() {
                frames.push(chunk(
                    json!({"content": pending}),
                    Value::Null,
                    Some(&fingerprint),
                ));
            }
            frames.push(chunk(json!({}), json!("stop"), Some(&fingerprint)));
        }
    }
    frames.push("data: [DONE]\n\n".into());
    frames
}

fn failure(status: u16, message: &str) -> Attempt {
    Attempt::Failed {
        status,
        error_text: message.to_string(),
        response: error_response(
            axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
            message,
        ),
        retry_after: None,
    }
}

fn sse_response(frames: Vec<String>) -> axum::response::Response {
    use futures_util::stream;
    let body = stream::iter(
        frames
            .into_iter()
            .map(|frame| Ok::<_, std::io::Error>(bytes::Bytes::from(frame))),
    );
    let mut response = axum::response::Response::new(axum::body::Body::from_stream(body));
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        "text/event-stream".parse().unwrap(),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "no-cache".parse().unwrap(),
    );
    response
}

fn json_response(body: Value) -> axum::response::Response {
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
    fn markup_is_stripped_from_the_answer_text() {
        assert_eq!(
            strip_tool_markup("here <tool_call>{\"name\":\"bash\"}</tool_call> done"),
            "here  done"
        );
        assert_eq!(strip_tool_markup("plain"), "plain");
        assert_eq!(strip_tool_markup("<tool_call>unterminated"), "");
    }

    #[test]
    fn the_cloudflare_message_names_the_cookie() {
        let message = grok_error_message(403, "<title>Just a moment...</title>");
        assert!(message.contains("Cloudflare challenge"));
        assert!(message.contains("cf_clearance"));
        assert!(grok_error_message(401, "").contains("SSO cookie may be expired"));
        assert!(grok_error_message(429, "").contains("rate limited"));
        assert_eq!(grok_error_message(500, ""), "Grok returned HTTP 500");
    }

    #[test]
    fn the_fetch_script_embeds_the_payload_and_url() {
        let script = fetch_script(
            &json!({"modelName": "x"}),
            &json!({"Origin": "https://grok.com"}),
            1000,
        );
        assert!(script.contains("https://grok.com/rest/app-chat/conversations/new"));
        assert!(script.contains("modelName"));
        assert!(script.contains("AbortController"));
    }

    #[test]
    fn a_tool_result_before_the_last_user_turn_is_dropped() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "bash"}}],
            "messages": [],
        }));
        let messages = vec![
            json!({"role": "tool", "tool_call_id": "old", "name": "bash", "content": "stale"}),
            json!({"role": "user", "content": "new question"}),
        ];
        let text = build_grok_message(&messages, &registry, &json!("auto"));
        assert!(!text.contains("stale"));
        assert!(text.contains("new question"));
    }

    #[test]
    fn a_tool_result_after_the_last_user_turn_is_kept() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "bash"}}],
            "messages": [],
        }));
        let messages = vec![
            json!({"role": "user", "content": "list"}),
            json!({"role": "tool", "tool_call_id": "c1", "name": "bash", "content": "a.txt"}),
        ];
        let text = build_grok_message(&messages, &registry, &json!("auto"));
        assert!(text.contains("CLIENT TOOL RESULT"));
        assert!(text.contains("a.txt"));
    }

    #[test]
    fn the_stream_emits_tool_calls_when_markup_is_present() {
        let registry = ToolRegistry::build(&json!({
            "tools": [{"type": "function", "function": {"name": "bash", "parameters": {"type": "object", "properties": {"command": {"type": "string"}}}}}],
            "messages": [{"role": "user", "content": "x"}],
        }));
        let events = vec![
            ContentEvent::FullMessage(
                "<tool_call>{\"name\":\"bash\",\"arguments\":{\"command\":\"ls\"}}</tool_call>"
                    .into(),
            ),
            ContentEvent::Done {
                fingerprint: String::new(),
            },
        ];
        let frames = stream_frames(&events, &registry, "m", "cid", 1);
        let joined = frames.join("");
        assert!(joined.contains("\"tool_calls\""));
        assert!(joined.contains("\"finish_reason\":\"tool_calls\""));
    }
}
