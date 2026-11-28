//! Pure half of `open-sse/executors/muse-web.js` plus `muse-web/session.js`
//! and `muse-web/prompt.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `parseCookiePairs` | [`parse_cookie_pairs`] |
//! | `cookieHeaderOf` | [`cookie_header_of`] |
//! | `missingSessionCookies` | [`missing_session_cookies`] |
//! | `toMuseCookies` | [`muse_cookie_pairs`] |
//! | `parseSetCookieLine` / `parseSetCookieExpires` | [`parse_set_cookie`] |
//! | `flattenMessages` / `messageTurns` | [`flatten_messages`] |
//! | `formatChatCompletion` / `formatStreamChunk` | [`chat_completion`], [`stream_chunk`] |
//! | `statusForError` | [`status_for_error`] |
//! | `buildMediaPrompt` | [`media_prompt`] |
//! | `pollChat`'s stability rule | [`PollTracker`] |
//!
//! The page flow (renew → pool → goto → waitReady → chat state → send → poll)
//! lives in `crates/server` because it needs the browser and the socket.

use serde_json::{json, Value};

/// `SITE`.
pub const SITE: &str = "https://muse.ai";
/// `NEW_THREAD_URL`.
pub const NEW_THREAD_URL: &str = "https://muse.ai/thread/new";
/// `SESSION_API`.
pub const SESSION_API: &str = "https://muse.ai/api/session";
/// `VM_WAKE_API`.
pub const VM_WAKE_API: &str = "https://muse.ai/api/hatch/vm/wake";
/// `SESSION_COOKIES`.
pub const SESSION_COOKIES: [&str; 4] = [
    "hatch_sess",
    "hatch_gw",
    "hatch_vml",
    "hatch_native_auth_device",
];
/// `MUSE_USER_AGENT`.
pub const MUSE_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                                    (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
/// `MAX_CHAT_IMAGES`.
pub const MAX_CHAT_IMAGES: usize = 8;

/// `COOKIE_ATTR_NAMES` — an attribute is not a cookie.
const COOKIE_ATTRIBUTES: [&str; 7] = [
    "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
];

/// Every error kind the executor maps to a status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuseError {
    Auth(String),
    Upstream(String),
    Quota(String),
    Timeout(String),
    Aborted,
}

impl MuseError {
    pub fn message(&self) -> String {
        match self {
            MuseError::Auth(m)
            | MuseError::Upstream(m)
            | MuseError::Quota(m)
            | MuseError::Timeout(m) => m.clone(),
            MuseError::Aborted => "Request aborted".into(),
        }
    }
}

/// `statusForError(error)`.
pub fn status_for_error(error: &MuseError) -> u16 {
    match error {
        MuseError::Auth(_) => 401,
        MuseError::Quota(_) => 429,
        MuseError::Timeout(_) => 504,
        MuseError::Upstream(_) => 502,
        MuseError::Aborted => 499,
    }
}

/// `parseCookiePairs(raw)` — `name=value` pairs, attributes and empties dropped.
pub fn parse_cookie_pairs(raw: &str) -> Vec<(String, String)> {
    raw.split(';')
        .filter_map(|part| {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let eq = part.find('=')?;
            let name = part[..eq].trim();
            let value = part[eq + 1..].trim();
            if name.is_empty() || value.is_empty() {
                return None;
            }
            if COOKIE_ATTRIBUTES.contains(&name.to_lowercase().as_str()) {
                return None;
            }
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

/// `cookieHeaderOf(pairs)`.
pub fn cookie_header_of(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `missingSessionCookies(pairs)` — names a complete session must carry.
pub fn missing_session_cookies(pairs: &[(String, String)]) -> Vec<&'static str> {
    SESSION_COOKIES
        .iter()
        .copied()
        .filter(|required| !pairs.iter().any(|(name, _)| name == required))
        .collect()
}

/// `toMuseCookies(header)` — name/value pairs for the `.muse.ai` domain.
pub fn muse_cookie_pairs(header: &str) -> Vec<(String, String)> {
    parse_cookie_pairs(header)
}

/// The parts of a `Set-Cookie` value the renewal cares about.
#[derive(Debug, Clone, PartialEq)]
pub struct SetCookie {
    pub name: String,
    pub value: String,
    /// `expires=` as epoch seconds; `0` when absent or unparseable.
    pub expires: i64,
}

/// `parseSetCookieLine` + `parseSetCookieExpires`.
pub fn parse_set_cookie(line: &str) -> Option<SetCookie> {
    let first = line.split(';').next()?.trim();
    let eq = first.find('=')?;
    if eq == 0 {
        return None;
    }
    let name = first[..eq].trim().to_string();
    let value = first[eq + 1..].trim().to_string();
    let expires = line
        .to_lowercase()
        .find("expires")
        .and_then(|start| {
            let rest = &line[start..];
            let eq = rest.find('=')?;
            let after = &rest[eq + 1..];
            let end = after.find(';').unwrap_or(after.len());
            Some(after[..end].trim().to_string())
        })
        .and_then(|text| parse_http_date_secs(&text))
        .unwrap_or(0);
    Some(SetCookie {
        name,
        value,
        expires,
    })
}

/// `Date.parse` for the `Wdy, DD Mon YYYY HH:MM:SS GMT` shape Set-Cookie uses.
fn parse_http_date_secs(text: &str) -> Option<i64> {
    let cleaned = text.replace(',', " ");
    let parts: Vec<&str> = cleaned.split_whitespace().collect();
    if parts.len() < 4 {
        return None;
    }
    let offset = if parts[0].chars().all(|c| c.is_ascii_alphabetic()) {
        1
    } else {
        0
    };
    let day: i64 = parts.get(offset)?.parse().ok()?;
    let month = match parts.get(offset + 1)?.to_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.get(offset + 2)?.parse().ok()?;
    let time = parts.get(offset + 3)?;
    let mut clock = time.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next().unwrap_or("0").parse().ok()?;
    let days = js_date_core_days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Days since the epoch for a proleptic-Gregorian date (the standard civil
/// algorithm, same as `js-date-core`).
fn js_date_core_days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The role labels `flattenMessages` uses.
fn role_label(role: &str) -> &str {
    match role {
        "system" | "developer" => "System",
        "user" => "User",
        "assistant" => "Assistant",
        "tool" => "Tool",
        other => other,
    }
}

/// `contentToText(content, images)`.
fn content_to_text(content: Option<&Value>, images: &mut Vec<String>) -> String {
    match content {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut texts: Vec<String> = Vec::new();
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") | Some("input_text") | Some("output_text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() {
                                texts.push(text.to_string());
                            }
                        }
                    }
                    Some("image_url") | Some("input_image") => {
                        let reference = match part.get("image_url") {
                            Some(Value::Object(_)) => part
                                .pointer("/image_url/url")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            Some(Value::String(text)) => Some(text.clone()),
                            _ => None,
                        };
                        if let Some(reference) = reference {
                            images.push(reference);
                        }
                    }
                    _ => {}
                }
            }
            texts.join("\n")
        }
        Some(_) => String::new(),
    }
}

/// One `[Role]\ntext` turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub role: String,
    pub text: String,
}

/// `messageTurns(messages)`.
pub fn message_turns(messages: &[Value]) -> Vec<Turn> {
    messages
        .iter()
        .filter_map(|message| {
            let text = content_to_text(message.get("content"), &mut Vec::new())
                .trim()
                .to_string();
            if text.is_empty() {
                return None;
            }
            Some(Turn {
                role: message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_string(),
                text,
            })
        })
        .collect()
}

/// The `[Instruction]` suffix every multi-turn prompt ends with.
const INSTRUCTION: &str = "[Instruction]\nContinue the conversation above and reply as the \
                           Assistant to the last User message. Output only the reply.";

/// `flattenMessages(messages)` — one prompt string plus the image refs.
pub fn flatten_messages(messages: &[Value]) -> (String, Vec<String>) {
    let mut images: Vec<String> = Vec::new();
    let mut turns: Vec<Turn> = Vec::new();
    for message in messages {
        let text = content_to_text(message.get("content"), &mut images)
            .trim()
            .to_string();
        if text.is_empty() {
            continue;
        }
        turns.push(Turn {
            role: message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_string(),
            text,
        });
    }
    if turns.is_empty() {
        return (String::new(), images);
    }
    if turns.len() == 1 && turns[0].role == "user" {
        return (turns[0].text.clone(), images);
    }
    let mut blocks: Vec<String> = turns
        .into_iter()
        .map(|turn| format!("[{}]\n{}", role_label(&turn.role), turn.text))
        .collect();
    blocks.push(INSTRUCTION.to_string());
    (blocks.join("\n\n"), images)
}

/// `formatChatCompletion(content, model, finishReason)`.
pub fn chat_completion(content: &str, model: &str, finish_reason: &str, now_ms: i64) -> Value {
    json!({
        "id": format!("chatcmpl-muw-{now_ms}"),
        "object": "chat.completion",
        "created": now_ms / 1000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content},
            "finish_reason": finish_reason,
            "logprobs": Value::Null,
        }],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    })
}

/// `formatStreamChunk(content, model, finishReason)`.
pub fn stream_chunk(content: &str, model: &str, finish_reason: Option<&str>, now_ms: i64) -> Value {
    let delta = if content.is_empty() {
        json!({})
    } else {
        json!({ "content": content })
    };
    json!({
        "id": format!("chatcmpl-muw-{now_ms}"),
        "object": "chat.completion.chunk",
        "created": now_ms / 1000,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason.map(Value::from).unwrap_or(Value::Null),
        }],
    })
}

/// `buildMediaPrompt(prompt, kind, size, duration, hasImage)`.
pub fn media_prompt(
    prompt: &str,
    kind: &str,
    size: Option<&str>,
    duration: Option<&str>,
    has_image: bool,
) -> String {
    let mut hints: Vec<String> = Vec::new();
    if let Some(size) = size.filter(|s| !s.is_empty()) {
        hints.push(format!("aspect ratio {size}"));
    }
    if let Some(duration) = duration.filter(|d| !d.is_empty()) {
        hints.push(format!("{duration} seconds long"));
    }
    let verb = match (kind, has_image) {
        ("image", _) => "Generate an image",
        (_, true) => "Animate the attached image into a video",
        _ => "Generate a video",
    };
    let suffix = if hints.is_empty() {
        String::new()
    } else {
        format!(" ({})", hints.join(", "))
    };
    format!("{verb}{suffix}: {prompt}")
}

/// `VIDEO_EXT`.
pub const VIDEO_EXT: [&str; 4] = [".mp4", ".webm", ".mov", ".m4v"];
/// `IMAGE_EXT`.
pub const IMAGE_EXT: [&str; 6] = [".png", ".jpg", ".jpeg", ".webp", ".gif", ".avif"];
/// `MEDIA_HOSTS`.
pub const MEDIA_HOSTS: [&str; 9] = [
    "videodelivery.net",
    "cloudflarestream.com",
    "cloudflarestorage.com",
    "amazonaws.com",
    "storage.googleapis.com",
    "blob.core.windows.net",
    "musecdn",
    "cdn.muse",
    "muse-cdn",
];
/// `MEDIA_PATHS`.
pub const MEDIA_PATHS: [&str; 6] = [
    "/media/",
    "/download",
    "/dl/",
    "/video",
    "/attachment",
    "/files/",
];
/// `MEDIA_POLL_MS`.
pub const MEDIA_POLL_MS: u64 = 600;
/// `MEDIA_GRACE.image`.
pub const MEDIA_GRACE_IMAGE_MS: u64 = 8_000;
/// `MEDIA_GRACE.video`.
pub const MEDIA_GRACE_VIDEO_MS: u64 = 90_000;
/// `OVERRUN_FACTOR`.
pub const OVERRUN_FACTOR: f64 = 2.5;
/// `IMAGE_TIMEOUT_MS`.
pub const IMAGE_TIMEOUT_MS: u64 = 240_000;
/// `VIDEO_TIMEOUT_MS`.
pub const VIDEO_TIMEOUT_MS: u64 = 600_000;

/// `pickMediaUrl(links, kind)` — the best candidate, or `None` when nothing in
/// the bubble looks like media.
///
/// Ranking, highest first: a blob or an extension match (3), a known media host
/// (2), a known media path (1). A tie keeps the earlier link (`sort` is stable
/// and the source never re-orders equal scores).
pub fn pick_media_url(links: &[String], kind: &str) -> Option<String> {
    let extensions: &[&str] = if kind == "video" {
        &VIDEO_EXT
    } else {
        &IMAGE_EXT
    };
    let score = |url: &str| -> u8 {
        let low = url.to_lowercase();
        let path = low.split(['?', '#']).next().unwrap_or("").to_string();
        if url.starts_with("blob:") || extensions.iter().any(|ext| path.ends_with(ext)) {
            return 3;
        }
        if MEDIA_HOSTS.iter().any(|host| low.contains(host)) {
            return 2;
        }
        if MEDIA_PATHS.iter().any(|segment| low.contains(segment)) {
            return 1;
        }
        0
    };
    let mut candidates: Vec<&String> = links
        .iter()
        .filter(|url| {
            !url.is_empty() && !url.starts_with("mailto:") && !url.starts_with("javascript:")
        })
        .collect();
    // Stable descending sort by score, matching `sort((a, b) => score(b) - score(a))`.
    candidates.sort_by_key(|url| std::cmp::Reverse(score(url)));
    match candidates.first() {
        Some(best) if score(best) > 0 => Some((*best).clone()),
        _ => None,
    }
}

/// One attachment node `CHAT_STATE` reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub tid: String,
    pub kind: String,
    pub src: String,
    pub width: u64,
    pub height: u64,
}

/// Parse the `attachments` array out of a `CHAT_STATE` value.
pub fn parse_attachments(state: &Value) -> Vec<Attachment> {
    state
        .get("attachments")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|item| Attachment {
                    tid: item
                        .get("tid")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    kind: item
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string(),
                    src: item
                        .get("src")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    width: item.get("w").and_then(Value::as_u64).unwrap_or(0),
                    height: item.get("h").and_then(Value::as_u64).unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The message to send when the agent answered with text but never attached the
/// media.
pub fn attach_request_prompt(kind: &str, denied: bool) -> String {
    format!(
        "Please attach the final {kind} file here in the chat{}",
        if denied {
            " instead of uploading it."
        } else {
            ", as a single attachment."
        }
    )
}

/// What `waitForMedia` should do next for one poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaPollVerdict {
    /// Keep polling.
    Waiting,
    /// A fresh attachment of the requested kind is ready.
    Ready(Attachment),
    /// The reply finished as text-only; ask for the attachment once.
    AskForAttachment(String),
    /// Text-only and the bubble holds a link instead.
    Link(String),
    /// The timeout expired; `busy` says whether it was still generating.
    TimedOut { busy: bool, elapsed_ms: u64 },
    /// The reply was text only and no link was found.
    TextOnly(String),
}

/// `waitForMedia`'s state machine, driven one poll at a time.
///
/// Two independent clocks: the overall timeout (extended by [`OVERRUN_FACTOR`]
/// while the page is still busy) and the grace window after the text looks
/// finished. An approval card resets the text timer, because denying it means a
/// new attempt is coming.
#[derive(Debug, Clone)]
pub struct MediaTracker {
    kind: String,
    base_attachments: usize,
    base_count: u64,
    timeout_ms: u64,
    grace_ms: u64,
    started: Option<std::time::Instant>,
    text_done_at: Option<std::time::Instant>,
    denied: bool,
    asked_to_attach: bool,
    busy: bool,
}

impl MediaTracker {
    pub fn new(kind: &str, base: &Value, timeout_ms: u64) -> MediaTracker {
        MediaTracker {
            kind: kind.to_string(),
            base_attachments: parse_attachments(base).len(),
            base_count: base.get("agentCount").and_then(Value::as_u64).unwrap_or(0),
            timeout_ms,
            grace_ms: if kind == "video" {
                MEDIA_GRACE_VIDEO_MS
            } else {
                MEDIA_GRACE_IMAGE_MS
            },
            started: None,
            text_done_at: None,
            denied: false,
            asked_to_attach: false,
            busy: false,
        }
    }

    /// Apply one polled `CHAT_STATE`. `now` is the poll's clock so a test can
    /// drive it.
    pub fn poll(&mut self, state: &Value, now: std::time::Instant) -> MediaPollVerdict {
        let started = *self.started.get_or_insert(now);
        let elapsed_ms = now.duration_since(started).as_millis() as u64;
        let overrun = (self.timeout_ms as f64 * OVERRUN_FACTOR) as u64;
        if elapsed_ms >= self.timeout_ms && !(self.busy && elapsed_ms < overrun) {
            return MediaPollVerdict::TimedOut {
                busy: self.busy,
                elapsed_ms,
            };
        }

        if state.get("approval").and_then(Value::as_bool) == Some(true) {
            self.denied = true;
            self.text_done_at = None;
            // The caller clicks Deny; the state machine only records that the
            // attempt was interrupted.
            return MediaPollVerdict::Waiting;
        }

        let attachments = parse_attachments(state);
        let new_attachments = if attachments.len() > self.base_attachments {
            &attachments[self.base_attachments..]
        } else {
            &[][..]
        };
        let fresh: Vec<&Attachment> = new_attachments
            .iter()
            .filter(|attachment| !attachment.src.is_empty() && attachment.kind == self.kind)
            .collect();
        if let Some(last) = fresh.last() {
            return MediaPollVerdict::Ready((*last).clone());
        }

        let generating = state.get("generating").and_then(Value::as_bool) == Some(true);
        self.busy = generating
            || new_attachments
                .iter()
                .any(|attachment| attachment.tid.contains(&self.kind));
        // An attachment node for this kind exists but its (blob) src has not
        // resolved yet: still finalising.
        if new_attachments
            .iter()
            .any(|attachment| attachment.tid.contains(&self.kind))
        {
            self.text_done_at = None;
            return MediaPollVerdict::Waiting;
        }

        let agent_count = state.get("agentCount").and_then(Value::as_u64).unwrap_or(0);
        let text = state.get("lastText").and_then(Value::as_str).unwrap_or("");
        if agent_count > self.base_count && !text.is_empty() && !generating {
            match self.text_done_at {
                None => {
                    self.text_done_at = Some(now);
                    MediaPollVerdict::Waiting
                }
                Some(done_at)
                    if now.duration_since(done_at).as_millis() as u64 >= self.grace_ms =>
                {
                    if !self.asked_to_attach {
                        self.asked_to_attach = true;
                        self.text_done_at = None;
                        self.base_count = agent_count;
                        MediaPollVerdict::AskForAttachment(attach_request_prompt(
                            &self.kind,
                            self.denied,
                        ))
                    } else {
                        MediaPollVerdict::TextOnly(text.to_string())
                    }
                }
                Some(_) => MediaPollVerdict::Waiting,
            }
        } else {
            self.text_done_at = None;
            MediaPollVerdict::Waiting
        }
    }

    /// True once the request for the attachment has been sent, so the caller
    /// can try the bubble's links before giving up.
    pub fn asked_to_attach(&self) -> bool {
        self.asked_to_attach
    }
}

/// `resolveImageRef(ref)` for the two shapes that need no network: a `data:`
/// URI. An `http(s)` ref must be fetched by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageRef {
    /// `(base64, mime)` from a `data:image/…;base64,…` URI.
    Data { b64: String, mime: String },
    /// A URL the caller fetches.
    Remote(String),
}

/// Classify an image reference.
pub fn classify_image_ref(reference: &str) -> Option<ImageRef> {
    let trimmed = reference.trim();
    if let Some(rest) = trimmed.strip_prefix("data:") {
        let (meta, payload) = rest.split_once(',')?;
        if !meta.ends_with(";base64") {
            return None;
        }
        let mime = meta.trim_end_matches(";base64").to_string();
        if !mime.starts_with("image/") {
            return None;
        }
        return Some(ImageRef::Data {
            b64: payload.to_string(),
            mime,
        });
    }
    if trimmed.len() > 7 {
        let prefix = trimmed[..7].to_lowercase();
        if prefix.starts_with("http:")
            || prefix.starts_with("https:")
            || trimmed.to_lowercase().starts_with("https:/")
        {
            return Some(ImageRef::Remote(trimmed.to_string()));
        }
    }
    if trimmed.to_lowercase().starts_with("https://")
        || trimmed.to_lowercase().starts_with("http://")
    {
        return Some(ImageRef::Remote(trimmed.to_string()));
    }
    None
}

/// `pollChat`'s completion rule: the reply is done when its text stops changing
/// for `STABLE_POLLS_DONE` polls while the page is idle, or
/// `STABLE_POLLS_FORCE` polls regardless.
pub struct PollTracker {
    emitted: String,
    last: Option<String>,
    stable: u32,
    base_count: u64,
    base_text: String,
    got_first: bool,
}

/// `STABLE_POLLS_DONE`.
pub const STABLE_POLLS_DONE: u32 = 4;
/// `STABLE_POLLS_FORCE`.
pub const STABLE_POLLS_FORCE: u32 = 12;

impl PollTracker {
    pub fn new(base_count: u64, base_text: &str) -> Self {
        PollTracker {
            emitted: String::new(),
            last: None,
            stable: 0,
            base_count,
            base_text: base_text.to_string(),
            got_first: false,
        }
    }

    /// Feed one poll's state. Returns the delta to emit, and whether the reply
    /// is finished.
    pub fn observe(
        &mut self,
        agent_count: u64,
        text: &str,
        generating: bool,
    ) -> (Option<String>, bool) {
        let is_new = agent_count > self.base_count || (!text.is_empty() && text != self.base_text);
        if !is_new || text.is_empty() {
            return (None, false);
        }
        self.got_first = true;
        if self.last.as_deref() != Some(text) {
            let delta = if text.starts_with(&self.emitted) {
                text[self.emitted.len()..].to_string()
            } else {
                text.to_string()
            };
            self.last = Some(text.to_string());
            self.stable = 0;
            if delta.is_empty() {
                return (None, false);
            }
            self.emitted = text.to_string();
            return (Some(delta), false);
        }
        self.stable += 1;
        let done =
            (!generating && self.stable >= STABLE_POLLS_DONE) || self.stable >= STABLE_POLLS_FORCE;
        (None, done)
    }

    /// The full reply emitted so far.
    pub fn emitted(&self) -> &str {
        &self.emitted
    }

    /// Whether any text has been seen at all.
    pub fn got_first(&self) -> bool {
        self.got_first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_pairs_skip_attributes_and_empties() {
        let pairs = parse_cookie_pairs(
            "hatch_sess=a; hatch_gw=b; Path=/; Domain=.muse.ai; Secure; empty=; novalue",
        );
        assert_eq!(
            pairs,
            vec![
                ("hatch_sess".to_string(), "a".to_string()),
                ("hatch_gw".to_string(), "b".to_string())
            ]
        );
    }

    #[test]
    fn a_cookie_value_may_contain_equals() {
        let pairs = parse_cookie_pairs("t=a=b=c");
        assert_eq!(pairs[0].1, "a=b=c");
    }

    #[test]
    fn the_session_cookie_check_lists_what_is_missing() {
        let pairs = parse_cookie_pairs("hatch_sess=a; hatch_gw=b");
        assert_eq!(
            missing_session_cookies(&pairs),
            vec!["hatch_vml", "hatch_native_auth_device"]
        );
        let complete =
            parse_cookie_pairs("hatch_sess=a; hatch_gw=b; hatch_vml=c; hatch_native_auth_device=d");
        assert!(missing_session_cookies(&complete).is_empty());
    }

    #[test]
    fn a_set_cookie_line_yields_its_pair_and_expiry() {
        let parsed =
            parse_set_cookie("hatch_gw=new; Path=/; Expires=Wed, 21 Oct 2026 07:28:00 GMT")
                .unwrap();
        assert_eq!(parsed.name, "hatch_gw");
        assert_eq!(parsed.value, "new");
        // 2026-10-21T07:28:00Z
        assert_eq!(parsed.expires, 1_792_567_680);
        let bare = parse_set_cookie("a=1").unwrap();
        assert_eq!(bare.expires, 0);
        assert!(parse_set_cookie("no-equals").is_none());
    }

    #[test]
    fn a_lone_user_turn_is_sent_verbatim() {
        let (text, images) = flatten_messages(&[json!({"role": "user", "content": "hi"})]);
        assert_eq!(text, "hi");
        assert!(images.is_empty());
    }

    #[test]
    fn a_conversation_becomes_labelled_blocks_with_an_instruction() {
        let (text, _) = flatten_messages(&[
            json!({"role": "system", "content": "be terse"}),
            json!({"role": "user", "content": "hi"}),
            json!({"role": "assistant", "content": "hello"}),
        ]);
        assert_eq!(
            text,
            "[System]\nbe terse\n\n[User]\nhi\n\n[Assistant]\nhello\n\n[Instruction]\n\
             Continue the conversation above and reply as the Assistant to the last User message. \
             Output only the reply."
        );
    }

    #[test]
    fn image_parts_are_collected_in_order() {
        let (text, images) = flatten_messages(&[json!({
            "role": "user",
            "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "https://a/1.png"}},
                {"type": "input_image", "image_url": "data:image/png;base64,AAA"}
            ]
        })]);
        assert_eq!(text, "look");
        assert_eq!(images, vec!["https://a/1.png", "data:image/png;base64,AAA"]);
    }

    #[test]
    fn media_urls_rank_blob_and_extension_above_hosts_and_paths() {
        let links = vec![
            "https://example.com/api/download/1".to_string(),
            "https://videodelivery.net/abc".to_string(),
            "https://x.test/clip.mp4".to_string(),
        ];
        assert_eq!(
            pick_media_url(&links, "video").as_deref(),
            Some("https://x.test/clip.mp4")
        );
        let host_only = vec![
            "https://example.com/nothing".to_string(),
            "https://videodelivery.net/abc".to_string(),
        ];
        assert_eq!(
            pick_media_url(&host_only, "video").as_deref(),
            Some("https://videodelivery.net/abc")
        );
        assert_eq!(pick_media_url(&["mailto:a@b".to_string()], "image"), None);
        assert_eq!(pick_media_url(&[], "image"), None);
    }

    #[test]
    fn a_query_string_does_not_hide_the_extension() {
        let links = vec!["https://cdn.test/a.png?token=1#frag".to_string()];
        assert_eq!(
            pick_media_url(&links, "image").as_deref(),
            Some("https://cdn.test/a.png?token=1#frag")
        );
    }

    #[test]
    fn the_attachment_prompt_switches_wording_when_denied() {
        assert_eq!(
            attach_request_prompt("image", false),
            "Please attach the final image file here in the chat, as a single attachment."
        );
        assert_eq!(
            attach_request_prompt("video", true),
            "Please attach the final video file here in the chat instead of uploading it."
        );
    }

    #[test]
    fn a_fresh_attachment_of_the_right_kind_finishes_the_poll() {
        let base = json!({"agentCount": 1, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, IMAGE_TIMEOUT_MS);
        let now = std::time::Instant::now();
        let state = json!({
            "agentCount": 1,
            "attachments": [{"tid": "hatch-chat-attachment-presentation-image", "kind": "image", "src": "blob:x", "w": 10, "h": 10}],
            "generating": false,
        });
        match tracker.poll(&state, now) {
            MediaPollVerdict::Ready(attachment) => {
                assert_eq!(attachment.src, "blob:x");
                assert_eq!(attachment.kind, "image");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn an_attachment_without_a_source_yet_keeps_waiting() {
        let base = json!({"agentCount": 1, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, IMAGE_TIMEOUT_MS);
        let now = std::time::Instant::now();
        let state = json!({
            "agentCount": 1,
            "attachments": [{"tid": "x-image-y", "kind": "image", "src": "", "w": 0, "h": 0}],
            "generating": false,
        });
        assert_eq!(tracker.poll(&state, now), MediaPollVerdict::Waiting);
    }

    #[test]
    fn a_text_only_reply_asks_for_the_attachment_once() {
        let base = json!({"agentCount": 0, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, IMAGE_TIMEOUT_MS);
        let start = std::time::Instant::now();
        let state = json!({
            "agentCount": 1,
            "attachments": [],
            "generating": false,
            "lastText": "I can't make that image.",
        });
        assert_eq!(tracker.poll(&state, start), MediaPollVerdict::Waiting);
        let later = start + std::time::Duration::from_millis(MEDIA_GRACE_IMAGE_MS + 1);
        match tracker.poll(&state, later) {
            MediaPollVerdict::AskForAttachment(prompt) => {
                assert!(prompt.contains("attach the final image file"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(tracker.asked_to_attach());
    }

    #[test]
    fn a_second_text_only_reply_is_reported_not_re_asked() {
        let base = json!({"agentCount": 0, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, IMAGE_TIMEOUT_MS);
        let start = std::time::Instant::now();
        let state =
            json!({"agentCount": 1, "attachments": [], "generating": false, "lastText": "no"});
        tracker.poll(&state, start);
        let ask_at = start + std::time::Duration::from_millis(MEDIA_GRACE_IMAGE_MS + 1);
        tracker.poll(&state, ask_at);
        // Answering the request opens a *new* bubble; the source raises
        // `baseCount` to the current count, so only that new turn can report
        // text-only.
        let second = json!({"agentCount": 2, "attachments": [], "generating": false, "lastText": "still no"});
        assert_eq!(tracker.poll(&second, ask_at), MediaPollVerdict::Waiting);
        let after = ask_at + std::time::Duration::from_millis(MEDIA_GRACE_IMAGE_MS + 1);
        match tracker.poll(&second, after) {
            MediaPollVerdict::TextOnly(text) => assert_eq!(text, "still no"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn an_idle_page_times_out() {
        let base = json!({"agentCount": 0, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, 1_000);
        let start = std::time::Instant::now();
        let idle = json!({"agentCount": 0, "attachments": [], "generating": false});
        assert_eq!(tracker.poll(&idle, start), MediaPollVerdict::Waiting);
        match tracker.poll(&idle, start + std::time::Duration::from_millis(1_001)) {
            MediaPollVerdict::TimedOut { busy, .. } => assert!(!busy),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn a_busy_page_overruns_the_timeout_before_giving_up() {
        let base = json!({"agentCount": 0, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, 1_000);
        let start = std::time::Instant::now();
        let busy = json!({"agentCount": 1, "attachments": [], "generating": true, "lastText": ""});
        tracker.poll(&busy, start);
        // Still inside the 2.5x overrun window: no timeout yet.
        assert_eq!(
            tracker.poll(&busy, start + std::time::Duration::from_millis(2_000)),
            MediaPollVerdict::Waiting
        );
        match tracker.poll(&busy, start + std::time::Duration::from_millis(2_600)) {
            MediaPollVerdict::TimedOut { busy, .. } => assert!(busy),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn an_approval_card_resets_the_text_timer() {
        let base = json!({"agentCount": 0, "attachments": []});
        let mut tracker = MediaTracker::new("image", &base, IMAGE_TIMEOUT_MS);
        let start = std::time::Instant::now();
        let text =
            json!({"agentCount": 1, "attachments": [], "generating": false, "lastText": "done"});
        tracker.poll(&text, start);
        let approval =
            json!({"agentCount": 1, "attachments": [], "generating": false, "approval": true});
        assert_eq!(
            tracker.poll(&approval, start + std::time::Duration::from_millis(5_000)),
            MediaPollVerdict::Waiting
        );
        // The clock restarted, so the grace window has not elapsed yet.
        assert_eq!(
            tracker.poll(&text, start + std::time::Duration::from_millis(5_100)),
            MediaPollVerdict::Waiting
        );
    }

    #[test]
    fn data_uris_are_decoded_and_remote_refs_left_to_the_caller() {
        match classify_image_ref("data:image/png;base64,AAAA").unwrap() {
            ImageRef::Data { b64, mime } => {
                assert_eq!(b64, "AAAA");
                assert_eq!(mime, "image/png");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            classify_image_ref("https://cdn/x.png"),
            Some(ImageRef::Remote("https://cdn/x.png".into()))
        );
        assert_eq!(classify_image_ref("not-an-image"), None);
        assert_eq!(classify_image_ref("data:text/plain;base64,AA"), None);
    }

    #[test]
    fn the_poll_rule_emits_only_the_delta_and_finishes_on_stability() {
        let mut tracker = PollTracker::new(0, "");
        assert_eq!(tracker.observe(1, "Hel", true), (Some("Hel".into()), false));
        assert_eq!(
            tracker.observe(1, "Hello", true),
            (Some("lo".into()), false)
        );
        // Unchanged text while generating: counts toward the force threshold.
        let mut stable = 0;
        loop {
            let (delta, done) = tracker.observe(1, "Hello", true);
            assert!(delta.is_none());
            stable += 1;
            if done {
                break;
            }
            assert!(stable < 20, "the force threshold must end the poll");
        }
        assert_eq!(tracker.emitted(), "Hello");
        assert!(tracker.got_first());
    }

    #[test]
    fn an_idle_page_finishes_sooner_than_a_generating_one() {
        let mut tracker = PollTracker::new(0, "");
        tracker.observe(1, "done", false);
        let mut polls = 0;
        loop {
            polls += 1;
            if tracker.observe(1, "done", false).1 {
                break;
            }
        }
        assert_eq!(polls, STABLE_POLLS_DONE);
    }

    #[test]
    fn a_reply_that_never_started_is_not_mistaken_for_completion() {
        let mut tracker = PollTracker::new(2, "old answer");
        assert_eq!(tracker.observe(2, "old answer", false), (None, false));
        assert!(!tracker.got_first());
    }

    #[test]
    fn the_media_prompt_orders_its_hints_like_the_source() {
        assert_eq!(
            media_prompt("a cat", "image", Some("16:9"), None, false),
            "Generate an image (aspect ratio 16:9): a cat"
        );
        assert_eq!(
            media_prompt("spin", "video", None, Some("5"), true),
            "Animate the attached image into a video (5 seconds long): spin"
        );
        assert_eq!(
            media_prompt("x", "video", None, None, false),
            "Generate a video: x"
        );
    }

    #[test]
    fn error_kinds_map_to_the_fallback_statuses() {
        assert_eq!(status_for_error(&MuseError::Auth("x".into())), 401);
        assert_eq!(status_for_error(&MuseError::Quota("x".into())), 429);
        assert_eq!(status_for_error(&MuseError::Timeout("x".into())), 504);
        assert_eq!(status_for_error(&MuseError::Upstream("x".into())), 502);
        assert_eq!(status_for_error(&MuseError::Aborted), 499);
    }

    #[test]
    fn completion_shapes_match_the_source() {
        let body = chat_completion("hi", "muse-chat", "stop", 1_700_000_000_000);
        assert_eq!(body["object"], json!("chat.completion"));
        assert_eq!(body["id"], json!("chatcmpl-muw-1700000000000"));
        assert_eq!(body["choices"][0]["message"]["content"], json!("hi"));
        let chunk = stream_chunk("", "muse-chat", Some("stop"), 1_700_000_000_000);
        assert_eq!(chunk["choices"][0]["delta"], json!({}));
        assert_eq!(chunk["choices"][0]["finish_reason"], json!("stop"));
    }
}
