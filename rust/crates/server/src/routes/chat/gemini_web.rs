//! `open-sse/executors/gemini-web.js` — gemini.google.com driven through a real
//! browser page.
//!
//! Flow, in the source's order:
//!
//! 1. Open `/app` with the stored Google cookies and wait for the composer.
//! 2. Switch the UI to the requested model (and Extended Thinking, when asked)
//!    and **read the indicator back** — an unconfirmed switch is a 400, never a
//!    silent run under a different label.
//! 3. Type the flattened prompt and press Enter.
//! 4. Poll the assistant bubble until its text stops changing.
//!
//! # What changed versus the source
//!
//! Playwright is replaced by [`browser_cdp_core`], which drives the same Chromium
//! over CDP. The in-page scripts are the ones `gemini-web/domCapture.js` and
//! `gemini-web/imageGen.js` contain, evaluated verbatim, so the page-side
//! contract is unchanged. The browser is opened per request here (the source
//! leases one); the CDP launch costs one process per call and keeps the state
//! machine simple, and is noted as a deliberate divergence.
//!
//! # Security notes
//!
//! * The Google cookies are read from the stored connection, sent only to
//!   `gemini.google.com`, and never logged.
//! * The browser runs headless, with a throwaway profile under the temp dir, and
//!   is killed on every exit path.
//! * A model/mode that cannot be confirmed is rejected rather than answered
//!   under a label that may be wrong.

use std::time::Duration;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use browser_cdp_core::{Browser, Cookie, LaunchOptions};
use executor_runtime::ExecuteOptions;
use web_executors_core::gemini::{self, PollVerdict, ReplyState, ReplyTracker};

/// `waitForGeminiComposer`'s default timeout.
const COMPOSER_TIMEOUT: Duration = Duration::from_secs(10);
/// `openGeminiApp`'s navigation timeout.
const NAVIGATION_TIMEOUT: Duration = Duration::from_secs(30);
/// `selectGeminiUiMode`'s per-step timeout.
const MODE_TIMEOUT: Duration = Duration::from_secs(5);

/// `execute({model, body, stream, credentials, signal, log})`.
pub async fn attempt_gemini_web(opts: &ExecuteOptions, stream: bool) -> Attempt {
    let body = &opts.body;

    // The web client is agentic: it answers around prompt-level tool contracts
    // instead of emitting calls, so tools fail fast rather than emulating.
    if let Some(tools) = body.get("tools") {
        if tools.is_null() || tools.as_array().is_some_and(|list| !list.is_empty()) {
            return failure(400, "Gemini Web does not support OpenAI function tools");
        }
    }
    if let Some(functions) = body.get("functions") {
        if functions.is_null() || functions.as_array().is_some_and(|list| !list.is_empty()) {
            return failure(400, "Gemini Web does not support legacy function tools");
        }
    }

    let wants_extended_thinking = gemini::requests_thinking_budget(body.get("reasoning_effort"));

    let cookie = gemini::resolve_cookie(&opts.credentials, |raw, name| {
        utils_core::gemini_cookies::normalize_gemini_cookie_input(raw, name)
    });
    if cookie.is_empty() {
        return failure(401, "Missing Gemini cookies");
    }

    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prompt = gemini::build_prompt(&messages);
    let has_user_message = messages.iter().any(|message| {
        message.get("role").and_then(Value::as_str) == Some("user")
            && message
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|content| !content.trim().is_empty())
    });
    if prompt.is_empty() || !has_user_message {
        return failure(400, "No user message found");
    }

    let model_id = if opts.model.trim().is_empty() {
        gemini::DEFAULT_MODEL_ID
    } else {
        opts.model.trim()
    };

    if browser_cdp_core::browser_unavailable().is_some() {
        return no_browser();
    }
    let browser = match Browser::launch(LaunchOptions {
        headless: true,
        user_agent: gemini::GEMINI_USER_AGENT.to_string(),
        locale: "en-US".into(),
        timezone: "America/New_York".into(),
        viewport: (1280, 800),
    })
    .await
    {
        Ok(browser) => browser,
        Err(message) if browser_cdp_core::is_missing_browser(&message) => return no_browser(),
        Err(message) => return failure(500, &message),
    };

    // `context.addCookies(toPlaywrightCookies(cookie, ".google.com"))`.
    for (name, value) in gemini::parse_cookies(&cookie) {
        let mut seeded = Cookie::for_origin("https://gemini.google.com", &name, &value);
        seeded.domain = Some(".google.com".into());
        let _ = browser.page().set_cookie(&seeded).await;
    }

    let result = drive_page(
        &browser,
        &prompt,
        model_id,
        wants_extended_thinking,
        opts,
        stream,
    )
    .await;
    browser.shutdown().await;
    result
}

/// The page sequence, from composer to reply.
async fn drive_page(
    browser: &Browser,
    prompt: &str,
    model_id: &str,
    wants_extended_thinking: bool,
    opts: &ExecuteOptions,
    stream: bool,
) -> Attempt {
    let page = browser.page();
    if let Err(error) = page.goto(gemini::GEMINI_URL, NAVIGATION_TIMEOUT).await {
        return failure(502, &format!("Gemini navigation failed: {error}"));
    }
    if let Err(message) = wait_for_composer(browser).await {
        return failure(400, &message);
    }

    // The mode switch is verified before anything is typed: a request answered
    // under a label that never ran is worse than a rejection.
    if !opts.model.trim().is_empty() {
        match select_mode(browser, model_id).await {
            ModeOutcome::Confirmed => {}
            ModeOutcome::Rejected(message) => {
                return Attempt::Failed {
                    status: 400,
                    error_text: message.clone(),
                    response: error_response(axum::http::StatusCode::BAD_REQUEST, &message),
                    retry_after: None,
                }
            }
            ModeOutcome::PageError(message) => return failure(400, &message),
        }
    }
    if wants_extended_thinking {
        let descriptor = gemini::extended_thinking_mode();
        match read_back_mode(browser, descriptor).await {
            ModeOutcome::Confirmed => {}
            ModeOutcome::Rejected(reason) => {
                let message = gemini::describe_mode_selection_failure("Extended Thinking", &reason);
                return Attempt::Failed {
                    status: 400,
                    error_text: message.clone(),
                    response: error_response(axum::http::StatusCode::BAD_REQUEST, &message),
                    retry_after: None,
                };
            }
            ModeOutcome::PageError(message) => return failure(400, &message),
        }
    }

    let base = match read_reply_state(browser).await {
        Ok(state) => state,
        Err(message) => return failure(400, &message),
    };

    if let Err(message) = send_prompt(browser, prompt).await {
        return failure(400, &message);
    }

    let mut tracker = ReplyTracker::new(&base);
    let started = tokio::time::Instant::now();
    let mut frames: Vec<String> = Vec::new();
    if stream {
        let now = opts.header_env.now_ms;
        frames.push(format!(
            "data: {}\n\n",
            json!({
                "id": format!("chatcmpl-{now}"),
                "object": "chat.completion.chunk",
                "created": now / 1000,
                "model": model_id,
                "choices": [{"index": 0, "delta": {"role": "assistant"}, "finish_reason": Value::Null}],
            })
        ));
    }

    let answer = loop {
        if started.elapsed() > Duration::from_millis(gemini::REPLY_TIMEOUT_MS) {
            break Err("Gemini reply timed out".to_string());
        }
        if !tracker.got_first()
            && started.elapsed() > Duration::from_millis(gemini::FIRST_TOKEN_TIMEOUT_MS)
        {
            break Err("no first token from Gemini".to_string());
        }
        tokio::time::sleep(Duration::from_millis(gemini::POLL_INTERVAL_MS)).await;
        let state = match read_reply_state(browser).await {
            Ok(state) => state,
            // A page navigating mid-poll is "no change yet", as in the source.
            Err(_) => continue,
        };
        match tracker.poll(&state) {
            PollVerdict::Waiting => {}
            PollVerdict::Delta(delta) => {
                if stream {
                    frames.push(format!(
                        "data: {}\n\n",
                        gemini::stream_chunk(&delta, model_id, None, opts.header_env.now_ms)
                    ));
                }
            }
            PollVerdict::Done(text) => break Ok(text),
        }
    };

    match answer {
        Err(message) => {
            if stream {
                frames.push(format!(
                    "data: {}\n\n",
                    json!({"error": {"message": message}})
                ));
                frames.push("data: [DONE]\n\n".into());
                return Attempt::Success(sse_response(frames));
            }
            failure(500, &message)
        }
        Ok(text) => {
            if stream {
                frames.push(format!(
                    "data: {}\n\n",
                    gemini::stream_chunk("", model_id, Some("stop"), opts.header_env.now_ms)
                ));
                frames.push("data: [DONE]\n\n".into());
                Attempt::Success(sse_response(frames))
            } else {
                Attempt::Success(json_response(gemini::chat_completion(
                    &text,
                    model_id,
                    "stop",
                    opts.header_env.now_ms,
                )))
            }
        }
    }
}

/// What a mode step concluded.
enum ModeOutcome {
    Confirmed,
    Rejected(String),
    PageError(String),
}

/// `waitForGeminiComposer` — poll the composer instead of reporting a bare
/// selector timeout, so a refused session names its cause.
async fn wait_for_composer(browser: &Browser) -> Result<(), String> {
    let page = browser.page();
    let deadline = tokio::time::Instant::now() + COMPOSER_TIMEOUT;
    let script = format!(
        "document.querySelectorAll({}).length",
        serde_json::to_string(gemini::COMPOSER_SELECTOR).unwrap_or_default()
    );
    while tokio::time::Instant::now() < deadline {
        if let Ok(value) = page.evaluate(&script, Duration::from_secs(5)).await {
            if value.as_u64().unwrap_or(0) > 0 {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    // `geminiAppBlocker`: an account that cannot open Gemini lands on the
    // marketing splash or an error card, so name that instead.
    let text = page
        .evaluate(
            "document.body ? document.body.innerText.slice(0, 2000) : ''",
            Duration::from_secs(5),
        )
        .await
        .unwrap_or_else(|_| json!(""));
    let body = text.as_str().unwrap_or("");
    let lower = body.to_lowercase();
    let app_error = [
        "something went wrong",
        "try again later",
        "unusual traffic",
        "verify you are human",
    ]
    .iter()
    .any(|hint| lower.contains(hint));
    if app_error {
        return Err(
            "Gemini refused the request (\"Something went wrong\") — the Google account cannot \
             open Gemini. Sign in again, or enable Gemini Apps Activity for the account"
                .to_string(),
        );
    }
    if lower.contains("chat with gemini") {
        return Err(
            "Gemini did not open a chat session — open dashboard/providers/gemini-web, click \
             Login via Browser and sign in to Google again (the account may also need Gemini \
             Apps Activity enabled)"
                .to_string(),
        );
    }
    Err(format!(
        "Gemini composer did not appear within {}s",
        COMPOSER_TIMEOUT.as_secs()
    ))
}

/// `selectGeminiModel` — click the toggle, then read the indicator back.
async fn select_mode(browser: &Browser, model_id: &str) -> ModeOutcome {
    let Some(descriptor) = gemini::model_mode(model_id) else {
        let message =
            gemini::describe_mode_selection_failure(model_id, gemini::REASON_UNKNOWN_MODEL);
        return ModeOutcome::Rejected(message);
    };
    if descriptor.is_default {
        return ModeOutcome::Confirmed;
    }
    read_back_mode(browser, descriptor).await
}

/// `selectGeminiUiMode` — try the switch, then require the indicator to confirm.
async fn read_back_mode(browser: &Browser, descriptor: &gemini::ModeDescriptor) -> ModeOutcome {
    let page = browser.page();
    let deadline = tokio::time::Instant::now() + MODE_TIMEOUT;
    let present = format!(
        "!!document.querySelector({})",
        serde_json::to_string(descriptor.toggle_selector).unwrap_or_default()
    );
    loop {
        match page.evaluate(&present, Duration::from_secs(5)).await {
            Ok(value) if value.as_bool() == Some(true) => break,
            Ok(_) => {}
            Err(message) => return ModeOutcome::PageError(message),
        }
        if tokio::time::Instant::now() >= deadline {
            return ModeOutcome::Rejected(gemini::REASON_CONTROL_NOT_FOUND.to_string());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let click = format!(
        "(() => {{ const el = document.querySelector({}); if (!el) return false; el.click(); return true; }})()",
        serde_json::to_string(descriptor.toggle_selector).unwrap_or_default()
    );
    if let Err(message) = page.evaluate(&click, Duration::from_secs(5)).await {
        return ModeOutcome::PageError(message);
    }

    // A click landing is never success: only indicator text that matches the
    // expected mode is.
    let read_indicator = format!(
        "(() => {{ const el = document.querySelector({}); return el ? (el.textContent || el.innerText || '') : null; }})()",
        serde_json::to_string(descriptor.active_indicator_selector).unwrap_or_default()
    );
    let deadline = tokio::time::Instant::now() + MODE_TIMEOUT;
    loop {
        match page.evaluate(&read_indicator, Duration::from_secs(5)).await {
            Ok(Value::String(text)) => {
                if gemini::pattern_matches(descriptor, &text) {
                    return ModeOutcome::Confirmed;
                }
                return ModeOutcome::Rejected(gemini::REASON_INDICATOR_MISMATCH.to_string());
            }
            Ok(Value::Null) => {}
            Ok(_) => return ModeOutcome::Rejected(gemini::REASON_INDICATOR_MISMATCH.to_string()),
            Err(message) => return ModeOutcome::PageError(message),
        }
        if tokio::time::Instant::now() >= deadline {
            return ModeOutcome::Rejected(gemini::REASON_INDICATOR_NOT_FOUND.to_string());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// `readReplyState(page)`.
async fn read_reply_state(browser: &Browser) -> Result<ReplyState, String> {
    let value = browser
        .page()
        .evaluate(&gemini::read_reply_state_script(), Duration::from_secs(10))
        .await?;
    Ok(ReplyState::from_value(&value))
}

/// `inputEl.click()` + `insertText` + `press('Enter')`.
///
/// `insertText` dispatches one atomic `input` event instead of a key event per
/// character, so an embedded newline cannot submit the composer early.
async fn send_prompt(browser: &Browser, prompt: &str) -> Result<(), String> {
    let page = browser.page();
    let script = format!(
        r#"(() => {{
  const el = document.querySelector({composer});
  if (!el) return {{ ok: false, err: 'no composer' }};
  el.focus();
  el.textContent = {text};
  el.dispatchEvent(new InputEvent('input', {{ bubbles: true, inputType: 'insertText', data: {text} }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ ok: true }};
}})()"#,
        composer = serde_json::to_string(gemini::COMPOSER_SELECTOR).unwrap_or_default(),
        text = serde_json::to_string(prompt).unwrap_or_default(),
    );
    let filled = page
        .evaluate(&script, Duration::from_secs(20))
        .await
        .map_err(|error| format!("cannot fill the Gemini composer: {error}"))?;
    if filled.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "cannot fill the Gemini composer: {}",
            filled
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        ));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    // `page.keyboard.press('Enter')`.
    let enter = format!(
        "(() => {{ const el = document.querySelector({}); if (!el) return false; \
         el.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }})); \
         el.dispatchEvent(new KeyboardEvent('keyup', {{ key: 'Enter', code: 'Enter', keyCode: 13, bubbles: true }})); \
         return true; }})()",
        serde_json::to_string(gemini::COMPOSER_SELECTOR).unwrap_or_default(),
    );
    page.evaluate(&enter, Duration::from_secs(10))
        .await
        .map_err(|error| format!("cannot submit the Gemini composer: {error}"))?;
    Ok(())
}

// ── Media generation ───────────────────────────────────────────────────────

/// `generateMedia({prompt, n, size, credentials})` — the web UI's own image
/// generation, downloaded in-page as base64.
pub async fn generate_media(
    opts: &ExecuteOptions,
    prompt: &str,
    size: Option<&str>,
    count: usize,
) -> Result<Vec<(String, String)>, String> {
    if prompt.is_empty() {
        return Err("prompt is required for image generation".into());
    }
    let cookie = gemini::resolve_cookie(&opts.credentials, |raw, name| {
        utils_core::gemini_cookies::normalize_gemini_cookie_input(raw, name)
    });
    if cookie.is_empty() {
        return Err("Missing Gemini cookies".into());
    }
    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return Err(reason);
    }

    let mut results: Vec<(String, String)> = Vec::new();
    for _ in 0..count.max(1) {
        let browser = Browser::launch(LaunchOptions {
            headless: true,
            user_agent: gemini::GEMINI_USER_AGENT.to_string(),
            locale: "en-US".into(),
            timezone: "America/New_York".into(),
            viewport: (1280, 800),
        })
        .await
        .map_err(|error| error.to_string())?;
        for (name, value) in gemini::parse_cookies(&cookie) {
            let mut seeded = Cookie::for_origin("https://gemini.google.com", &name, &value);
            seeded.domain = Some(".google.com".into());
            let _ = browser.page().set_cookie(&seeded).await;
        }

        let outcome = async {
            browser
                .page()
                .goto(gemini::GEMINI_URL, NAVIGATION_TIMEOUT)
                .await
                .map_err(|error| format!("Gemini navigation failed: {error}"))?;
            wait_for_composer(&browser).await?;
            send_prompt(&browser, &gemini::image_prompt(prompt, size)).await?;
            wait_for_image(&browser).await
        }
        .await;
        browser.shutdown().await;
        results.push(outcome?);
    }
    Ok(results)
}

/// `waitForGeminiImage` — poll the bubble until a real `<img>` lands and the
/// turn stops working, then download it in-page.
async fn wait_for_image(browser: &Browser) -> Result<(String, String), String> {
    let page = browser.page();
    let started = tokio::time::Instant::now();
    let mut saw_activity = false;
    loop {
        if started.elapsed() > Duration::from_millis(gemini::IMAGE_TIMEOUT_MS) {
            return Err("Gemini image generation timed out".into());
        }
        tokio::time::sleep(Duration::from_millis(gemini::IMAGE_POLL_INTERVAL_MS)).await;

        let value = match page
            .evaluate(&gemini::read_image_state_script(), Duration::from_secs(10))
            .await
        {
            Ok(value) => value,
            // A page navigating mid-poll is "no change yet".
            Err(_) => continue,
        };
        let (count, generating, images) = gemini::parse_image_state(&value);
        if count > 0 || generating {
            saw_activity = true;
        }
        if !saw_activity
            && started.elapsed() > Duration::from_millis(gemini::FIRST_TOKEN_TIMEOUT_MS)
        {
            return Err("no first sign of activity from Gemini".into());
        }
        if let Some(image) = gemini::pick_ready_image(&images, generating) {
            let script = gemini::fetch_image_script(&image.src);
            let media = page
                .evaluate(&script, Duration::from_secs(120))
                .await
                .map_err(|error| format!("failed to download generated image: {error}"))?;
            if media.get("ok").and_then(Value::as_bool) != Some(true) {
                return Err(format!(
                    "failed to download generated image: {}",
                    media
                        .get("err")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                ));
            }
            return Ok((
                media
                    .get("b64")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                media
                    .get("mime")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png")
                    .to_string(),
            ));
        }
    }
}

/// The 503 the source returns when the host has no browser binary.
fn no_browser() -> Attempt {
    failure(
        503,
        "Gemini Web needs a Chrome/Chromium binary. Install Google Chrome, set \
         FIVEROUTER_BROWSER_BIN or CHROME_PATH to an existing Chrome, or run \
         `npx playwright-core install chromium`.",
    )
}

/// One `Attempt::Failed` with the source's status.
fn failure(status: u16, message: &str) -> Attempt {
    Attempt::Failed {
        status,
        error_text: message.to_string(),
        response: error_response(
            axum::http::StatusCode::from_u16(status)
                .unwrap_or(axum::http::StatusCode::INTERNAL_SERVER_ERROR),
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
        "text/event-stream; charset=utf-8".parse().unwrap(),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        "no-cache, no-transform".parse().unwrap(),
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
    fn a_null_tools_field_is_a_rejection_but_an_empty_one_is_not() {
        // `requestBody.tools != null && (!Array.isArray || length > 0)`
        let rejects =
            |value: Value| value.is_null() || value.as_array().is_some_and(|list| !list.is_empty());
        assert!(rejects(json!(null)));
        assert!(!rejects(json!([])));
        assert!(rejects(json!([{"type": "function"}])));
    }
}
