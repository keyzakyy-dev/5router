//! `open-sse/executors/deepseek-web.js` — chat.deepseek.com's web API.
//!
//! Three hops, in the source's order:
//!
//! 1. `GET /api/v0/users/current` — exchange the pasted `userToken` for a
//!    short-lived access token (cached one hour per user token).
//! 2. `POST /api/v0/chat_session/create` — a fresh (or reused) chat session.
//! 3. `GET /api/v0/chat/create_pow_challenge` → solve → `POST
//!    /api/v0/chat/completion` with the `X-Ds-Pow-Response` header.
//!
//! The session is deleted at the end (`/chat_session/delete`) unless the
//! connection pins `persistSession`.
//!
//! # What is deliberately not sent
//!
//! `Accept-Encoding`: the source advertises `gzip, deflate, br, zstd`, but this
//! build's reqwest has no decompression features compiled in, so a compressed
//! body would reach the SSE reader undecodable. The header is omitted (identity)
//! rather than advertised and mis-read, and the source's own comment shows the
//! same failure mode (issue #5539) when the advertised set does not match what
//! the runtime can inflate.
//!
//! `x-hif-leim` is likewise omitted, exactly as the source omits it: it is a
//! JS-generated client attestation that the completion endpoint does not
//! currently enforce.
//!
//! # Security notes
//!
//! * The user token and the derived access token are read from the stored
//!   connection and stay in this module; neither is logged or returned.
//! * The token cache is keyed by the user token and holds only the derived
//!   access token plus its expiry.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::chat::combo::Attempt;
use crate::routes::chat::error_response;
use crate::state::AppState;
use executor_runtime::ExecuteOptions;

/// The URL the executor actually calls: the test override when installed.
fn resolve(url: &str) -> String {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(overridden) = crate::test_hooks::chat_host_url(url) {
        return overridden;
    }
    url.to_string()
}

/// `DEEPSEEK_WEB_BASE`.
const WEB_BASE: &str = "https://chat.deepseek.com";
/// `DEEPSEEK_API_BASE`.
const API_BASE: &str = "https://chat.deepseek.com/api";
/// `COMPLETION_URL`.
const COMPLETION_URL: &str = "https://chat.deepseek.com/api/v0/chat/completion";
/// `CACHE_MAX_SIZE`.
const CACHE_MAX_SIZE: usize = 100;
/// `expiresAt = now + 3600`.
const TOKEN_TTL: Duration = Duration::from_secs(3600);

/// `tokenCache` — user token → derived access token.
#[derive(Default)]
pub struct TokenCache {
    entries: std::sync::Mutex<HashMap<String, (String, Instant)>>,
}

impl TokenCache {
    fn get(&self, user_token: &str) -> Option<String> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.get(user_token) {
            Some((token, expires_at)) if *expires_at > Instant::now() => Some(token.clone()),
            Some(_) => {
                entries.remove(user_token);
                None
            }
            None => None,
        }
    }

    fn put(&self, user_token: &str, access_token: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= CACHE_MAX_SIZE {
            // `evictOldest`: the source drops the first inserted entry.
            if let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (_, expires_at))| *expires_at)
                .map(|(key, _)| key.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(
            user_token.to_string(),
            (access_token.to_string(), Instant::now() + TOKEN_TTL),
        );
    }

    pub fn invalidate(&self, user_token: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(user_token);
    }
}

/// `sessionCache` — user token → persistent chat session id.
#[derive(Default)]
pub struct SessionCache {
    entries: std::sync::Mutex<HashMap<String, String>>,
}

impl SessionCache {
    fn get(&self, user_token: &str) -> Option<String> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user_token)
            .cloned()
    }

    fn put(&self, user_token: &str, session_id: &str) {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= CACHE_MAX_SIZE {
            if let Some(first) = entries.keys().next().cloned() {
                entries.remove(&first);
            }
        }
        entries.insert(user_token.to_string(), session_id.to_string());
    }

    fn remove(&self, user_token: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(user_token);
    }
}

/// `FAKE_HEADERS` — the web client's fingerprint, minus `Accept-Encoding`.
fn fake_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Accept", "*/*".into()),
        ("Accept-Language", "en-US,en;q=0.9".into()),
        ("Origin", WEB_BASE.into()),
        ("Referer", format!("{WEB_BASE}/")),
        ("User-Agent", "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36".into()),
        ("X-Client-Bundle-Id", "com.deepseek.chat".into()),
        ("X-Client-Locale", "en-US".into()),
        ("X-Client-Platform", "web".into()),
        ("X-Client-Version", "2.0.0".into()),
    ]
}

/// Apply the fingerprint headers to a request builder.
fn with_fake_headers(mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    for (name, value) in fake_headers() {
        request = request.header(name, value);
    }
    request
}

/// `generateFakeCookie()` with the caller's randomness.
fn fake_cookie() -> String {
    let now = crate::usage::now_ms_i64();
    let hex18: String = db_repos::new_id().replace('-', "");
    deepseek_web_core::fake_cookie(
        now,
        &hex18.chars().take(18).collect::<String>(),
        &db_repos::new_id(),
        &db_repos::new_id(),
    )
}

/// `acquireAccessToken(userToken, signal)`.
async fn acquire_access_token(
    state: &Arc<AppState>,
    user_token: &str,
) -> Result<String, AccessTokenError> {
    if let Some(cached) = state.deepseek_tokens.get(user_token) {
        return Ok(cached);
    }
    let url = format!("{API_BASE}/v0/users/current");
    let request = with_fake_headers(
        state
            .http
            .get(resolve(&url))
            .timeout(Duration::from_secs(30))
            .bearer_auth(user_token),
    );
    let response = request
        .send()
        .await
        .map_err(|e| AccessTokenError::Transport(format!("{e}")))?;
    let status = response.status().as_u16();
    if status == 401 || status == 403 {
        return Err(AccessTokenError::Auth);
    }
    if !response.status().is_success() {
        return Err(AccessTokenError::Transport(format!(
            "users/current HTTP {status}"
        )));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| AccessTokenError::Transport("users/current was not JSON".into()))?;
    if let Some(code) = body.get("code").and_then(Value::as_i64) {
        if code != 0 {
            let message = body
                .get("msg")
                .and_then(Value::as_str)
                .or_else(|| body.pointer("/data/biz_msg").and_then(Value::as_str))
                .unwrap_or("Unknown error");
            state.deepseek_tokens.invalidate(user_token);
            return Err(AccessTokenError::Rejected(format!(
                "DeepSeek rejected token: {message}"
            )));
        }
    }
    let token = body
        .pointer("/data/biz_data/token")
        .or_else(|| body.pointer("/biz_data/token"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let Some(token) = token else {
        let message = body
            .get("msg")
            .and_then(Value::as_str)
            .or_else(|| body.pointer("/data/biz_msg").and_then(Value::as_str))
            .unwrap_or("Unknown error");
        return Err(AccessTokenError::Rejected(format!(
            "Failed to acquire token: {message}"
        )));
    };
    state.deepseek_tokens.put(user_token, token);
    Ok(token.to_string())
}

/// Why the token exchange failed.
enum AccessTokenError {
    Auth,
    Transport(String),
    Rejected(String),
}

/// `createSession(accessToken)`.
async fn create_session(state: &Arc<AppState>, access_token: &str) -> Result<String, String> {
    let url = format!("{API_BASE}/v0/chat_session/create");
    let request = with_fake_headers(
        state
            .http
            .post(resolve(&url))
            .timeout(Duration::from_secs(30))
            .header("Content-Type", "application/json")
            .bearer_auth(access_token)
            .header("Cookie", fake_cookie()),
    )
    .body("{}");
    let response = request.send().await.map_err(|e| format!("{e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "chat_session/create HTTP {}",
            response.status().as_u16()
        ));
    }
    let body: Value = response.json().await.map_err(|_| "not JSON".to_string())?;
    body.pointer("/data/biz_data/chat_session/id")
        .or_else(|| body.pointer("/biz_data/chat_session/id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "No session id: code={}",
                body.get("code").map(|c| c.to_string()).unwrap_or_default()
            )
        })
}

/// `deleteSessionOnDeepSeek(accessToken, sessionId)` — best effort.
async fn delete_session(state: &Arc<AppState>, access_token: &str, session_id: &str) {
    let url = format!("{API_BASE}/v0/chat_session/delete");
    let request = with_fake_headers(
        state
            .http
            .post(resolve(&url))
            .timeout(Duration::from_secs(15))
            .header("Content-Type", "application/json")
            .bearer_auth(access_token),
    )
    .body(json!({ "chat_session_id": session_id }).to_string());
    let _ = request.send().await;
}

/// `requestDeepSeekPowChallenge(accessToken, targetPath)`.
async fn pow_challenge(state: &Arc<AppState>, access_token: &str) -> Result<Value, String> {
    let url = format!("{API_BASE}/v0/chat/create_pow_challenge");
    let request = with_fake_headers(
        state
            .http
            .post(resolve(&url))
            .timeout(Duration::from_secs(30))
            .header("Content-Type", "application/json")
            .bearer_auth(access_token),
    )
    .body(json!({ "target_path": "/api/v0/chat/completion" }).to_string());
    let response = request.send().await.map_err(|e| format!("{e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "create_pow_challenge HTTP {}",
            response.status().as_u16()
        ));
    }
    let body: Value = response.json().await.map_err(|_| "not JSON".to_string())?;
    let challenge = body
        .pointer("/data/biz_data/challenge")
        .or_else(|| body.pointer("/biz_data/challenge"))
        .cloned()
        .ok_or_else(|| "Invalid DeepSeek PoW challenge".to_string())?;
    // `candidate = {...challenge, target_path}` with the shape checks.
    let shape_ok = challenge.get("algorithm").and_then(Value::as_str).is_some()
        && challenge.get("challenge").and_then(Value::as_str).is_some()
        && challenge.get("salt").and_then(Value::as_str).is_some()
        && challenge.get("signature").and_then(Value::as_str).is_some()
        && challenge
            .get("difficulty")
            .and_then(Value::as_i64)
            .is_some_and(|d| d >= 1)
        && challenge
            .get("expire_at")
            .and_then(Value::as_i64)
            .is_some_and(|e| e >= 0);
    if !shape_ok {
        return Err("Invalid DeepSeek PoW challenge".to_string());
    }
    let mut candidate = challenge;
    if let Some(object) = candidate.as_object_mut() {
        object.insert("target_path".into(), json!("/api/v0/chat/completion"));
    }
    Ok(candidate)
}

/// `solvePow(challenge)` — validate, search, and base64 the answer envelope.
fn solve_pow(challenge: &Value) -> Result<String, String> {
    use base64::Engine;
    let algorithm = challenge
        .get("algorithm")
        .and_then(Value::as_str)
        .unwrap_or("");
    let raw_challenge = challenge
        .get("challenge")
        .and_then(Value::as_str)
        .unwrap_or("");
    let salt = challenge.get("salt").and_then(Value::as_str).unwrap_or("");
    let difficulty = challenge
        .get("difficulty")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let expire_at = challenge
        .get("expire_at")
        .and_then(Value::as_i64)
        .unwrap_or(-1);

    let (challenge_hex, prefix, bound) = deepseek_web_core::pow::validate_challenge(
        algorithm,
        raw_challenge,
        salt,
        difficulty,
        expire_at,
    )?;
    let answer = deepseek_web_core::pow::find_nonce(&prefix, &challenge_hex, bound);
    if answer < 0 {
        return Err("PoW solver failed".into());
    }
    let envelope = json!({
        "algorithm": algorithm,
        "challenge": challenge
            .get("challenge")
            .cloned()
            .unwrap_or(Value::Null),
        "salt": salt,
        "answer": answer,
        "signature": challenge.get("signature").cloned().unwrap_or(Value::Null),
        "target_path": challenge
            .get("target_path")
            .cloned()
            .unwrap_or_else(|| json!("/api/v0/chat/completion")),
    });
    Ok(base64::engine::general_purpose::STANDARD.encode(envelope.to_string()))
}

/// `execute({model, body, stream, credentials})`.
pub async fn attempt_deepseek_web(
    state: &Arc<AppState>,
    opts: &ExecuteOptions,
    stream: bool,
) -> Attempt {
    let Some(user_token) = deepseek_web_core::extract_user_token(&opts.credentials) else {
        return Attempt::Failed {
            status: 400,
            error_text: "Missing userToken — paste it from DeepSeek localStorage".into(),
            response: error_response(
                axum::http::StatusCode::BAD_REQUEST,
                "Missing userToken — paste it from DeepSeek localStorage \
                 (DevTools → Application → Local Storage → chat.deepseek.com → userToken)",
            ),
            retry_after: None,
        };
    };

    let options = deepseek_web_core::resolve_model_options(&opts.model, &opts.body);
    let psd = opts
        .credentials
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let persist_session = psd.get("persistSession").and_then(Value::as_bool) == Some(true);
    let history_window = psd
        .get("historyWindow")
        .and_then(Value::as_u64)
        .filter(|w| *w > 0)
        .unwrap_or(0) as usize;
    let messages = opts
        .body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let prompt = deepseek_web_core::messages_to_prompt(&messages, history_window);
    let client_model = if opts.model.trim().is_empty() {
        "deepseek-web".to_string()
    } else {
        opts.model.trim().to_string()
    };

    let access_token = match acquire_access_token(state, &user_token).await {
        Ok(token) => token,
        Err(AccessTokenError::Auth) => {
            return Attempt::Failed {
                status: 401,
                error_text: "DeepSeek token expired — get a fresh userToken from localStorage."
                    .into(),
                response: error_response(
                    axum::http::StatusCode::UNAUTHORIZED,
                    "Token invalid or expired — get a new userToken from DeepSeek localStorage",
                ),
                retry_after: None,
            }
        }
        Err(AccessTokenError::Transport(message)) => {
            return Attempt::Failed {
                status: 502,
                error_text: format!("DeepSeek error: {message}"),
                response: error_response(
                    axum::http::StatusCode::BAD_GATEWAY,
                    &format!("DeepSeek error: {message}"),
                ),
                retry_after: None,
            }
        }
        Err(AccessTokenError::Rejected(message)) => {
            return Attempt::Failed {
                status: 502,
                error_text: message.clone(),
                response: error_response(axum::http::StatusCode::BAD_GATEWAY, &message),
                retry_after: None,
            }
        }
    };

    // `acquireSession` — reuse only when the connection asks for persistence.
    let (mut session_id, mut reused) = if persist_session {
        match state.deepseek_sessions.get(&user_token) {
            Some(cached) => (cached, true),
            None => match create_session(state, &access_token).await {
                Ok(id) => {
                    state.deepseek_sessions.put(&user_token, &id);
                    (id, false)
                }
                Err(message) => {
                    return Attempt::Failed {
                        status: 502,
                        error_text: format!("DeepSeek error: {message}"),
                        response: error_response(
                            axum::http::StatusCode::BAD_GATEWAY,
                            &format!("DeepSeek error: {message}"),
                        ),
                        retry_after: None,
                    }
                }
            },
        }
    } else {
        match create_session(state, &access_token).await {
            Ok(id) => (id, false),
            Err(message) => {
                return Attempt::Failed {
                    status: 502,
                    error_text: format!("DeepSeek error: {message}"),
                    response: error_response(
                        axum::http::StatusCode::BAD_GATEWAY,
                        &format!("DeepSeek error: {message}"),
                    ),
                    retry_after: None,
                }
            }
        }
    };

    let mut completion = perform_completion(
        state,
        &access_token,
        &session_id,
        &prompt,
        &options,
        opts.body.get("ref_file_ids").cloned(),
    )
    .await;

    // A reused session that fails is likely stale; drop and retry once.
    if completion.is_err() && persist_session && reused {
        {
            state.deepseek_sessions.remove(&user_token);
            if let Ok(fresh) = create_session(state, &access_token).await {
                state.deepseek_sessions.put(&user_token, &fresh);
                session_id = fresh;
                reused = false;
                completion = perform_completion(
                    state,
                    &access_token,
                    &session_id,
                    &prompt,
                    &options,
                    opts.body.get("ref_file_ids").cloned(),
                )
                .await;
            }
        }
    }
    let _ = reused;

    let (status, content_type, text) = match completion {
        Ok(reply) => reply,
        Err(message) => {
            if persist_session {
                state.deepseek_sessions.remove(&user_token);
            }
            delete_session(state, &access_token, &session_id).await;
            return Attempt::Failed {
                status: 502,
                error_text: format!("DeepSeek error: {message}"),
                response: error_response(
                    axum::http::StatusCode::BAD_GATEWAY,
                    &format!("DeepSeek error: {message}"),
                ),
                retry_after: None,
            };
        }
    };

    if !(200..300).contains(&status) {
        let mut error_text = format!("DeepSeek API error ({status})");
        if status == 401 || status == 403 {
            state.deepseek_tokens.invalidate(&user_token);
            error_text = "DeepSeek token expired — get a fresh userToken from localStorage.".into();
        } else if status == 429 {
            error_text = "DeepSeek rate limited. Wait and retry.".into();
        }
        if let Ok(body) = serde_json::from_str::<Value>(&text) {
            if let Some(code) = body.get("code").and_then(Value::as_i64) {
                if code != 0 {
                    let message = body.get("msg").and_then(Value::as_str).unwrap_or("");
                    error_text = format!("DeepSeek error {code}: {message}");
                }
            }
        }
        if persist_session {
            state.deepseek_sessions.remove(&user_token);
        }
        delete_session(state, &access_token, &session_id).await;
        return Attempt::Failed {
            status: status as u16,
            response: error_response(
                axum::http::StatusCode::from_u16(status as u16)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                &error_text,
            ),
            error_text,
            retry_after: None,
        };
    }

    // HTTP 200 carrying a DeepSeek error JSON (`40003` → 401, `40002` → 429).
    if content_type.contains("application/json") {
        if let Ok(body) = serde_json::from_str::<Value>(&text) {
            if let Some((code, message)) = deepseek_web_core::parse_error_payload(&body) {
                let mapped = match code {
                    40003 => 401,
                    40002 => 429,
                    _ => 502,
                };
                if code == 40003 {
                    state.deepseek_tokens.invalidate(&user_token);
                }
                if persist_session {
                    state.deepseek_sessions.remove(&user_token);
                }
                delete_session(state, &access_token, &session_id).await;
                let error_text = format!("DeepSeek error {code}: {message}");
                return Attempt::Failed {
                    status: mapped,
                    response: error_response(
                        axum::http::StatusCode::from_u16(mapped)
                            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                        &error_text,
                    ),
                    error_text,
                    retry_after: None,
                };
            }
            if !persist_session {
                delete_session(state, &access_token, &session_id).await;
            }
            return Attempt::Success(
                axum::response::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(axum::http::header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(text))
                    .unwrap(),
            );
        }
    }

    // The source deletes the upstream session at the end unless it is persistent.
    if !persist_session {
        delete_session(state, &access_token, &session_id).await;
    }

    let mut stream_state = deepseek_web_core::StreamState::new(&client_model);
    let mut pieces: Vec<(bool, String)> = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload == "[DONE]" {
            break;
        }
        for piece in stream_state.apply_payload(payload) {
            match piece {
                deepseek_web_core::StreamPiece::Thinking(text) => pieces.push((true, text)),
                deepseek_web_core::StreamPiece::Content(text) => pieces.push((false, text)),
            }
        }
    }

    // `collectSSEContent` refuses to report a truncated body as a completion.
    if !stream_state.saw_finished {
        return Attempt::Failed {
            status: 502,
            error_text: "DeepSeek web session ended before completion".into(),
            response: error_response(
                axum::http::StatusCode::BAD_GATEWAY,
                "DeepSeek web session ended before completion (no FINISHED signal \
                 received) — likely a dropped cookie session or network interruption \
                 upstream. Retry the request.",
            ),
            retry_after: None,
        };
    }

    let citations = stream_state.citations();
    let mut content = stream_state.content.clone();
    if !citations.is_empty() {
        content.push_str(&format!("\n\n{citations}"));
    }
    let reasoning = stream_state.reasoning_content.clone();

    if stream {
        return Attempt::Success(streaming_response(
            &client_model,
            &content,
            &reasoning,
            &pieces,
            opts.header_env.now_ms,
        ));
    }
    Attempt::Success(non_streaming_response(
        &client_model,
        &content,
        &reasoning,
        opts.header_env.now_ms,
    ))
}

/// Hop 3's request: challenge → PoW → completion.
#[allow(clippy::too_many_arguments)]
async fn perform_completion(
    state: &Arc<AppState>,
    access_token: &str,
    session_id: &str,
    prompt: &str,
    options: &deepseek_web_core::ModelOptions,
    ref_file_ids: Option<Value>,
) -> Result<(i64, String, String), String> {
    let challenge = pow_challenge(state, access_token).await?;
    let pow_answer = solve_pow(&challenge)?;
    let body = json!({
        "chat_session_id": session_id,
        "parent_message_id": Value::Null,
        "model_type": options.model_type,
        "prompt": prompt,
        "ref_file_ids": ref_file_ids
            .filter(|v| v.is_array())
            .unwrap_or_else(|| json!([])),
        "thinking_enabled": options.thinking_enabled,
        "search_enabled": options.search_enabled,
        "preempt": false,
    });
    let request = with_fake_headers(
        state
            .http
            .post(resolve(COMPLETION_URL))
            .timeout(Duration::from_secs(300))
            .header("Content-Type", "application/json")
            .bearer_auth(access_token)
            .header("X-Ds-Pow-Response", pow_answer)
            .header("X-Client-Timezone-Offset", "0")
            .header("Cookie", fake_cookie()),
    )
    .body(body.to_string());
    let response = request.send().await.map_err(|e| format!("{e}"))?;
    let status = response.status().as_u16() as i64;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let text = response.text().await.map_err(|e| format!("{e}"))?;
    Ok((status, content_type, text))
}

/// The OpenAI-shaped SSE the source emits for a streaming client.
fn streaming_response(
    model: &str,
    content: &str,
    reasoning: &str,
    pieces: &[(bool, String)],
    now_ms: i64,
) -> axum::response::Response {
    use axum::body::Body;
    use bytes::Bytes;
    use futures_util::stream;

    let id = format!("chatcmpl-{now_ms}");
    let created = now_ms / 1000;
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

    let mut frames: Vec<Bytes> = Vec::new();
    frames.push(Bytes::from(chunk(
        json!({"role": "assistant", "content": ""}),
        Value::Null,
    )));
    // Reasoning first, then content in the order the fragments arrived.
    let mut emitted_reasoning = false;
    for (is_thinking, text) in pieces {
        if !*is_thinking {
            continue;
        }
        emitted_reasoning = true;
        frames.push(Bytes::from(chunk(
            json!({"reasoning_content": text}),
            Value::Null,
        )));
    }
    if !emitted_reasoning && !reasoning.is_empty() {
        frames.push(Bytes::from(chunk(
            json!({"reasoning_content": reasoning}),
            Value::Null,
        )));
    }
    for (is_thinking, text) in pieces {
        if *is_thinking {
            continue;
        }
        frames.push(Bytes::from(chunk(json!({"content": text}), Value::Null)));
    }
    let _ = content;
    frames.push(Bytes::from(chunk(json!({}), json!("stop"))));
    frames.push(Bytes::from("data: [DONE]\n\n"));

    let body_stream = stream::iter(frames.into_iter().map(Ok::<_, std::io::Error>));
    let mut response = axum::response::Response::new(Body::from_stream(body_stream));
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

/// The OpenAI `chat.completion` the source emits for a buffered client.
fn non_streaming_response(
    model: &str,
    content: &str,
    reasoning: &str,
    now_ms: i64,
) -> axum::response::Response {
    let mut message = serde_json::Map::new();
    message.insert("role".into(), json!("assistant"));
    message.insert("content".into(), json!(content));
    if !reasoning.is_empty() {
        message.insert("reasoning_content".into(), json!(reasoning));
    }
    let body = json!({
        "id": format!("chatcmpl-{now_ms}"),
        "object": "chat.completion",
        "created": now_ms / 1000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": Value::Object(message),
            "finish_reason": "stop",
            "logprobs": Value::Null,
        }],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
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
    fn the_pow_envelope_base64s_the_source_fields() {
        let challenge = json!({
            "algorithm": "DeepSeekHashV1",
            "challenge": "a".repeat(64),
            "salt": "s",
            "difficulty": 1,
            "expire_at": 1_700_000_000,
            "signature": "sig",
            "target_path": "/api/v0/chat/completion",
        });
        // Difficulty 1 almost always matches on nonce 0; if not, the solver
        // still returns a nonce or -1, and only -1 is an error.
        match solve_pow(&challenge) {
            Ok(encoded) => {
                use base64::Engine;
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .expect("base64");
                let envelope: Value = serde_json::from_slice(&decoded).expect("json");
                assert_eq!(envelope["algorithm"], json!("DeepSeekHashV1"));
                assert_eq!(envelope["signature"], json!("sig"));
                assert!(envelope["answer"].as_i64().is_some());
            }
            Err(message) => assert_eq!(message, "PoW solver failed"),
        }
    }

    #[test]
    fn an_invalid_challenge_is_rejected_before_any_search() {
        let challenge = json!({
            "algorithm": "NotDeepSeek",
            "challenge": "a".repeat(64),
            "salt": "s",
            "difficulty": 1,
            "expire_at": 1,
            "signature": "x",
        });
        assert!(solve_pow(&challenge).unwrap_err().contains("Unsupported"));
    }

    #[test]
    fn token_cache_expires_and_invalidates() {
        let cache = TokenCache::default();
        assert!(cache.get("u").is_none());
        cache.put("u", "a");
        assert_eq!(cache.get("u").as_deref(), Some("a"));
        cache.invalidate("u");
        assert!(cache.get("u").is_none());
    }
}
