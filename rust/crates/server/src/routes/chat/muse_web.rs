//! `open-sse/executors/muse-web.js` — muse.ai Hatch via a real browser.
//!
//! Flow, in the source's order:
//!
//! 1. `renewSession` over plain HTTP — rotates the cookie jar via `Set-Cookie`
//!    and optionally wakes the account's cloud VM.
//! 2. Seed the rotated cookies into a CDP page and open `/thread/new`.
//! 3. Wait for the page to hydrate, read the chat state, attach images, fill the
//!    input and click send.
//! 4. Poll the agent bubble until its text stops changing.
//!
//! # What changed versus the source
//!
//! Playwright is replaced by [`browser_cdp_core`], which drives the same
//! Chromium over CDP. The in-page scripts are the ones `muse-web/dom.js`
//! contains, evaluated verbatim, so the page-side contract is unchanged. The
//! browser is opened per request here (the source pools it); the CDP launch
//! costs one process per call and keeps the state machine simple, and is noted
//! as a deliberate divergence.
//!
//! # Security notes
//!
//! * The cookie jar is read from the stored connection, sent only to
//!   `muse.ai`, and never logged.
//! * The browser is launched with `--no-sandbox` only because the host has no
//!   user namespace for Chromium's sandbox; it runs headless, with a throwaway
//!   profile under the temp dir, and is killed on every exit path.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use crate::state::AppState;
use browser_cdp_core::{Browser, Cookie, LaunchOptions};
use executor_runtime::ExecuteOptions;
use web_executors_core::muse::{
    self, chat_completion, flatten_messages, MuseError, PollTracker, MAX_CHAT_IMAGES,
};

/// `PAGE_READY_TIMEOUT_MS`.
const PAGE_READY_TIMEOUT_MS: Duration = Duration::from_secs(45);
/// `POLL_INTERVAL_MS`.
const POLL_INTERVAL_MS: Duration = Duration::from_millis(300);
/// `STALL_AFTER_MS`.
const STALL_AFTER_MS: Duration = Duration::from_secs(15);
/// `FIRST_TOKEN_TIMEOUT_MS`.
const FIRST_TOKEN_TIMEOUT_MS: Duration = Duration::from_secs(45);
/// `CHAT_TIMEOUT_MS`.
const CHAT_TIMEOUT_MS: Duration = Duration::from_secs(300);
/// `DEFAULT_MODEL_ID`.
const DEFAULT_MODEL_ID: &str = "muse-chat";

/// `dom.js` constants, verbatim.
const D_INPUT: &str = "textarea";
const D_AGENT_BUBBLE: &str = "div[class*=\"hatch-agent-bubble-bg\"]";
const D_STOP_BUTTON: &str = "button[aria-label*=\"Stop\" i]";
const D_APPROVAL_CARD: &str = "[data-testid=\"hatch-inline-approval-card\"]";
const D_LOGIN_HINTS: [&str; 4] = [
    "log in",
    "sign in",
    "create an account",
    "use another account",
];
const D_QUOTA_HINTS: [&str; 3] = ["out of credits", "usage limit", "limit reached"];
/// `dom.js`'s `ATTACHMENT` — the inline media presentation node.
const D_ATTACHMENT: &str = "[data-testid^=\"hatch-chat-attachment-presentation-\"]";
const D_STALL_HINTS: [&str; 2] = ["Still sending", "Connecting..."];

/// `dom.PAGE_STATE`, verbatim.
fn page_state_script() -> String {
    format!(
        r#"(() => {{
  const body = document.body ? document.body.innerText : '';
  const hydration = document.querySelector('[data-hatch-shell-hydration-state]');
  return {{
    ready: document.readyState === 'complete' && !!document.querySelector({input})
           && (!hydration || hydration.getAttribute('data-hatch-shell-hydration-state') === 'hydrated')
           && !body.includes('Connecting...'),
    hasInput: !!document.querySelector({input}),
    path: location.pathname,
    head: body.slice(0, 800),
  }};
}})()"#,
        input = serde_json::to_string(D_INPUT).unwrap_or_default(),
    )
}

/// `dom.CHAT_STATE`, verbatim.
fn chat_state_script() -> String {
    format!(
        r#"(() => {{
  const scrollers = [...document.querySelectorAll('*')].filter(e => {{
    const s = getComputedStyle(e);
    return (s.overflowY === 'auto' || s.overflowY === 'scroll') && e.scrollHeight > e.clientHeight + 50;
  }});
  scrollers.forEach(e => {{ e.scrollTop = e.scrollHeight; }});
  const bubbles = [...document.querySelectorAll({bubble})];
  const last = bubbles.length ? (bubbles[bubbles.length - 1].innerText || '').trim() : '';
  const atts = [...document.querySelectorAll({attachment})].map(a => {{
    const v = a.querySelector('video'), i = a.querySelector('img');
    const m = v || i;
    return {{
      tid: a.getAttribute('data-testid') || '',
      kind: v ? 'video' : (i ? 'image' : 'unknown'),
      src: m ? (m.currentSrc || m.src || '') : '',
      w: m ? (m.videoWidth || m.naturalWidth || 0) : 0,
      h: m ? (m.videoHeight || m.naturalHeight || 0) : 0,
    }};
  }});
  const tail = document.body ? document.body.innerText.slice(-600) : '';
  return {{ agentCount: bubbles.length, lastText: last,
            generating: !!document.querySelector({stop}),
            approval: !!document.querySelector({approval}),
            attachments: atts, tail }};
}})()"#,
        bubble = serde_json::to_string(D_AGENT_BUBBLE).unwrap_or_default(),
        attachment = serde_json::to_string(D_ATTACHMENT).unwrap_or_default(),
        stop = serde_json::to_string(D_STOP_BUTTON).unwrap_or_default(),
        approval = serde_json::to_string(D_APPROVAL_CARD).unwrap_or_default(),
    )
}

/// `dom.DENY_APPROVALS`, verbatim (the source clicks every Deny button).
fn deny_approvals_script() -> String {
    format!(
        r#"(() => {{
  const denied = [];
  for (const card of document.querySelectorAll({approval})) {{
    const btn = [...card.querySelectorAll('button,[role=button]')]
      .find(b => /^(deny|decline|reject|don.t allow)$/i.test((b.innerText || '').trim()));
    if (btn && !btn.disabled) {{
      btn.click();
      denied.push(card.getAttribute('aria-label') || 'approval request');
    }}
  }}
  return denied;
}})()"#,
        approval = serde_json::to_string(D_APPROVAL_CARD).unwrap_or_default(),
    )
}

/// `dom.fillInputScript(text)`.
fn fill_input_script(text: &str) -> String {
    format!(
        r#"(() => {{
  const input = document.querySelector({input});
  if (!input) return {{ ok: false, err: 'no input' }};
  input.focus();
  input.value = {text};
  input.dispatchEvent(new Event('input', {{ bubbles: true }}));
  input.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return {{ ok: input.value === {text} }};
}})()"#,
        input = serde_json::to_string(D_INPUT).unwrap_or_default(),
        text = serde_json::to_string(text).unwrap_or_default(),
    )
}

/// `dom.CLICK_SEND`.
fn click_send_script() -> String {
    format!(
        r#"(() => {{
  const input = document.querySelector({input});
  if (!input) return 'no-input';
  const form = input.closest('form');
  const scope = form || document;
  const buttons = [...scope.querySelectorAll('button')];
  const send = buttons.find(b => {{
    const label = (b.getAttribute('aria-label') || b.innerText || '').toLowerCase();
    return /send/.test(label) && !b.disabled;
  }});
  if (!send) return 'no-send';
  send.click();
  return 'clicked';
}})()"#,
        input = serde_json::to_string(D_INPUT).unwrap_or_default(),
    )
}

/// `dom.INPUT_EMPTY`.
fn input_empty_script() -> String {
    format!(
        "!(document.querySelector({}) || {{ value: '' }}).value",
        serde_json::to_string(D_INPUT).unwrap_or_default()
    )
}

/// `dom.attachFileScript(b64, mime, filename)`.
fn attach_file_script(b64: &str, mime: &str, filename: &str) -> String {
    format!(
        r#"(async () => {{
  const input = document.querySelector({file_input});
  if (!input) return {{ ok: false, err: 'no file input' }};
  try {{
    const bytes = Uint8Array.from(atob({b64}), (c) => c.charCodeAt(0));
    const file = new File([bytes], {filename}, {{ type: {mime} }});
    const dt = new DataTransfer();
    dt.items.add(file);
    input.files = dt.files;
    input.dispatchEvent(new Event('change', {{ bubbles: true }}));
    return {{ ok: true }};
  }} catch (e) {{ return {{ ok: false, err: String(e && e.message || e) }}; }}
}})()"#,
        file_input = serde_json::to_string("input[type=\"file\"]").unwrap_or_default(),
        b64 = serde_json::to_string(b64).unwrap_or_default(),
        filename = serde_json::to_string(filename).unwrap_or_default(),
        mime = serde_json::to_string(mime).unwrap_or_default(),
    )
}

/// `renewSession(rawCookieHeader, { wakeVm })`.
async fn renew_session(
    state: &Arc<AppState>,
    raw_cookie: &str,
) -> Result<(String, Value), MuseError> {
    let mut jar: Vec<(String, String)> = muse::parse_cookie_pairs(raw_cookie).into_iter().fold(
        Vec::new(),
        |mut acc, (name, value)| {
            match acc.iter_mut().find(|(existing, _)| *existing == name) {
                Some(slot) => slot.1 = value,
                None => acc.push((name, value)),
            }
            acc
        },
    );

    let request = state
        .http
        .get(muse::SESSION_API)
        .timeout(Duration::from_secs(15))
        .header("User-Agent", muse::MUSE_USER_AGENT)
        .header("Origin", muse::SITE)
        .header("Referer", muse::NEW_THREAD_URL)
        .header("Accept", "application/json")
        .header("Cookie", muse::cookie_header_of(&jar));
    let response = request
        .send()
        .await
        .map_err(|e| MuseError::Upstream(format!("muse.ai session endpoint unreachable: {e}")))?;

    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return Err(MuseError::Auth(format!(
            "muse.ai session rejected (HTTP {status}); cookies are no longer valid"
        )));
    }
    if status >= 400 {
        return Err(MuseError::Upstream(format!(
            "muse.ai session endpoint returned HTTP {status}"
        )));
    }

    for value in response.headers().get_all("set-cookie") {
        let Ok(line) = value.to_str() else { continue };
        if let Some(pair) = muse::parse_set_cookie(line) {
            if pair.value.is_empty() {
                continue;
            }
            match jar.iter_mut().find(|(name, _)| *name == pair.name) {
                Some(slot) => slot.1 = pair.value,
                None => jar.push((pair.name, pair.value)),
            }
        }
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body_json: Value = if content_type.starts_with("application/json") {
        response.json().await.unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };

    let vm_id = body_json.get("vm_id").filter(|v| !v.is_null()).cloned();
    let vm_state = body_json
        .get("vm_state")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut meta = json!({
        "session_status": body_json.get("status").cloned().unwrap_or(Value::Null),
        "vm_id": vm_id.clone().unwrap_or(Value::Null),
        "vm_state": vm_state.clone().map(Value::String).unwrap_or(Value::Null),
    });

    if let Some(vm_id) = vm_id {
        if vm_state.as_deref() != Some("DISABLED") {
            let wake = state
                .http
                .post(muse::VM_WAKE_API)
                .timeout(Duration::from_secs(15))
                .header("User-Agent", muse::MUSE_USER_AGENT)
                .header("Origin", muse::SITE)
                .header("Referer", muse::NEW_THREAD_URL)
                .header("Content-Type", "application/json")
                .header("Cookie", muse::cookie_header_of(&jar))
                .body(
                    json!({
                        "vm_id": vm_id,
                        "retry_count": 0,
                        "connect_attempt_id": db_repos::new_id(),
                    })
                    .to_string(),
                )
                .send()
                .await;
            meta["vm_wake_ok"] = json!(wake.map(|r| r.status().as_u16() == 200).unwrap_or(false));
        }
    }

    if let Some(session_status) = meta.get("session_status").and_then(Value::as_str) {
        if session_status != "assigned" {
            meta["warning"] = json!(format!("session status \"{session_status}\""));
        }
    }
    Ok((muse::cookie_header_of(&jar), meta))
}

/// `resolveMuseCookie(credentials)`.
fn resolve_cookie(credentials: &Value) -> Option<String> {
    let direct = credentials
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let direct = if direct.is_empty() {
        credentials
            .get("cookie")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    } else {
        direct
    };
    let fallback = credentials
        .pointer("/providerSpecificData/cookie")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let raw = if direct.is_empty() { fallback } else { direct };
    if raw.is_empty() {
        return None;
    }
    Some(normalize_cookie_input(&raw))
}

/// `normalizeCookieHeaderInput` — a pasted JSON array becomes a header.
fn normalize_cookie_input(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("cookie:")
        .or_else(|| trimmed.strip_prefix("Cookie:"))
        .unwrap_or(trimmed)
        .trim();
    if let Ok(value) = serde_json::from_str::<Value>(stripped) {
        let cookies = browser_cdp_core::cookies_from_json(&value);
        if !cookies.is_empty() {
            return cookies
                .iter()
                .map(|cookie| format!("{}={}", cookie.name, cookie.value))
                .collect::<Vec<_>>()
                .join("; ");
        }
    }
    stripped.to_string()
}

/// `waitForThreadReady(page)`.
async fn wait_for_thread_ready(browser: &Browser) -> Result<Value, MuseError> {
    let page = browser.page();
    let deadline = tokio::time::Instant::now() + PAGE_READY_TIMEOUT_MS;
    let mut last = json!({});
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Ok(state) = page
            .evaluate(&page_state_script(), Duration::from_secs(10))
            .await
        {
            last = state.clone();
            if state.get("ready").and_then(Value::as_bool) == Some(true) {
                return Ok(state);
            }
        }
    }
    let head = last
        .get("head")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if D_LOGIN_HINTS.iter().any(|hint| head.contains(hint)) {
        return Err(MuseError::Auth(
            "muse.ai redirected to login; cookies are no longer valid".into(),
        ));
    }
    Err(MuseError::Timeout(
        "muse.ai page did not become ready".into(),
    ))
}

/// `readChatState(page)` including the quota classification.
async fn read_chat_state(browser: &Browser) -> Result<Value, MuseError> {
    let page = browser.page();
    let state = page
        .evaluate(&chat_state_script(), Duration::from_secs(10))
        .await
        .map_err(|e| MuseError::Upstream(e.to_string()))?;
    let tail = state.get("tail").and_then(Value::as_str).unwrap_or("");
    let lower = tail.to_lowercase();
    if let Some(hit) = D_QUOTA_HINTS.iter().find(|hint| lower.contains(*hint)) {
        let reply = state.get("lastText").and_then(Value::as_str).unwrap_or("");
        let generating = state.get("generating").and_then(Value::as_bool) == Some(true);
        // Only a finished agent reply that itself says so counts; the page tail
        // also carries the prompt and the sidebar.
        if !generating && reply.to_lowercase().contains(hit) {
            let index = lower.find(hit).unwrap_or(0);
            let start = index.saturating_sub(120);
            let end = (index + 120).min(tail.len());
            let snippet = tail
                .get(start..end)
                .unwrap_or("")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            return Err(MuseError::Quota(format!(
                "muse.ai reports the account is out of quota: …{snippet}…"
            )));
        }
    }
    Ok(state)
}

/// `attachImages(page, images)`.
async fn attach_images(
    state: &Arc<AppState>,
    browser: &Browser,
    images: &[String],
) -> Result<usize, MuseError> {
    if images.is_empty() {
        return Ok(0);
    }
    let page = browser.page();
    let mut attached = 0usize;
    let mut failed = 0usize;
    for (index, reference) in images.iter().take(MAX_CHAT_IMAGES).enumerate() {
        let resolved = match muse::classify_image_ref(reference) {
            Some(muse::ImageRef::Data { b64, mime }) => Some((b64, mime)),
            Some(muse::ImageRef::Remote(url)) => fetch_image(state, &url).await,
            None => None,
        };
        let Some((b64, mime)) = resolved else {
            failed += 1;
            continue;
        };
        let ext = mime
            .split('/')
            .nth(1)
            .unwrap_or("png")
            .replace("jpeg", "jpg");
        let result = page
            .evaluate(
                &attach_file_script(&b64, &mime, &format!("input_{index}.{ext}")),
                Duration::from_secs(30),
            )
            .await;
        match result {
            Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true) => attached += 1,
            Ok(value) => {
                return Err(MuseError::Upstream(format!(
                    "failed to attach image: {}",
                    value
                        .get("err")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                )))
            }
            Err(message) => {
                return Err(MuseError::Upstream(format!(
                    "failed to attach image: {message}"
                )))
            }
        }
    }
    if attached == 0 && failed > 0 {
        return Err(MuseError::Upstream(format!(
            "could not download any input image ({failed} failed — check the URLs)"
        )));
    }
    if attached > 0 {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(attached)
}

/// `resolveImageRef`'s HTTP branch.
async fn fetch_image(state: &Arc<AppState>, url: &str) -> Option<(String, String)> {
    use base64::Engine;
    let response = state
        .http
        .get(url)
        .timeout(Duration::from_secs(30))
        .header(
            "User-Agent",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36",
        )
        .header("Accept", "image/*")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("image/png")
        .split(';')
        .next()
        .unwrap_or("image/png")
        .trim()
        .to_string();
    if !mime.starts_with("image/") {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    Some((
        base64::engine::general_purpose::STANDARD.encode(bytes),
        mime,
    ))
}

/// `sendPrompt(page, prompt)`.
async fn send_prompt(browser: &Browser, prompt: &str) -> Result<(), MuseError> {
    let page = browser.page();
    let filled = page
        .evaluate(&fill_input_script(prompt), Duration::from_secs(20))
        .await
        .map_err(|e| MuseError::Upstream(e.to_string()))?;
    if filled.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(MuseError::Upstream(format!(
            "cannot fill muse.ai chat input: {}",
            filled
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(value) = page
            .evaluate(&click_send_script(), Duration::from_secs(10))
            .await
        {
            if value.as_str() == Some("clicked") {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // `page.keyboard.press("Enter")` — the same submit without a click target.
    let _ = page
        .evaluate(
            "(() => { const i = document.querySelector('textarea'); if (!i) return false; \
             i.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true})); \
             const f = i.closest('form'); if (f && f.requestSubmit) { f.requestSubmit(); return true; } \
             i.form && i.form.submit && i.form.submit(); return true; })()",
            Duration::from_secs(10),
        )
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let empty = page
        .evaluate(&input_empty_script(), Duration::from_secs(10))
        .await
        .unwrap_or(json!(false));
    if empty.as_bool() != Some(true) {
        return Err(MuseError::Upstream(
            "send button not found and Enter did not submit".into(),
        ));
    }
    Ok(())
}

/// `pollChat({page, base, onDelta})`.
async fn poll_chat(
    browser: &Browser,
    base: &Value,
    mut on_delta: impl FnMut(&str),
) -> Result<String, MuseError> {
    let base_count = base.get("agentCount").and_then(Value::as_u64).unwrap_or(0);
    let base_text = base.get("lastText").and_then(Value::as_str).unwrap_or("");
    let mut tracker = PollTracker::new(base_count, base_text);
    let started = tokio::time::Instant::now();

    loop {
        let elapsed = started.elapsed();
        if elapsed > CHAT_TIMEOUT_MS {
            return Err(MuseError::Timeout("assistant reply timed out".into()));
        }
        if !tracker.got_first() && elapsed > FIRST_TOKEN_TIMEOUT_MS {
            return Err(MuseError::Timeout("no first token from assistant".into()));
        }
        tokio::time::sleep(POLL_INTERVAL_MS).await;

        let state = read_chat_state(browser).await?;
        if state.get("approval").and_then(Value::as_bool) == Some(true) {
            let _ = browser
                .page()
                .evaluate(&deny_approvals_script(), Duration::from_secs(10))
                .await;
            continue;
        }
        let text = state.get("lastText").and_then(Value::as_str).unwrap_or("");
        let count = state.get("agentCount").and_then(Value::as_u64).unwrap_or(0);
        let generating = state.get("generating").and_then(Value::as_bool) == Some(true);
        let (delta, done) = tracker.observe(count, text, generating);
        if let Some(delta) = delta {
            on_delta(&delta);
        }
        if done {
            return Ok(tracker.emitted().to_string());
        }
        if !tracker.got_first() && elapsed > STALL_AFTER_MS {
            let tail = state.get("tail").and_then(Value::as_str).unwrap_or("");
            if D_STALL_HINTS.iter().any(|hint| tail.contains(hint)) {
                return Err(MuseError::Timeout(
                    "upstream workspace is stuck connecting".into(),
                ));
            }
        }
    }
}

/// The `Attempt` for a `MuseError`, with the source's status mapping.
fn failure(error: MuseError) -> Attempt {
    let status = muse::status_for_error(&error);
    let message = error.message();
    match error {
        MuseError::Aborted => Attempt::Failed {
            status: 499,
            error_text: message.clone(),
            response: error_response(axum::http::StatusCode::BAD_REQUEST, &message),
            retry_after: None,
        },
        MuseError::Upstream(ref text) if text.contains("could not download any input image") => {
            Attempt::Failed {
                status,
                error_text: message.clone(),
                response: error_response(axum::http::StatusCode::BAD_GATEWAY, &message),
                retry_after: None,
            }
        }
        _ => Attempt::Failed {
            status,
            response: error_response(
                axum::http::StatusCode::from_u16(status)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                &message,
            ),
            error_text: message,
            retry_after: None,
        },
    }
}

/// The 503 the source returns when the host has no browser binary.
fn no_browser() -> Attempt {
    Attempt::Failed {
        status: 503,
        error_text: "Muse Web needs a Chrome/Chromium binary".into(),
        response: error_response(
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "Muse Web needs a Chrome/Chromium binary. Install Google Chrome, set \
             FIVEROUTER_BROWSER_BIN or CHROME_PATH to an existing Chrome, or run \
             `npx playwright-core install chromium`.",
        ),
        retry_after: None,
    }
}

/// `execute({model, body, stream, credentials})`.
pub async fn attempt_muse_web(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    stream: bool,
) -> Attempt {
    let body = &opts.body;
    // The Hatch agent ignores prompt-level tool contracts; fail fast rather
    // than emulate them.
    if let Some(tools) = body.get("tools") {
        let empty = tools.as_array().is_some_and(|list| list.is_empty());
        if tools.is_null() || !empty {
            return Attempt::Failed {
                status: 400,
                error_text: "Muse Web does not support OpenAI function tools".into(),
                response: error_response(
                    axum::http::StatusCode::BAD_REQUEST,
                    "Muse Web does not support OpenAI function tools",
                ),
                retry_after: None,
            };
        }
    }
    if let Some(functions) = body.get("functions") {
        let empty = functions.as_array().is_some_and(|list| list.is_empty());
        if functions.is_null() || !empty {
            return Attempt::Failed {
                status: 400,
                error_text: "Muse Web does not support legacy function tools".into(),
                response: error_response(
                    axum::http::StatusCode::BAD_REQUEST,
                    "Muse Web does not support legacy function tools",
                ),
                retry_after: None,
            };
        }
    }

    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let (prompt, images) = flatten_messages(&messages);
    if prompt.is_empty() {
        return Attempt::Failed {
            status: 400,
            error_text: "No user message found".into(),
            response: error_response(axum::http::StatusCode::BAD_REQUEST, "No user message found"),
            retry_after: None,
        };
    }
    let model_id = if opts.model.trim().is_empty() {
        DEFAULT_MODEL_ID
    } else {
        opts.model.trim()
    };

    let Some(raw_cookie) = resolve_cookie(&opts.credentials) else {
        return failure(MuseError::Auth("Missing muse.ai cookies".into()));
    };
    let (cookie_header, _meta) = match renew_session(state, &raw_cookie).await {
        Ok(renewed) => renewed,
        Err(error) => return failure(error),
    };

    if browser_cdp_core::browser_unavailable().is_some() {
        return no_browser();
    }
    let browser = match Browser::launch(LaunchOptions {
        headless: true,
        user_agent: muse::MUSE_USER_AGENT.to_string(),
        locale: "en-US".into(),
        timezone: "America/New_York".into(),
        viewport: (1280, 800),
    })
    .await
    {
        Ok(browser) => browser,
        Err(message) => {
            if browser_cdp_core::is_missing_browser(&message) {
                return no_browser();
            }
            return failure(MuseError::Upstream(message));
        }
    };

    // Seed the freshly rotated cookies, then open the new-thread page.
    for (name, value) in muse::muse_cookie_pairs(&cookie_header) {
        let mut cookie = Cookie::for_origin(muse::SITE, &name, &value);
        cookie.domain = Some(".muse.ai".into());
        let _ = browser.page().set_cookie(&cookie).await;
    }

    let result = async {
        browser
            .page()
            .goto(muse::NEW_THREAD_URL, PAGE_READY_TIMEOUT_MS)
            .await
            .map_err(MuseError::Upstream)?;
        wait_for_thread_ready(&browser).await?;
        let base = read_chat_state(&browser).await?;
        attach_images(state, &browser, &images).await?;
        send_prompt(&browser, &prompt).await?;

        if stream {
            let now = opts.header_env.now_ms;
            let mut frames: Vec<String> = Vec::new();
            let answer = poll_chat(&browser, &base, |delta| {
                frames.push(format!(
                    "data: {}\n\n",
                    muse::stream_chunk(delta, model_id, None, now)
                ));
            })
            .await;
            let answer = match answer {
                Ok(answer) => answer,
                Err(error) => {
                    frames.push(format!(
                        "data: {}\n\n",
                        json!({"error": {"message": error.message()}})
                    ));
                    frames.push("data: [DONE]\n\n".to_string());
                    return Ok::<_, MuseError>(stream_response(frames));
                }
            };
            let _ = answer;
            frames.push(format!(
                "data: {}\n\n",
                muse::stream_chunk("", model_id, Some("stop"), now)
            ));
            frames.push("data: [DONE]\n\n".to_string());
            Ok(stream_response(frames))
        } else {
            let answer = poll_chat(&browser, &base, |_| {}).await?;
            let body = chat_completion(&answer, model_id, "stop", opts.header_env.now_ms);
            Ok(json_response(body))
        }
    }
    .await;

    browser.shutdown().await;
    match result {
        Ok(response) => Attempt::Success(response),
        Err(error) => failure(error),
    }
}

// ── Media generation ───────────────────────────────────────────────────────

/// `dom.LAST_BUBBLE_MEDIA`, verbatim — every candidate URL in the last bubble.
fn last_bubble_media_script() -> String {
    format!(
        r#"(() => {{
  const bubbles = [...document.querySelectorAll({bubble})];
  const b = bubbles.length ? bubbles[bubbles.length - 1] : null;
  if (!b) return {{ links: [], html: '' }};
  const urls = [];
  const push = (u) => {{ if (u && !urls.includes(u)) urls.push(u); }};
  b.querySelectorAll('video, source').forEach(m => push(m.currentSrc || m.src || ''));
  b.querySelectorAll('a[href]').forEach(a => push(a.href || ''));
  b.querySelectorAll('img').forEach(m => push(m.currentSrc || m.src || ''));
  const text = b.innerText || '';
  const re = /https?:\/\/[^\s)<>"']+/g;
  let mm; while ((mm = re.exec(text))) push(mm[0]);
  return {{ links: urls, html: (b.outerHTML || '').slice(0, 2000) }};
}})()"#,
        bubble = serde_json::to_string(D_AGENT_BUBBLE).unwrap_or_default(),
    )
}

/// `dom.fetchAsBase64Script(url)` — fetch a (possibly `blob:`) URL in-page.
fn fetch_as_base64_script(url: &str) -> String {
    format!(
        r#"(async () => {{
  try {{
    const r = await fetch({url});
    const b = await r.blob();
    const buf = new Uint8Array(await b.arrayBuffer());
    let s = '';
    for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
    return {{ ok: true, mime: b.type || '', b64: btoa(s) }};
  }} catch (e) {{ return {{ ok: false, err: String(e) }}; }}
}})()"#,
        url = serde_json::to_string(url).unwrap_or_default(),
    )
}

/// One generated item, as `generateMedia` returns it.
#[derive(Debug, Clone)]
pub struct GeneratedMedia {
    pub b64: String,
    pub mime: String,
    pub width: Option<u64>,
    pub height: Option<u64>,
}

/// `generateMedia({prompt, kind, size, duration, n, images, credentials})`.
///
/// One browser and one thread page per item, exactly like the source: the agent
/// is stateful per thread, so reusing a page would carry the previous image into
/// the next request.
pub struct MediaRequest<'a> {
    pub prompt: &'a str,
    pub kind: &'a str,
    pub size: Option<&'a str>,
    pub duration: Option<&'a str>,
    pub count: usize,
    pub images: &'a [String],
}

pub async fn generate_media(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    request: &MediaRequest<'_>,
) -> Result<Vec<GeneratedMedia>, MuseError> {
    let MediaRequest {
        prompt,
        kind,
        size,
        duration,
        count,
        images,
    } = *request;
    if prompt.is_empty() {
        return Err(MuseError::Upstream(
            "prompt is required for media generation".into(),
        ));
    }
    let media_prompt = muse::media_prompt(prompt, kind, size, duration, !images.is_empty());
    let timeout_ms = if kind == "video" {
        muse::VIDEO_TIMEOUT_MS
    } else {
        muse::IMAGE_TIMEOUT_MS
    };

    let Some(raw_cookie) = resolve_cookie(&opts.credentials) else {
        return Err(MuseError::Auth("Missing muse.ai cookies".into()));
    };
    let (cookie_header, _meta) = renew_session(state, &raw_cookie).await?;
    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return Err(MuseError::Upstream(reason));
    }

    let mut results: Vec<GeneratedMedia> = Vec::new();
    for _ in 0..count.max(1) {
        let browser = Browser::launch(LaunchOptions {
            headless: true,
            user_agent: muse::MUSE_USER_AGENT.to_string(),
            locale: "en-US".into(),
            timezone: "America/New_York".into(),
            viewport: (1280, 800),
        })
        .await
        .map_err(MuseError::Upstream)?;

        for (name, value) in muse::muse_cookie_pairs(&cookie_header) {
            let mut cookie = Cookie::for_origin(muse::SITE, &name, &value);
            cookie.domain = Some(".muse.ai".into());
            let _ = browser.page().set_cookie(&cookie).await;
        }

        let outcome = async {
            browser
                .page()
                .goto(muse::NEW_THREAD_URL, PAGE_READY_TIMEOUT_MS)
                .await
                .map_err(MuseError::Upstream)?;
            wait_for_thread_ready(&browser).await?;
            let base = read_chat_state(&browser).await?;
            attach_images(state, &browser, images).await?;
            send_prompt(&browser, &media_prompt).await?;
            wait_for_media(&browser, &base, kind, timeout_ms).await
        }
        .await;
        browser.shutdown().await;

        results.push(outcome?);
    }
    Ok(results)
}

/// `waitForMedia({page, base, kind, timeoutMs})`.
async fn wait_for_media(
    browser: &Browser,
    base: &Value,
    kind: &str,
    timeout_ms: u64,
) -> Result<GeneratedMedia, MuseError> {
    let page = browser.page();
    let mut tracker = muse::MediaTracker::new(kind, base, timeout_ms);
    let mut asked = false;
    loop {
        tokio::time::sleep(Duration::from_millis(muse::MEDIA_POLL_MS)).await;
        let state = read_chat_state(browser).await?;
        if state.get("approval").and_then(Value::as_bool) == Some(true) {
            // The media would otherwise become a public link.
            let _ = page
                .evaluate(&deny_approvals_script(), Duration::from_secs(10))
                .await;
            continue;
        }
        match tracker.poll(&state, std::time::Instant::now()) {
            muse::MediaPollVerdict::Waiting => {}
            muse::MediaPollVerdict::Ready(attachment) => {
                return download_media(browser, &attachment, kind).await;
            }
            muse::MediaPollVerdict::AskForAttachment(prompt) => {
                send_prompt(browser, &prompt).await?;
                asked = true;
            }
            muse::MediaPollVerdict::TextOnly(text) => {
                // Before giving up, the bubble may carry the media as a link.
                let probe = page
                    .evaluate(&last_bubble_media_script(), Duration::from_secs(10))
                    .await
                    .unwrap_or(json!({"links": []}));
                let links: Vec<String> = probe
                    .get("links")
                    .and_then(Value::as_array)
                    .map(|list| {
                        list.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(url) = muse::pick_media_url(&links, kind) {
                    let attachment = muse::Attachment {
                        tid: String::new(),
                        kind: kind.to_string(),
                        src: url,
                        width: 0,
                        height: 0,
                    };
                    return download_media(browser, &attachment, kind).await;
                }
                let _ = asked;
                return Err(MuseError::Upstream(format!(
                    "muse.ai replied with text only: {}",
                    text.chars().take(200).collect::<String>()
                )));
            }
            muse::MediaPollVerdict::Link(url) => {
                let attachment = muse::Attachment {
                    tid: String::new(),
                    kind: kind.to_string(),
                    src: url,
                    width: 0,
                    height: 0,
                };
                return download_media(browser, &attachment, kind).await;
            }
            muse::MediaPollVerdict::TimedOut { .. } => {
                return Err(MuseError::Upstream(format!("{kind} generation timed out")));
            }
        }
    }
}

/// `downloadMedia(page, att, kind)`.
async fn download_media(
    browser: &Browser,
    attachment: &muse::Attachment,
    kind: &str,
) -> Result<GeneratedMedia, MuseError> {
    let value = browser
        .page()
        .evaluate(
            &fetch_as_base64_script(&attachment.src),
            Duration::from_secs(120),
        )
        .await
        .map_err(MuseError::Upstream)?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(MuseError::Upstream(format!(
            "failed to download generated {kind}: {}",
            value
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
        )));
    }
    let mime = value
        .get("mime")
        .and_then(Value::as_str)
        .filter(|mime| !mime.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if kind == "video" {
                "video/mp4".to_string()
            } else {
                "image/png".to_string()
            }
        });
    Ok(GeneratedMedia {
        b64: value
            .get("b64")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        mime,
        width: (attachment.width > 0).then_some(attachment.width),
        height: (attachment.height > 0).then_some(attachment.height),
    })
}

fn stream_response(frames: Vec<String>) -> axum::response::Response {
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
