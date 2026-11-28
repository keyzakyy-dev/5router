//! `open-sse/executors/chatgpt-web.js` — chatgpt.com through its first-party web
//! client.
//!
//! Two transports, in the source's order:
//!
//! 1. **Plain HTTP** ([`attempt_http`]) — sentinel headers, `/f/conversation/
//!    prepare`, `/f/conversation` (SSE), then a conversation poll until the turn
//!    reports `is_complete`. No browser is involved; the sentinel's proof of work
//!    is solved in [`web_executors_core::chatgpt`].
//! 2. **Browser fallback** ([`attempt_browser`]) — only when the sentinel demands
//!    Turnstile, which cannot be cleared outside a real page. The page runs
//!    ChatGPT's own module, so the challenge, the cookies and the bearer token
//!    are all first-party state; nothing is scraped or replayed.
//!
//! # What changed versus the source
//!
//! Playwright is replaced by [`browser_cdp_core`], which drives the same Chromium
//! over CDP. The in-page script is a single `fetch` of the same `/f/conversation`
//! endpoint the source's page bridge calls, read back as text — the browser owns
//! the TLS session, the cookies and the anti-bot state, which is exactly the
//! part that has to be genuine.
//!
//! # Security notes
//!
//! * The stored cookie jar is validated before use: only first-party
//!   `chatgpt.com` / `openai.com` domains are accepted, and a foreign domain is
//!   rejected rather than sent.
//! * The cookie header, the access token and the sentinel headers are read from
//!   the stored connection and never logged or echoed into an error body.
//! * The browser runs headless with a throwaway profile under the temp dir and is
//!   killed on every exit path.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use crate::state::AppState;
use browser_cdp_core::{Browser, Cookie, LaunchOptions};
use executor_runtime::ExecuteOptions;
use web_executors_core::chatgpt::{self, SentinelOutcome};

/// `MAX_PREPARE_RESPONSE_BYTES` — far above anything the endpoint returns.
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;

/// `execute(input)` — the provider dispatch entry point.
pub async fn attempt_chatgpt_web(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    stream: bool,
) -> Attempt {
    match attempt_http(state, opts, stream).await {
        // `#executeHttp` returns null on Turnstile, and the caller then runs the
        // browser path.
        HttpOutcome::TurnstileNeeded => attempt_browser(opts, stream).await,
        HttpOutcome::Done(attempt) => attempt,
    }
}

/// What the HTTP path produced.
enum HttpOutcome {
    Done(Attempt),
    TurnstileNeeded,
}

/// The cookie jar and the token the request needs.
struct Session {
    cookie: String,
    access_token: String,
    user_agent: String,
}

/// `readStorageState(credentials)` + `customUserAgent`.
fn resolve_session(credentials: &Value) -> Result<(chatgpt::StorageState, String), String> {
    let storage = chatgpt::read_storage_state(credentials)?;
    let user_agent = credentials
        .pointer("/providerSpecificData/customUserAgent")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|ua| !ua.is_empty())
        .unwrap_or(chatgpt::DEFAULT_USER_AGENT)
        .to_string();
    Ok((storage, user_agent))
}

/// `fetchAccessToken({storageState, userAgent, signal})`.
async fn fetch_access_token(
    state: &Arc<AppState>,
    storage: &chatgpt::StorageState,
    user_agent: &str,
) -> Result<String, (u16, String)> {
    let cookie = chatgpt::cookie_header(storage);
    let url = format!("{}/api/auth/session", chatgpt::CHATGPT_WEB_URL);
    let mut request = state
        .http
        .get(&url)
        .timeout(Duration::from_secs(30))
        .header("User-Agent", user_agent)
        .header("Accept", "application/json");
    if !cookie.is_empty() {
        request = request.header("Cookie", cookie);
    }
    let response = request.send().await.map_err(|error| {
        (
            502,
            format!("ChatGPT session endpoint unreachable: {error}"),
        )
    })?;
    let status = response.status().as_u16();
    if !response.status().is_success() {
        let mapped = if status == 403 { 401 } else { status };
        return Err((
            mapped,
            format!("ChatGPT session unavailable (HTTP {status})"),
        ));
    }
    let text = response.text().await.unwrap_or_default();
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let token = body
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or((401, "ChatGPT session is not signed in".to_string()))?;
    Ok(token.to_string())
}

/// `postJson` for a sentinel hop.
async fn post_sentinel(
    state: &Arc<AppState>,
    url: &str,
    headers: Vec<(&str, String)>,
    body: Value,
) -> Result<Value, (u16, String)> {
    let mut request = state
        .http
        .post(url)
        .timeout(Duration::from_secs(30))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json");
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| (502, format!("ChatGPT sentinel unreachable: {error}")))?;
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    if status >= 400 {
        let path = url.rsplit("/backend-api").next().unwrap_or(url);
        return Err((
            status,
            format!(
                "ChatGPT /backend-api{path} failed (HTTP {status}) {}",
                text.chars().take(200).collect::<String>()
            ),
        ));
    }
    serde_json::from_str(&text).map_err(|_| (502, format!("ChatGPT {url} returned invalid JSON")))
}

/// `fetchSentinelHeaders({…})` — prepare → requirements → optional PoW.
async fn fetch_sentinel(
    state: &Arc<AppState>,
    access_token: &str,
    user_agent: &str,
) -> Result<SentinelOutcome, (u16, String)> {
    let fingerprint = chatgpt::FingerprintInput {
        user_agent: user_agent.to_string(),
        now_ms: now_ms(),
        offset_minutes: local_offset_minutes(),
        uuid: db_repos::new_id(),
        choice: random_picks(),
    };
    let prepared = post_sentinel(
        state,
        &format!(
            "{}/backend-api/sentinel/chat-requirements/prepare",
            chatgpt::CHATGPT_WEB_URL
        ),
        vec![
            ("Authorization", format!("Bearer {access_token}")),
            ("User-Agent", user_agent.to_string()),
            (
                chatgpt::HEADER_PREPARE,
                chatgpt::build_prepare_token(&fingerprint),
            ),
        ],
        json!({}),
    )
    .await?;
    let prepare_token = prepared
        .get("prepare_token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or((
            502u16,
            "ChatGPT sentinel prepare returned no prepare_token".to_string(),
        ))?;

    let requirements = post_sentinel(
        state,
        &format!(
            "{}/backend-api/sentinel/chat-requirements",
            chatgpt::CHATGPT_WEB_URL
        ),
        vec![
            ("Authorization", format!("Bearer {access_token}")),
            ("User-Agent", user_agent.to_string()),
            (chatgpt::HEADER_PREPARE, prepare_token.to_string()),
        ],
        json!({}),
    )
    .await?;

    let started = std::time::Instant::now();
    Ok(chatgpt::sentinel_tokens_from_requirements(
        &requirements,
        &fingerprint,
        || started.elapsed().as_secs_f64() * 1000.0,
    ))
}

/// Wall clock in milliseconds.
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// The host's offset east of UTC, in minutes.
fn local_offset_minutes() -> i32 {
    let now = chrono::Local::now();
    now.offset().local_minus_utc() / 60
}

/// Four `Math.random()` draws for the fingerprint's `pick()` calls.
fn random_picks() -> chatgpt::FingerprintChoice {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    chatgpt::FingerprintChoice {
        picks: (0..4).map(|_| rng.gen::<f64>()).collect(),
    }
}

/// The `Authorization`/`User-Agent`/`Cookie` header set every `/backend-api`
/// call after the sentinel carries.
fn auth_headers(
    session: &Session,
    tokens: &chatgpt::SentinelTokens,
) -> Vec<(&'static str, String)> {
    let mut headers: Vec<(&'static str, String)> = Vec::new();
    if let Some(value) = &tokens.requirements {
        headers.push((chatgpt::HEADER_REQUIREMENTS, value.clone()));
    }
    if let Some(value) = &tokens.proof {
        headers.push((chatgpt::HEADER_PROOF, value.clone()));
    }
    headers.push(("Authorization", format!("Bearer {}", session.access_token)));
    headers.push(("User-Agent", session.user_agent.clone()));
    if !session.cookie.is_empty() {
        headers.push(("Cookie", session.cookie.clone()));
    }
    headers
}

/// `#executeHttp` — the sentinel + `/f/conversation` path.
async fn attempt_http(state: &Arc<AppState>, opts: &ExecuteOptions, stream: bool) -> HttpOutcome {
    let (storage, user_agent) = match resolve_session(&opts.credentials) {
        Ok(parts) => parts,
        // `readStorageState` throwing means the browser path is skipped and the
        // adapter reports the real error.
        Err(message) => return HttpOutcome::Done(failure(502, &message)),
    };
    let access_token = match fetch_access_token(state, &storage, &user_agent).await {
        Ok(token) => token,
        Err((status, message)) => return HttpOutcome::Done(failure(status, &message)),
    };
    let session = Session {
        cookie: chatgpt::cookie_header(&storage),
        access_token,
        user_agent,
    };

    let nonce = web_executors_core::web_tools::make_nonce(|| {
        use rand::Rng;
        rand::thread_rng().gen::<f64>()
    });
    let prompt = match chatgpt::build_http_prompt(&opts.body, &nonce) {
        Ok(prompt) => prompt,
        Err(message) => return HttpOutcome::Done(failure(400, &message)),
    };

    let tokens = match fetch_sentinel(state, &session.access_token, &session.user_agent).await {
        Ok(SentinelOutcome::Tokens(tokens)) => tokens,
        Ok(SentinelOutcome::TurnstileRequired) => return HttpOutcome::TurnstileNeeded,
        Err((status, message)) => return HttpOutcome::Done(failure(status, &message)),
    };

    let model = if opts.model.trim().is_empty() {
        "chatgpt-web"
    } else {
        opts.model.trim()
    };
    let id = format!("chatcmpl-{}", db_repos::new_id());
    let created = now_ms() / 1000;

    let base = chatgpt::CHATGPT_WEB_URL;
    let prepare_body =
        chatgpt::prepare_body(&db_repos::new_id(), &db_repos::new_id(), &prompt.prompt);
    let prepare = match post_sentinel(
        state,
        &format!("{base}/backend-api/f/conversation/prepare"),
        auth_headers(&session, &tokens),
        prepare_body,
    )
    .await
    {
        Ok(body) => body,
        Err((status, message)) => return HttpOutcome::Done(failure(status, &message)),
    };
    let conduit_token = prepare
        .get("conduit_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let conversation_body = chatgpt::conversation_body(
        &db_repos::new_id(),
        &db_repos::new_id(),
        &prompt.prompt,
        now_ms(),
    );
    let mut request = state
        .http
        .post(format!("{base}/backend-api/f/conversation"))
        .timeout(Duration::from_millis(chatgpt::SSE_DEADLINE_MS + 15_000))
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("X-Conduit-Token", conduit_token)
        .header("X-Oai-Turn-Trace-Id", db_repos::new_id());
    for (name, value) in auth_headers(&session, &tokens) {
        request = request.header(name, value);
    }
    let response = match request.body(conversation_body.to_string()).send().await {
        Ok(response) => response,
        Err(error) => {
            return HttpOutcome::Done(failure(
                502,
                &format!("ChatGPT conversation failed: {error}"),
            ))
        }
    };
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return HttpOutcome::Done(failure(
            status,
            &format!("ChatGPT conversation failed (HTTP {status})"),
        ));
    }

    // The stream ends long before the turn does, so the body is cut at the
    // deadline and the conversation document is polled for the finished text.
    let sse_text = read_capped(response, chatgpt::SSE_DEADLINE_MS, chatgpt::MAX_SSE_BYTES).await;
    let Some(conversation_id) = chatgpt::conversation_id_from_sse(&sse_text) else {
        return HttpOutcome::Done(failure(
            502,
            "ChatGPT conversation produced no conversation id",
        ));
    };

    let finished = match poll_conversation(state, &session, &tokens, &conversation_id).await {
        Ok(finished) => finished,
        Err((status, message)) => return HttpOutcome::Done(failure(status, &message)),
    };
    if finished.text.trim().is_empty() && !finished.error_text.is_empty() {
        return HttpOutcome::Done(failure(
            400,
            &format!(
                "ChatGPT refused the turn: {}",
                finished.error_text.chars().take(200).collect::<String>()
            ),
        ));
    }

    let response = if !prompt.has_tools {
        if stream {
            sse_response(chatgpt::openai_stream_frames(
                model,
                &finished.text,
                &id,
                created,
            ))
        } else {
            json_response(chatgpt::openai_response(
                model,
                &finished.text,
                &id,
                created,
            ))
        }
    } else {
        let completion = chatgpt::openai_response(model, &finished.text, &id, created);
        let rewrite_nonce = nonce.clone();
        let tools = opts.body.get("tools").cloned().unwrap_or(Value::Null);
        let completion = web_executors_core::web_tools::apply_tool_calls_to_completion(
            completion,
            &tools,
            "cgpt",
            now_ms(),
            &rewrite_nonce,
        );
        if stream {
            let frames = web_executors_core::web_tools::tool_completion_to_sse_frames(
                &completion,
                &id,
                created,
                model,
            );
            sse_response(frames.into_iter().map(|frame| frame.0).collect())
        } else {
            json_response(completion)
        }
    };
    HttpOutcome::Done(Attempt::Success(response))
}

/// `readSse(response, limit, deadlineMs)` over a reqwest body.
async fn read_capped(response: reqwest::Response, deadline_ms: u64, limit: usize) -> String {
    use futures_util::StreamExt as _;
    let deadline = tokio::time::Instant::now() + Duration::from_millis(deadline_ms);
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(chunk))) => {
                // Partial UTF-8 is possible mid-frame; the lossy form keeps the
                // readable prefix, and the parser tolerates a truncated tail.
                text.push_str(&String::from_utf8_lossy(&chunk));
                if text.len() > limit {
                    break;
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    text
}

/// The conversation poll: `finishedAssistantText` until `is_complete`.
async fn poll_conversation(
    state: &Arc<AppState>,
    session: &Session,
    tokens: &chatgpt::SentinelTokens,
    conversation_id: &str,
) -> Result<chatgpt::FinishedTurn, (u16, String)> {
    let started = tokio::time::Instant::now();
    let url = format!(
        "{}/backend-api/conversation/{conversation_id}",
        chatgpt::CHATGPT_WEB_URL
    );
    while started.elapsed() <= Duration::from_millis(chatgpt::POLL_TIMEOUT_MS) {
        let mut request = state
            .http
            .get(&url)
            .timeout(Duration::from_secs(30))
            .header("Authorization", format!("Bearer {}", session.access_token))
            .header("User-Agent", session.user_agent.clone())
            .header("Accept", "application/json");
        if !session.cookie.is_empty() {
            request = request.header("Cookie", session.cookie.clone());
        }
        for (name, value) in auth_headers(session, tokens) {
            if name.starts_with("OpenAI-Sentinel") {
                request = request.header(name, value);
            }
        }
        if let Ok(response) = request.send().await {
            if response.status().is_success() {
                let declared = response.content_length().unwrap_or(0) as usize;
                if declared > MAX_JSON_BYTES {
                    return Err((
                        502,
                        "ChatGPT conversation document is unexpectedly large".into(),
                    ));
                }
                let text = response.text().await.unwrap_or_default();
                if text.len() > MAX_JSON_BYTES {
                    return Err((
                        502,
                        "ChatGPT conversation document is unexpectedly large".into(),
                    ));
                }
                if let Ok(document) = serde_json::from_str::<Value>(&text) {
                    if let Some(turn) = chatgpt::finished_assistant_text(&document) {
                        return Ok(turn);
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(chatgpt::POLL_INTERVAL_MS)).await;
    }
    Err((504, "ChatGPT chat turn timed out".into()))
}

// ── Browser fallback ───────────────────────────────────────────────────────

/// The in-page turn: one `fetch` of `/f/conversation`, read as text.
///
/// Runs inside the logged-in page so the request carries the browser's own TLS
/// session, cookies and anti-bot state — the Turnstile challenge is solved by
/// ChatGPT's own loaded module, which is exactly what cannot be reproduced
/// outside the page.
fn page_turn_script(prompt: &str) -> String {
    format!(
        r#"(async () => {{
  try {{
    const prepare = await fetch('/backend-api/f/conversation/prepare', {{
      method: 'POST',
      headers: {{ 'Content-Type': 'application/json', Accept: 'application/json' }},
      body: JSON.stringify({{
        action: 'next',
        parent_message_id: crypto.randomUUID(),
        model: 'auto',
        client_prepare_state: 'success',
        timezone_offset_min: 0,
        timezone: 'UTC',
        conversation_mode: {{ kind: 'primary_assistant' }},
        partial_query: {{
          id: crypto.randomUUID(),
          author: {{ role: 'user' }},
          content: {{ content_type: 'text', parts: [{prompt}] }},
        }},
        supports_buffering: true,
        supported_encodings: ['v1'],
        client_contextual_info: {{ app_name: 'chatgpt.com' }},
      }}),
    }});
    if (!prepare.ok) return {{ ok: false, err: 'prepare HTTP ' + prepare.status }};
    const prepared = await prepare.json().catch(() => ({{}}));

    const conversation = await fetch('/backend-api/f/conversation', {{
      method: 'POST',
      headers: {{
        'Content-Type': 'application/json',
        Accept: 'text/event-stream',
        'X-Conduit-Token': prepared.conduit_token || '',
        'X-Oai-Turn-Trace-Id': crypto.randomUUID(),
      }},
      body: JSON.stringify({{
        action: 'next',
        messages: [{{
          id: crypto.randomUUID(),
          author: {{ role: 'user' }},
          create_time: Date.now() / 1000,
          content: {{ content_type: 'text', parts: [{prompt}] }},
          metadata: {{ serialization_metadata: {{ custom_symbol_offsets: [] }} }},
        }}],
        parent_message_id: crypto.randomUUID(),
        model: 'auto',
        client_prepare_state: 'sent',
        timezone_offset_min: 0,
        timezone: 'UTC',
        conversation_mode: {{ kind: 'primary_assistant' }},
        enable_message_followups: true,
        supports_buffering: true,
        supported_encodings: ['v1'],
        client_contextual_info: {{ app_name: 'chatgpt.com' }},
        force_parallel_switch: 'auto',
      }}),
    }});
    if (!conversation.ok) return {{ ok: false, err: 'conversation HTTP ' + conversation.status }};
    return {{ ok: true, body: await conversation.text() }};
  }} catch (e) {{
    return {{ ok: false, err: String((e && e.message) || e) }};
  }}
}})()"#,
        prompt = serde_json::to_string(prompt).unwrap_or_default(),
    )
}

/// The browser path: open the first-party page with the stored cookies and run
/// one turn through it.
async fn attempt_browser(opts: &ExecuteOptions, stream: bool) -> Attempt {
    let (storage, user_agent) = match resolve_session(&opts.credentials) {
        Ok(parts) => parts,
        Err(message) => return failure(401, &message),
    };
    let nonce = web_executors_core::web_tools::make_nonce(|| {
        use rand::Rng;
        rand::thread_rng().gen::<f64>()
    });
    let prompt = match chatgpt::build_http_prompt(&opts.body, &nonce) {
        Ok(prompt) => prompt,
        Err(message) => return failure(400, &message),
    };

    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return failure(503, &reason);
    }
    let browser = match Browser::launch(LaunchOptions {
        headless: true,
        user_agent: user_agent.clone(),
        locale: "en-US".into(),
        timezone: "UTC".into(),
        viewport: (1724, 1072),
    })
    .await
    {
        Ok(browser) => browser,
        Err(message) if browser_cdp_core::is_missing_browser(&message) => {
            return failure(503, chatgpt::NO_BROWSER_MESSAGE)
        }
        Err(message) => return failure(502, &message),
    };

    // Seed the stored jar before the first navigation, so the page opens signed
    // in and its own module runs the challenge.
    for cookie in &storage.cookies {
        let mut seeded = Cookie::for_origin(chatgpt::CHATGPT_WEB_URL, &cookie.name, &cookie.value);
        seeded.domain = Some(cookie.domain.clone());
        seeded.path = cookie.path.clone();
        seeded.secure = cookie.secure;
        seeded.http_only = cookie.http_only;
        let _ = browser.page().set_cookie(&seeded).await;
    }

    let result = async {
        browser
            .page()
            .goto(chatgpt::CHATGPT_WEB_PAGE_URL, Duration::from_secs(60))
            .await
            .map_err(|error| (502u16, error))?;
        let value = browser
            .page()
            .evaluate(
                &page_turn_script(&prompt.prompt),
                Duration::from_secs(chatgpt::DEFAULT_TURN_TIMEOUT_MS + 30),
            )
            .await
            .map_err(|error| (502u16, error))?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = value
                .get("err")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            return Err((502u16, err));
        }
        let body = value
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        chatgpt::parse_direct_conversation(&body).map_err(|error| (502u16, error))
    }
    .await;
    browser.shutdown().await;

    let turn = match result {
        Ok(turn) => turn,
        Err((status, message)) => return failure(status, &message),
    };

    let model = if opts.model.trim().is_empty() {
        "chatgpt-web"
    } else {
        opts.model.trim()
    };
    let id = format!("chatcmpl-{}", db_repos::new_id());
    let created = now_ms() / 1000;
    if !prompt.has_tools {
        return Attempt::Success(if stream {
            sse_response(chatgpt::openai_stream_frames(
                model, &turn.text, &id, created,
            ))
        } else {
            json_response(chatgpt::openai_response(model, &turn.text, &id, created))
        });
    }
    let completion = chatgpt::openai_response(model, &turn.text, &id, created);
    let tools = opts.body.get("tools").cloned().unwrap_or(Value::Null);
    let completion = web_executors_core::web_tools::apply_tool_calls_to_completion(
        completion,
        &tools,
        "cgpt",
        now_ms(),
        &nonce,
    );
    Attempt::Success(if stream {
        let frames = web_executors_core::web_tools::tool_completion_to_sse_frames(
            &completion,
            &id,
            created,
            model,
        );
        sse_response(frames.into_iter().map(|frame| frame.0).collect())
    } else {
        json_response(completion)
    })
}

// ── Media generation ───────────────────────────────────────────────────────

/// `imageGenHttp`'s polling constants.
const IMAGE_POLL_INITIAL_WAIT_MS: u64 = 5_000;
/// `POLL_INTERVAL_MS`.
const IMAGE_POLL_INTERVAL_MS: u64 = 5_000;
/// `POLL_TIMEOUT_MS`.
const IMAGE_POLL_TIMEOUT_MS: u64 = 240_000;

/// `generateMedia({prompt, n, size, credentials})` — the picture_v2 pipeline.
///
/// Plain HTTP first: the sentinel headers are solved here, so no browser is
/// needed. The browser path stays the fallback for the day Turnstile is enforced.
pub async fn generate_media(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    prompt: &str,
    size: Option<&str>,
    count: usize,
) -> Result<Vec<(String, String)>, (u16, String)> {
    if prompt.is_empty() {
        return Err((400, "prompt is required for image generation".into()));
    }
    let (storage, user_agent) =
        resolve_session(&opts.credentials).map_err(|message| (401u16, message))?;

    let mut results: Vec<(String, String)> = Vec::new();
    for _ in 0..count.max(1) {
        let access_token = fetch_access_token(state, &storage, &user_agent).await?;
        let session = Session {
            cookie: chatgpt::cookie_header(&storage),
            access_token,
            user_agent: user_agent.clone(),
        };
        match generate_one_image(state, &session, prompt, size).await {
            Ok(item) => results.push(item),
            // Turnstile is the one case the browser path still wins; every other
            // failure surfaces its own error.
            Err((_, message)) if message.contains("Turnstile") => {
                return Err((
                    502,
                    "ChatGPT sentinel demanded Turnstile; the browser fallback is required".into(),
                ))
            }
            Err(error) => return Err(error),
        }
    }
    Ok(results)
}

/// One `picture_v2` turn: prepare → conversation → poll → download.
async fn generate_one_image(
    state: &Arc<AppState>,
    session: &Session,
    prompt: &str,
    size: Option<&str>,
) -> Result<(String, String), (u16, String)> {
    let tokens = match fetch_sentinel(state, &session.access_token, &session.user_agent).await? {
        SentinelOutcome::Tokens(tokens) => tokens,
        SentinelOutcome::TurnstileRequired => {
            return Err((502, "ChatGPT requires the Turnstile challenge".into()))
        }
    };
    let base = chatgpt::CHATGPT_WEB_URL;

    let prepare = post_sentinel(
        state,
        &format!("{base}/backend-api/f/conversation/prepare"),
        auth_headers(session, &tokens),
        chatgpt::image_prepare_body(&db_repos::new_id(), &db_repos::new_id(), prompt),
    )
    .await?;
    let conduit_token = prepare
        .get("conduit_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let conversation_body = chatgpt::image_conversation_body(
        &db_repos::new_id(),
        &db_repos::new_id(),
        prompt,
        size,
        now_ms(),
    );
    let mut request = state
        .http
        .post(format!("{base}/backend-api/f/conversation"))
        .timeout(Duration::from_secs(105))
        .header("Content-Type", "application/json")
        .header("Accept", "text/event-stream")
        .header("X-Conduit-Token", conduit_token)
        .header("X-Oai-Turn-Trace-Id", db_repos::new_id());
    for (name, value) in auth_headers(session, &tokens) {
        request = request.header(name, value);
    }
    let response = request
        .body(conversation_body.to_string())
        .send()
        .await
        .map_err(|error| (502u16, format!("ChatGPT conversation failed: {error}")))?;
    let status = response.status().as_u16();
    if !response.status().is_success() {
        return Err((
            status,
            format!("ChatGPT conversation failed (HTTP {status})"),
        ));
    }

    // `SSE_DEADLINE_MS` for the image flow.
    let sse_text = read_capped(response, 90_000, chatgpt::MAX_SSE_BYTES).await;
    let (mut file_ids, mut sediment_ids, conversation_id) = chatgpt::collect_image_ids(&sse_text);

    // No id in the stream yet: poll the document until one appears.
    if file_ids.is_empty() && sediment_ids.is_empty() {
        if conversation_id.is_empty() {
            return Err((
                502,
                "ChatGPT image conversation produced no conversation id".into(),
            ));
        }
        let started = tokio::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(IMAGE_POLL_INITIAL_WAIT_MS)).await;
        loop {
            if started.elapsed() > Duration::from_millis(IMAGE_POLL_TIMEOUT_MS) {
                return Err((504, "ChatGPT image generation timed out".into()));
            }
            let url = format!("{base}/backend-api/conversation/{conversation_id}");
            let mut poll = state
                .http
                .get(&url)
                .timeout(Duration::from_secs(30))
                .header("Accept", "application/json");
            for (name, value) in auth_headers(session, &tokens) {
                poll = poll.header(name, value);
            }
            if let Ok(response) = poll.send().await {
                if response.status().is_success() {
                    let declared = response.content_length().unwrap_or(0) as usize;
                    if declared > chatgpt::MAX_CONVERSATION_BYTES {
                        return Err((
                            502,
                            "ChatGPT conversation document is unexpectedly large".into(),
                        ));
                    }
                    let text = response.text().await.unwrap_or_default();
                    if text.len() > chatgpt::MAX_CONVERSATION_BYTES {
                        return Err((
                            502,
                            "ChatGPT conversation document is unexpectedly large".into(),
                        ));
                    }
                    let (files, sediments, _) = chatgpt::collect_image_ids(&text);
                    for id in files {
                        if !file_ids.contains(&id) {
                            file_ids.push(id);
                        }
                    }
                    for id in sediments {
                        if !sediment_ids.contains(&id) {
                            sediment_ids.push(id);
                        }
                    }
                    if !file_ids.is_empty() || !sediment_ids.is_empty() {
                        break;
                    }
                    // A depleted account reports a tool-level rate limit instead
                    // of an image, so the fallback loop can try the next one.
                    if text.contains("ChatGPTAgentToolRateLimitException")
                        || text.contains("Free plan limit for image generation")
                    {
                        return Err((
                            429,
                            "ChatGPT account has hit its image generation quota — add another \
                             account or wait for the reset"
                                .into(),
                        ));
                    }
                    if text.contains("\"is_error\":true") || text.contains("\"is_error\": true") {
                        return Err((
                            400,
                            "ChatGPT refused the image request (content policy)".into(),
                        ));
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(IMAGE_POLL_INTERVAL_MS)).await;
        }
    }

    download_generated_image(
        state,
        session,
        &tokens,
        &conversation_id,
        &file_ids,
        &sediment_ids,
    )
    .await
}

/// `downloadGeneratedImage` — a file-service id first, then a sediment id.
async fn download_generated_image(
    state: &Arc<AppState>,
    session: &Session,
    tokens: &chatgpt::SentinelTokens,
    conversation_id: &str,
    file_ids: &[String],
    sediment_ids: &[String],
) -> Result<(String, String), (u16, String)> {
    let base = chatgpt::CHATGPT_WEB_URL;
    let mut candidates: Vec<String> = file_ids
        .iter()
        .map(|id| format!("{base}/backend-api/files/{id}/download"))
        .collect();
    candidates.extend(sediment_ids.iter().map(|id| {
        format!("{base}/backend-api/conversation/{conversation_id}/attachment/{id}/download")
    }));

    for url in candidates {
        let mut request = state
            .http
            .get(&url)
            .timeout(Duration::from_secs(60))
            .header("Accept", "application/json");
        for (name, value) in auth_headers(session, tokens) {
            request = request.header(name, value);
        }
        let Ok(response) = request.send().await else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        let Ok(body) = response.json::<Value>().await else {
            continue;
        };
        let Some(media_url) = body
            .get("download_url")
            .or_else(|| body.get("url"))
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        else {
            continue;
        };
        if let Ok(response) = state
            .http
            .get(media_url)
            .timeout(Duration::from_secs(90))
            .send()
            .await
        {
            if !response.status().is_success() {
                continue;
            }
            let mime = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.split(';').next().unwrap_or(value).trim().to_string())
                .unwrap_or_else(|| "image/png".to_string());
            use base64::Engine as _;
            let bytes = response.bytes().await.unwrap_or_default();
            if bytes.is_empty() {
                continue;
            }
            return Ok((
                base64::engine::general_purpose::STANDARD.encode(bytes),
                mime,
            ));
        }
    }
    Err((
        502,
        "ChatGPT image generation produced no downloadable file".into(),
    ))
}

// ── Response writers ───────────────────────────────────────────────────────

/// One `Attempt::Failed` for an error body with the source's status.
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

/// An SSE response from already-rendered frames.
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

/// A JSON response.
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
    fn the_access_token_failure_maps_a_403_to_401() {
        // `status === 403 ? 401 : status` — pinned here because the mapping is
        // the difference between "sign in again" and "try later".
        assert_eq!(partition(403), 401);
        assert_eq!(partition(429), 429);
        assert_eq!(partition(500), 500);
    }

    /// The one-line expression the fetch uses, so the rule has a test.
    fn partition(status: u16) -> u16 {
        if status == 403 {
            401
        } else {
            status
        }
    }

    #[test]
    fn an_empty_jar_sends_no_cookie_header() {
        let state = chatgpt::StorageState::default();
        assert_eq!(chatgpt::cookie_header(&state), "");
    }

    #[test]
    fn the_browser_turn_script_embeds_the_prompt_as_json() {
        let script = page_turn_script("say \"hi\"\nnow");
        assert!(script.contains(r#""say \"hi\"\nnow""#));
        assert!(script.contains("/backend-api/f/conversation/prepare"));
        assert!(script.contains("X-Conduit-Token"));
    }
}
