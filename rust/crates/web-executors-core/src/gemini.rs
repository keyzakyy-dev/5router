//! Pure half of `open-sse/executors/gemini-web.js` and its `gemini-web/`
//! modules.
//!
//! | JS | Rust |
//! |---|---|
//! | `buildGeminiPrompt` | [`build_prompt`] |
//! | `buildGeminiToolPrompt` | [`build_tool_prompt`] |
//! | `formatChatCompletion` / `formatStreamChunk` | [`chat_completion`], [`stream_chunk`] |
//! | `resolveGeminiWebCookie` + `parseCookies` | [`resolve_cookie`], [`parse_cookies`] |
//! | `gemini-web/capabilities.js` | [`is_forcing_tool_choice`], [`requests_thinking_budget`], [`check_unsupported_controls`] |
//! | `gemini-web/modeSelection.js` (the mode table + failure text) | [`model_mode`], [`describe_mode_selection_failure`] |
//! | `gemini-web/domCapture.js` (the stability rule + scripts) | [`ReplyTracker`], [`read_reply_state_script`] |
//! | `gemini-web/imageGen.js` (the prompt + the readiness rule) | [`image_prompt`], [`pick_ready_image`] |
//!
//! # What is *not* here
//!
//! Every selector click and every poll lives in the server transport: it needs
//! the CDP page. This module owns the decisions those steps make — which model
//! maps to which UI mode, when a reply counts as finished, which `<img>` is the
//! generated one — so the transport is a sequence of calls rather than a
//! re-derivation.
//!
//! # Fail-closed mode selection
//!
//! `gemini-3.1-pro` is the mode `/app` already opens to, so it needs no
//! interaction. Every other advertised model must be switched to **and read
//! back**; a switch that cannot be confirmed is a rejection, never a silent run
//! under a different model's label. The reason strings are the source's, because
//! the client-facing message is built from them.

use serde_json::{json, Value};

/// `GEMINI_URL`.
pub const GEMINI_URL: &str = "https://gemini.google.com/app";
/// `DEFAULT_MODEL_ID` — the response label when no model was requested.
pub const DEFAULT_MODEL_ID: &str = "gemini-2.5-pro";
/// `GEMINI_USER_AGENT`.
pub const GEMINI_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
/// `GEMINI_WEB_UNSUPPORTED_CONTROL_CODE`.
pub const UNSUPPORTED_CONTROL_CODE: &str = "unsupported_control_for_provider";
/// `domCapture.POLL_INTERVAL_MS`.
pub const POLL_INTERVAL_MS: u64 = 400;
/// `domCapture.STABLE_POLLS_DONE`.
pub const STABLE_POLLS_DONE: u32 = 5;
/// `domCapture.STABLE_POLLS_FORCE`.
pub const STABLE_POLLS_FORCE: u32 = 20;
/// `domCapture.FIRST_TOKEN_TIMEOUT_MS`.
pub const FIRST_TOKEN_TIMEOUT_MS: u64 = 30_000;
/// `domCapture.REPLY_TIMEOUT_MS`.
pub const REPLY_TIMEOUT_MS: u64 = 60_000;
/// `imageGen.POLL_INTERVAL_MS`.
pub const IMAGE_POLL_INTERVAL_MS: u64 = 1_000;
/// `imageGen.IMAGE_TIMEOUT_MS`.
pub const IMAGE_TIMEOUT_MS: u64 = 120_000;
/// `imageGen.MIN_IMAGE_EDGE`.
pub const MIN_IMAGE_EDGE: u64 = 100;

/// `domCapture.ASSISTANT_SELECTOR`.
pub const ASSISTANT_SELECTOR: &str = "model-response, message-content";
/// `domCapture`'s generating marker.
pub const GENERATING_SELECTOR: &str =
    "[data-test-id=\"thinking-overlay-content\"], button[aria-label*=\"Stop\" i]";
/// The composer selector the readiness check waits on.
pub const COMPOSER_SELECTOR: &str = ".ql-editor, [contenteditable='true']";

// ── Prompt shaping ─────────────────────────────────────────────────────────

/// One text-bearing message of the flattened history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    role: String,
    content: String,
}

fn text_lines(messages: &[Value]) -> Vec<Line> {
    messages
        .iter()
        .filter_map(|message| {
            let content = message.get("content").and_then(Value::as_str)?;
            if content.trim().is_empty() {
                return None;
            }
            Some(Line {
                role: message
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("user")
                    .to_string(),
                content: content.to_string(),
            })
        })
        .collect()
}

/// `buildGeminiPrompt(messages)`.
///
/// gemini-web opens a fresh `/app` page per request and captures only the first
/// `StreamGenerate` reply, so it has no upstream conversation id to thread: the
/// whole history is flattened into the one prompt. A single user turn with no
/// system message is returned byte-for-byte.
pub fn build_prompt(messages: &[Value]) -> String {
    let lines = text_lines(messages);
    let last_user = lines.iter().rposition(|line| line.role == "user");
    let last_user_content = last_user
        .map(|index| lines[index].content.clone())
        .unwrap_or_default();

    let prior_turns: Vec<&Line> = match last_user {
        Some(index) => lines[..index]
            .iter()
            .filter(|line| line.role == "user" || line.role == "assistant")
            .collect(),
        None => Vec::new(),
    };
    let system_text = lines
        .iter()
        .filter(|line| line.role == "system")
        .map(|line| line.content.clone())
        .collect::<Vec<_>>()
        .join("\n\n");

    if prior_turns.is_empty() && system_text.is_empty() {
        return last_user_content;
    }
    if prior_turns.is_empty() {
        return format!("System:\n{system_text}\n\n{last_user_content}");
    }
    let history = prior_turns
        .iter()
        .map(|line| {
            let label = if line.role == "assistant" {
                "Assistant"
            } else {
                "User"
            };
            format!("{label}: {}", line.content)
        })
        .collect::<Vec<_>>()
        .join("\n\n");

    let mut parts: Vec<String> = Vec::new();
    if !system_text.is_empty() {
        parts.push(format!("System:\n{system_text}"));
    }
    parts.push(format!("Previous conversation:\n{history}"));
    parts.push(format!("Current user message:\n{last_user_content}"));
    parts.join("\n\n")
}

/// `buildGeminiToolPrompt(effectiveMessages)`.
///
/// The boundary is the current ask itself, not "everything before the last user
/// message": a tool round usually arrives as `system, user, assistant(tool_calls),
/// tool` with nothing after the result, and slicing at the last user message
/// would drop the very turns that prove the tool already ran.
pub fn build_tool_prompt(messages: &[Value]) -> String {
    let tool_prompt = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .filter_map(|message| message.get("content").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n\n");
    let last_user_index = messages
        .iter()
        .rposition(|message| message.get("role").and_then(Value::as_str) == Some("user"));
    let user_text = last_user_index
        .and_then(|index| messages[index].get("content").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();

    let mut prior: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if Some(index) == last_user_index {
            continue;
        }
        if let Some(content) = message.get("content").and_then(Value::as_str) {
            if !content.trim().is_empty() {
                match message.get("role").and_then(Value::as_str).unwrap_or("") {
                    "user" => prior.push(format!("User: {content}")),
                    "assistant" => prior.push(format!("Assistant: {content}")),
                    "tool" => {
                        let id = message
                            .get("tool_call_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        prior.push(if id.is_empty() {
                            format!("Tool result: {content}")
                        } else {
                            format!("Tool result [{id}]: {content}")
                        });
                    }
                    _ => {}
                }
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("{}");
                let id = call
                    .get("id")
                    .and_then(Value::as_str)
                    .map(|id| format!(" [{id}]"))
                    .unwrap_or_default();
                prior.push(format!("Assistant requested tool{id}: {name}({arguments})"));
            }
        }
    }

    if prior.is_empty() {
        return if tool_prompt.is_empty() {
            user_text
        } else {
            format!("{tool_prompt}\n\n{user_text}")
        };
    }
    let mut parts: Vec<String> = Vec::new();
    if !tool_prompt.is_empty() {
        parts.push(tool_prompt);
    }
    parts.push(format!("Previous conversation:\n{}", prior.join("\n\n")));
    parts.push(format!("Current user message:\n{user_text}"));
    parts.join("\n\n")
}

// ── Response writers ───────────────────────────────────────────────────────

/// `formatChatCompletion`.
pub fn chat_completion(content: &str, model: &str, finish_reason: &str, now_ms: i64) -> Value {
    json!({
        "id": format!("chatcmpl-{now_ms}"),
        "object": "chat.completion",
        "created": now_ms.div_euclid(1000),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": content, "finish_reason": finish_reason, "logprobs": Value::Null},
            "usage": Value::Null,
        }],
        "usage": {"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0},
    })
}

/// `formatStreamChunk`.
pub fn stream_chunk(content: &str, model: &str, finish_reason: Option<&str>, now_ms: i64) -> Value {
    let delta = if content.is_empty() {
        json!({})
    } else {
        json!({"content": content})
    };
    json!({
        "id": format!("chatcmpl-{now_ms}"),
        "object": "chat.completion.chunk",
        "created": now_ms.div_euclid(1000),
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_reason.map(|r| json!(r)).unwrap_or(Value::Null),
        }],
    })
}

// ── Capabilities ───────────────────────────────────────────────────────────

/// `SATISFIED_EFFORT_LEVELS` — a non-thinking provider already complies.
const SATISFIED_EFFORT_LEVELS: [&str; 2] = ["none", "minimal"];
/// `FORCING_TOOL_CHOICE_STRINGS`.
const FORCING_TOOL_CHOICE_STRINGS: [&str; 2] = ["required", "any"];
/// `FORCING_TOOL_CHOICE_TYPES`.
const FORCING_TOOL_CHOICE_TYPES: [&str; 3] = ["function", "tool", "any"];

fn normalize_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_lowercase)
}

/// `isForcingToolChoice(toolChoice)`.
pub fn is_forcing_tool_choice(tool_choice: Option<&Value>) -> bool {
    if let Some(as_string) = normalize_string(tool_choice) {
        return FORCING_TOOL_CHOICE_STRINGS.contains(&as_string.as_str());
    }
    match tool_choice {
        Some(Value::Object(map)) => map
            .get("type")
            .and_then(|t| normalize_string(Some(t)))
            .is_some_and(|kind| FORCING_TOOL_CHOICE_TYPES.contains(&kind.as_str())),
        _ => false,
    }
}

/// `requestsThinkingBudget(reasoningEffort)`.
pub fn requests_thinking_budget(reasoning_effort: Option<&Value>) -> bool {
    match normalize_string(reasoning_effort) {
        None => false,
        Some(effort) => !SATISFIED_EFFORT_LEVELS.contains(&effort.as_str()),
    }
}

/// A rejected control and the message the client gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlViolation {
    pub param: &'static str,
    pub message: String,
}

/// `checkGeminiWebUnsupportedControls(body)` — the first violation, if any.
pub fn check_unsupported_controls(body: &Value) -> Option<ControlViolation> {
    if requests_thinking_budget(body.get("reasoning_effort")) {
        return Some(ControlViolation {
            param: "reasoning_effort",
            message: "Model provider \"gemini-web\" does not support \"reasoning_effort\". It \
                      drives the gemini.google.com web UI through a typed prompt and has no \
                      thinking-budget control to set, so any effort above \"minimal\" would be \
                      silently ignored. Remove \"reasoning_effort\" (or send \"none\"/\"minimal\") \
                      or route to a reasoning-capable model."
                .to_string(),
        });
    }
    if is_forcing_tool_choice(body.get("tool_choice")) {
        return Some(ControlViolation {
            param: "tool_choice",
            message: "Model provider \"gemini-web\" cannot guarantee a forced tool call. Its \
                      tool support is prompt-emulated — the model is asked to emit a tool block \
                      and may answer with prose instead — so \"tool_choice\" values that require \
                      one (\"required\", \"any\", or a named function) cannot be honored. Use \
                      \"auto\" to keep best-effort tool calling, or route to a model with native \
                      function calling."
                .to_string(),
        });
    }
    None
}

// ── Mode selection ─────────────────────────────────────────────────────────

/// One Gemini UI mode and how to confirm it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeDescriptor {
    pub id: &'static str,
    /// `/app` already opens in this mode, so no interaction is attempted.
    pub is_default: bool,
    pub toggle_selector: &'static str,
    pub active_indicator_selector: &'static str,
    /// The pattern the indicator text must match.
    pub expected_pattern: &'static str,
}

const MODEL_TOGGLE: &str = "[data-test-id=\"bard-mode-menu-button\"], \
     button[aria-haspopup=\"menu\"][aria-label*=\"model\" i]";
const MODEL_INDICATOR: &str =
    "[data-test-id=\"bard-mode-menu-button\"] .mode-title, [data-test-id=\"bard-mode-menu-button\"]";

/// `GEMINI_WEB_MODEL_MODES`.
const MODEL_MODES: [ModeDescriptor; 3] = [
    ModeDescriptor {
        id: "gemini-3.1-pro",
        is_default: true,
        toggle_selector: "",
        active_indicator_selector: "",
        expected_pattern: "",
    },
    ModeDescriptor {
        id: "gemini-3.7-flash",
        is_default: false,
        toggle_selector: MODEL_TOGGLE,
        active_indicator_selector: MODEL_INDICATOR,
        expected_pattern: "flash-not-lite",
    },
    ModeDescriptor {
        id: "gemini-3.1-flash-lite",
        is_default: false,
        toggle_selector: MODEL_TOGGLE,
        active_indicator_selector: MODEL_INDICATOR,
        expected_pattern: "flash-lite",
    },
];

/// `GEMINI_WEB_EXTENDED_THINKING_MODE`.
const EXTENDED_THINKING: ModeDescriptor = ModeDescriptor {
    id: "extended-thinking",
    is_default: false,
    toggle_selector: "[data-test-id=\"deep-think-toggle\"], \
                      button[aria-label*=\"extended thinking\" i], \
                      button[aria-label*=\"deep think\" i]",
    active_indicator_selector: "[data-test-id=\"deep-think-toggle\"][aria-pressed=\"true\"], \
                                [data-test-id=\"deep-think-toggle\"].is-active",
    expected_pattern: "thinking",
};

/// `resolveGeminiModelMode(modelId)`.
pub fn model_mode(model_id: &str) -> Option<&'static ModeDescriptor> {
    MODEL_MODES.iter().find(|mode| mode.id == model_id)
}

/// The Extended Thinking control.
pub fn extended_thinking_mode() -> &'static ModeDescriptor {
    &EXTENDED_THINKING
}

/// The reason strings a failed selection reports.
pub const REASON_UNKNOWN_MODEL: &str = "unknown_model";
/// `control_not_found`.
pub const REASON_CONTROL_NOT_FOUND: &str = "control_not_found";
/// `indicator_not_found`.
pub const REASON_INDICATOR_NOT_FOUND: &str = "indicator_not_found";
/// `indicator_mismatch`.
pub const REASON_INDICATOR_MISMATCH: &str = "indicator_mismatch";

/// Does `text` confirm `descriptor`?
///
/// The source tests a `RegExp`; the two patterns it ships are expressed as the
/// rules they encode, so no regex engine is needed and the rule is legible.
pub fn pattern_matches(descriptor: &ModeDescriptor, text: &str) -> bool {
    let lower = text.to_lowercase();
    match descriptor.expected_pattern {
        // `/\bflash\b(?!.*\blite\b)/i` — "flash" with no "lite" after it.
        // Only reachable with "lite" *before* "flash", since a real indicator
        // reads "3.7 Flash" or "3.1 Flash Lite".
        "flash-not-lite" => {
            let Some(position) = find_word(&lower, "flash") else {
                return false;
            };
            find_word(&lower[position + 5..], "lite").is_none()
        }
        // `/flash.*\blite\b/i`
        "flash-lite" => match (find_word(&lower, "flash"), find_word(&lower, "lite")) {
            (Some(flash), Some(lite)) => lite > flash,
            _ => false,
        },
        // `/thinking|deep think/i` — plain substring, so the rule is faithful
        // even where it accepts a word that merely contains "thinking".
        "thinking" => lower.contains("thinking") || lower.contains("deep think"),
        _ => false,
    }
}

/// Find `needle` at a word boundary, returning its byte offset.
fn find_word(haystack: &str, needle: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut from = 0usize;
    while let Some(offset) = haystack[from..].find(needle) {
        let start = from + offset;
        let before_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let end = start + needle.len();
        let after_ok = end >= bytes.len() || !is_word_byte(bytes[end]);
        if before_ok && after_ok {
            return Some(start);
        }
        from = start + needle.len();
    }
    None
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

const REASON_DETAIL: [(&str, &str); 4] = [
    (
        REASON_UNKNOWN_MODEL,
        "it is not one of the advertised, selectable gweb models",
    ),
    (
        REASON_CONTROL_NOT_FOUND,
        "the Gemini UI control used to switch modes was not found",
    ),
    (
        REASON_INDICATOR_NOT_FOUND,
        "the active-mode indicator used to confirm the switch was not found",
    ),
    (
        REASON_INDICATOR_MISMATCH,
        "the active-mode indicator did not confirm the switch after attempting it",
    ),
];

/// `describeModeSelectionFailure(controlLabel, reason)` — safe to put straight
/// into a response body (no selector text, no stack trace).
pub fn describe_mode_selection_failure(control_label: &str, reason: &str) -> String {
    let detail = REASON_DETAIL
        .iter()
        .find(|(key, _)| *key == reason)
        .map(|(_, detail)| *detail)
        .unwrap_or("the switch could not be verified");
    format!(
        "Model provider \"gemini-web\" could not verify that \"{control_label}\" is actually \
         active in the Gemini web UI ({detail}). Rather than silently answering under a \
         model/mode label that may not be accurate, the request was rejected with \
         \"unsupported_control_for_provider\"."
    )
}

// ── Reply capture ──────────────────────────────────────────────────────────

/// `readReplyState(page)` script, verbatim.
pub fn read_reply_state_script() -> String {
    format!(
        r#"(() => {{
  const msgs = [...document.querySelectorAll({selector})];
  const last = msgs.length ? (msgs[msgs.length - 1].innerText || '').trim() : '';
  return {{
    count: msgs.length,
    lastText: last,
    generating: !!document.querySelector({generating}),
  }};
}})()"#,
        selector = serde_json::to_string(ASSISTANT_SELECTOR).unwrap_or_default(),
        generating = serde_json::to_string(GENERATING_SELECTOR).unwrap_or_default(),
    )
}

/// `readReplyState`'s parsed shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplyState {
    pub count: u64,
    pub last_text: String,
    pub generating: bool,
}

impl ReplyState {
    /// Parse the script's value; anything unreadable is "no change yet".
    pub fn from_value(value: &Value) -> ReplyState {
        ReplyState {
            count: value.get("count").and_then(Value::as_u64).unwrap_or(0),
            last_text: value
                .get("lastText")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            generating: value
                .get("generating")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// One poll's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollVerdict {
    /// Nothing new yet.
    Waiting,
    /// The reply grew; emit this delta.
    Delta(String),
    /// The reply is finished; this is the whole text.
    Done(String),
}

/// `waitForGeminiReply`'s state machine, driven one poll at a time.
///
/// Interim bubble texts ("Searching the web", …) are replaced wholesale by the
/// real answer while the thinking overlay is up, so a delta is only emitted once
/// the overlay is gone — a client must never receive an interim status as
/// content. Completion needs `STABLE_POLLS_DONE` unchanged polls with the overlay
/// gone; `STABLE_POLLS_FORCE` fires regardless, as a UI-change valve.
#[derive(Debug, Clone)]
pub struct ReplyTracker {
    base_count: u64,
    base_text: String,
    emitted: String,
    last: Option<String>,
    stable: u32,
    got_first: bool,
}

impl ReplyTracker {
    pub fn new(base: &ReplyState) -> ReplyTracker {
        ReplyTracker {
            base_count: base.count,
            base_text: base.last_text.clone(),
            emitted: String::new(),
            last: None,
            stable: 0,
            got_first: false,
        }
    }

    /// Apply one poll.
    pub fn poll(&mut self, state: &ReplyState) -> PollVerdict {
        let text = state.last_text.clone();
        let is_new = state.count > self.base_count || (!text.is_empty() && text != self.base_text);
        if !is_new || text.is_empty() {
            // The source only reaches the stability accounting after a new
            // bubble text, so a poll that sees nothing new keeps the count.
            return PollVerdict::Waiting;
        }
        self.got_first = true;

        let mut delta = None;
        if !state.generating && text != self.emitted {
            let next = if text.starts_with(&self.emitted) {
                text[self.emitted.len()..].to_string()
            } else {
                text.clone()
            };
            if !next.is_empty() {
                self.emitted = text.clone();
                delta = Some(next);
            }
        }

        if self.last.as_deref() != Some(text.as_str()) {
            self.last = Some(text.clone());
            self.stable = 0;
        } else {
            self.stable += 1;
        }
        if self.stable >= STABLE_POLLS_FORCE {
            return PollVerdict::Done(if self.emitted.is_empty() {
                text
            } else {
                self.emitted.clone()
            });
        }
        if !state.generating && self.stable >= STABLE_POLLS_DONE && text == self.emitted {
            return PollVerdict::Done(self.emitted.clone());
        }
        match delta {
            Some(delta) => PollVerdict::Delta(delta),
            None => PollVerdict::Waiting,
        }
    }

    /// Has any reply content been seen at all?
    pub fn got_first(&self) -> bool {
        self.got_first
    }
}

// ── Image generation ───────────────────────────────────────────────────────

/// `buildImagePrompt(prompt, size)`.
pub fn image_prompt(prompt: &str, size: Option<&str>) -> String {
    match size {
        Some(size) if !size.is_empty() => {
            format!("Generate an image (aspect ratio {size}): {prompt}")
        }
        _ => format!("Generate an image: {prompt}"),
    }
}

/// `imageGen.READ_IMAGE_STATE` script, verbatim.
pub fn read_image_state_script() -> String {
    format!(
        r#"(() => {{
  const msgs = [...document.querySelectorAll({selector})];
  const last = msgs.length ? msgs[msgs.length - 1] : null;
  const imgs = last
    ? [...last.querySelectorAll('img')].map((i) => ({{
        src: i.currentSrc || i.src || '',
        w: i.naturalWidth || 0,
        h: i.naturalHeight || 0,
      }}))
    : [];
  return {{
    count: msgs.length,
    generating: !!document.querySelector({generating}),
    images: imgs.filter((i) => i.src && !i.src.includes('gstatic') && i.w > 0),
  }};
}})()"#,
        selector = serde_json::to_string(ASSISTANT_SELECTOR).unwrap_or_default(),
        generating = serde_json::to_string(GENERATING_SELECTOR).unwrap_or_default(),
    )
}

/// One `<img>` the image poll saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageCandidate {
    pub src: String,
    pub width: u64,
    pub height: u64,
}

/// Parse the image script's value.
pub fn parse_image_state(value: &Value) -> (u64, bool, Vec<ImageCandidate>) {
    let count = value.get("count").and_then(Value::as_u64).unwrap_or(0);
    let generating = value
        .get("generating")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let images = value
        .get("images")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|image| {
                    let src = image.get("src").and_then(Value::as_str)?;
                    if src.is_empty() {
                        return None;
                    }
                    Some(ImageCandidate {
                        src: src.to_string(),
                        width: image.get("w").and_then(Value::as_u64).unwrap_or(0),
                        height: image.get("h").and_then(Value::as_u64).unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (count, generating, images)
}

/// `waitForGeminiImage`'s completion rule: an `<img>` at least
/// [`MIN_IMAGE_EDGE`] wide with the turn no longer working. The last such image
/// wins, because the newest render is appended.
pub fn pick_ready_image(images: &[ImageCandidate], generating: bool) -> Option<&ImageCandidate> {
    if generating {
        return None;
    }
    images
        .iter()
        .rev()
        .find(|image| image.width >= MIN_IMAGE_EDGE)
}

/// `fetchImageAsBase64`'s in-page script.
///
/// A `data:` URL is decoded directly; a `blob:` / same-origin image is drawn to
/// a canvas (`getImageData` is not needed — the blob may already be revoked, and
/// canvas works without a network round trip). Anything else falls back to
/// `fetch`, which the page's own cookies cover.
pub fn fetch_image_script(src: &str) -> String {
    format!(
        r#"(async () => {{
  const url = {src};
  if (url.startsWith('data:')) {{
    const r = await fetch(url);
    const blob = await r.blob();
    return {{ ok: true, mime: blob.type || 'image/png', b64: url.slice(url.indexOf(',') + 1) }};
  }}
  try {{
    const img = await new Promise((resolve, reject) => {{
      const el = new Image();
      el.onload = () => resolve(el);
      el.onerror = () => reject(new Error('img load failed'));
      el.src = url;
    }});
    const canvas = document.createElement('canvas');
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    canvas.getContext('2d').drawImage(img, 0, 0);
    const dataUrl = canvas.toDataURL('image/png');
    return {{ ok: true, mime: 'image/png', b64: dataUrl.slice(dataUrl.indexOf(',') + 1) }};
  }} catch (e) {{ /* fall through to fetch */ }}
  try {{
    const response = await fetch(url);
    if (!response.ok) return {{ ok: false, err: 'status ' + response.status }};
    const blob = await response.blob();
    const buf = new Uint8Array(await blob.arrayBuffer());
    let s = '';
    for (let i = 0; i < buf.length; i += 0x8000) {{
      s += String.fromCharCode(...buf.subarray(i, i + 0x8000));
    }}
    return {{ ok: true, mime: blob.type || 'image/png', b64: btoa(s) }};
  }} catch (e) {{
    return {{ ok: false, err: String(e) }};
  }}
}})()"#,
        src = serde_json::to_string(src).unwrap_or_default(),
    )
}

// ── Credentials ────────────────────────────────────────────────────────────

/// `parseCookies(raw)` — drop cookie attributes, keep `name=value` pairs.
///
/// The source drops any pair whose *name* is a cookie attribute, because a
/// pasted browser cookie string carries them.
pub fn parse_cookies(raw: &str) -> Vec<(String, String)> {
    const ATTRIBUTES: [&str; 7] = [
        "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
    ];
    raw.split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let separator = part.find('=')?;
            let name = part[..separator].trim();
            let value = part[separator + 1..].trim();
            if name.is_empty() || value.is_empty() {
                return None;
            }
            if ATTRIBUTES.contains(&name.to_lowercase().as_str()) {
                return None;
            }
            Some((name.to_string(), value.to_string()))
        })
        .collect()
}

fn read_credential_string(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

fn read_provider_string(credentials: &Value, keys: &[&str]) -> String {
    let Some(provider_data) = credentials.get("providerSpecificData") else {
        return String::new();
    };
    if !provider_data.is_object() {
        return String::new();
    }
    for key in keys {
        let value = read_credential_string(provider_data.get(*key));
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

/// `resolveGeminiWebCookie(credentials)`.
///
/// `normalize` is `normalizeGeminiCookieInput(raw, name)` — passed in so this
/// module stays free of that helper's own rules.
pub fn resolve_cookie(credentials: &Value, normalize: impl Fn(&str, &str) -> String) -> String {
    let direct = {
        let api_key = read_credential_string(credentials.get("apiKey"));
        if api_key.is_empty() {
            read_credential_string(credentials.get("cookie"))
        } else {
            api_key
        }
    };
    if !direct.is_empty() {
        return normalize(&direct, "");
    }
    let cookie = read_provider_string(credentials, &["cookie"]);
    if !cookie.is_empty() {
        return normalize(&cookie, "");
    }
    let psid = read_provider_string(credentials, &["__Secure-1PSID"]);
    let psidts = read_provider_string(credentials, &["__Secure-1PSIDTS"]);
    let parts: Vec<String> = [
        if psid.is_empty() {
            String::new()
        } else {
            normalize(&psid, "__Secure-1PSID")
        },
        if psidts.is_empty() {
            String::new()
        } else {
            normalize(&psidts, "__Secure-1PSIDTS")
        },
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect();
    parts.join("; ")
}

/// `testConnection(credentials)` — format only, no network call.
pub fn test_connection(credentials: &Value, normalize: impl Fn(&str, &str) -> String) -> bool {
    let cookie = resolve_cookie(credentials, normalize);
    if cookie.is_empty() {
        return false;
    }
    parse_cookies(&cookie)
        .iter()
        .any(|(_, value)| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(items: &[(&str, &str)]) -> Vec<Value> {
        items
            .iter()
            .map(|(role, content)| json!({"role": role, "content": content}))
            .collect()
    }

    #[test]
    fn a_single_user_turn_is_returned_verbatim() {
        assert_eq!(
            build_prompt(&messages(&[("user", "hello there")])),
            "hello there"
        );
    }

    #[test]
    fn a_single_turn_with_a_system_message_prepends_it() {
        let prompt = build_prompt(&messages(&[("system", "be brief"), ("user", "hi")]));
        assert_eq!(prompt, "System:\nbe brief\n\nhi");
    }

    #[test]
    fn a_multi_turn_history_becomes_a_labelled_transcript() {
        let prompt = build_prompt(&messages(&[
            ("system", "sys"),
            ("user", "first"),
            ("assistant", "answer"),
            ("user", "second"),
        ]));
        assert_eq!(
            prompt,
            "System:\nsys\n\nPrevious conversation:\nUser: first\n\nAssistant: answer\n\nCurrent user message:\nsecond"
        );
    }

    #[test]
    fn empty_and_non_string_messages_are_skipped() {
        let prompt = build_prompt(&[
            json!({"role": "user", "content": "   "}),
            json!({"role": "user", "content": [{"type": "text", "text": "x"}]}),
            json!({"role": "user", "content": "real"}),
        ]);
        assert_eq!(prompt, "real");
    }

    #[test]
    fn the_tool_prompt_keeps_the_tool_round_that_followed_the_last_user_turn() {
        let prompt = build_tool_prompt(&[
            json!({"role": "system", "content": "contract"}),
            json!({"role": "user", "content": "list"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c1", "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]}),
            json!({"role": "tool", "tool_call_id": "c1", "content": "a.txt"}),
        ]);
        // The current ask is the last user turn, so the tool round is *prior*
        // and has to be rendered — dropping it made the model call again.
        assert!(prompt.starts_with("contract"));
        assert!(prompt.contains("Assistant requested tool [c1]: bash({\"command\":\"ls\"})"));
        assert!(prompt.contains("Tool result [c1]: a.txt"));
        assert!(prompt.contains("Current user message:\nlist"));
    }

    #[test]
    fn a_single_turn_tool_prompt_is_contract_then_ask() {
        let prompt = build_tool_prompt(&[
            json!({"role": "system", "content": "contract"}),
            json!({"role": "user", "content": "do it"}),
        ]);
        assert_eq!(prompt, "contract\n\ndo it");
    }

    #[test]
    fn the_completion_carries_the_source_shape() {
        let value = chat_completion("hi", "gemini-3.1-pro", "stop", 1_700_000_000_500);
        assert_eq!(value["id"], "chatcmpl-1700000000500");
        assert_eq!(value["created"], 1_700_000_000);
        assert_eq!(value["choices"][0]["message"]["content"], "hi");
        assert_eq!(value["usage"]["total_tokens"], 0);
    }

    #[test]
    fn an_empty_stream_chunk_has_an_empty_delta() {
        let value = stream_chunk("", "m", Some("stop"), 0);
        assert_eq!(value["choices"][0]["delta"], json!({}));
        assert_eq!(value["choices"][0]["finish_reason"], "stop");
        let delta = stream_chunk("x", "m", None, 0);
        assert_eq!(delta["choices"][0]["delta"]["content"], "x");
        assert_eq!(delta["choices"][0]["finish_reason"], Value::Null);
    }

    #[test]
    fn forcing_tool_choices_are_recognized() {
        assert!(is_forcing_tool_choice(Some(&json!("required"))));
        assert!(is_forcing_tool_choice(Some(&json!("ANY"))));
        assert!(is_forcing_tool_choice(Some(&json!({"type": "function"}))));
        assert!(!is_forcing_tool_choice(Some(&json!("auto"))));
        assert!(!is_forcing_tool_choice(Some(&json!("none"))));
        assert!(!is_forcing_tool_choice(None));
    }

    #[test]
    fn satisfied_effort_levels_are_not_a_thinking_budget() {
        assert!(!requests_thinking_budget(Some(&json!("none"))));
        assert!(!requests_thinking_budget(Some(&json!("minimal"))));
        assert!(requests_thinking_budget(Some(&json!("high"))));
        assert!(!requests_thinking_budget(None));
    }

    #[test]
    fn the_first_control_violation_is_reported() {
        let violation = check_unsupported_controls(&json!({"reasoning_effort": "high"}))
            .expect("reasoning_effort");
        assert_eq!(violation.param, "reasoning_effort");
        assert!(violation
            .message
            .contains("does not support \"reasoning_effort\""));
        let forced =
            check_unsupported_controls(&json!({"tool_choice": "required"})).expect("tool_choice");
        assert_eq!(forced.param, "tool_choice");
        assert!(check_unsupported_controls(&json!({"tool_choice": "auto"})).is_none());
    }

    #[test]
    fn the_default_mode_needs_no_switch() {
        let mode = model_mode("gemini-3.1-pro").expect("default");
        assert!(mode.is_default);
        assert!(model_mode("gemini-3.7-flash").is_some());
        assert!(model_mode("gemini-9").is_none());
    }

    #[test]
    fn the_flash_pattern_excludes_flash_lite() {
        let flash = model_mode("gemini-3.7-flash").expect("flash");
        assert!(pattern_matches(flash, "3.7 Flash"));
        assert!(!pattern_matches(flash, "Gemini 3.1 Flash Lite"));
        let lite = model_mode("gemini-3.1-flash-lite").expect("lite");
        assert!(pattern_matches(lite, "Gemini Flash Lite"));
        assert!(!pattern_matches(lite, "Lite Flash"));
        assert!(!pattern_matches(lite, "Pro"));
    }

    #[test]
    fn extended_thinking_accepts_either_label() {
        let mode = extended_thinking_mode();
        assert!(pattern_matches(mode, "Extended Thinking"));
        assert!(pattern_matches(mode, "Deep Think"));
        // A substring match is what the source ships; this documents it.
        assert!(pattern_matches(mode, "Thinkingless"));
    }

    #[test]
    fn the_failure_text_names_the_control_and_never_a_selector() {
        let text = describe_mode_selection_failure("gemini-3.7-flash", REASON_INDICATOR_MISMATCH);
        assert!(text.contains("\"gemini-3.7-flash\""));
        assert!(text.contains("unsupported_control_for_provider"));
        assert!(!text.contains("data-test-id"));
        assert!(!text.contains("["));
    }

    #[test]
    fn the_reply_tracker_waits_for_a_new_bubble() {
        let base = ReplyState {
            count: 1,
            last_text: "old".into(),
            generating: false,
        };
        let mut tracker = ReplyTracker::new(&base);
        assert_eq!(
            tracker.poll(&ReplyState {
                count: 1,
                last_text: "old".into(),
                generating: false
            }),
            PollVerdict::Waiting
        );
    }

    #[test]
    fn an_interim_status_is_never_emitted_while_the_overlay_is_up() {
        let mut tracker = ReplyTracker::new(&ReplyState::default());
        // "Searching the web" with the overlay up — no delta yet.
        let verdict = tracker.poll(&ReplyState {
            count: 1,
            last_text: "Searching the web".into(),
            generating: true,
        });
        assert_eq!(verdict, PollVerdict::Waiting);
    }

    #[test]
    fn growing_text_emits_deltas_and_then_finishes() {
        let mut tracker = ReplyTracker::new(&ReplyState::default());
        assert_eq!(
            // A delta only leaves once the overlay is gone: interim text is
            // replaced wholesale rather than appended.
            tracker.poll(&ReplyState {
                count: 1,
                last_text: "hello".into(),
                generating: false
            }),
            PollVerdict::Delta("hello".into())
        );
        assert_eq!(
            tracker.poll(&ReplyState {
                count: 1,
                last_text: "hello world".into(),
                generating: false
            }),
            PollVerdict::Delta(" world".into())
        );
        let mut verdict = PollVerdict::Waiting;
        for _ in 0..STABLE_POLLS_DONE {
            verdict = tracker.poll(&ReplyState {
                count: 1,
                last_text: "hello world".into(),
                generating: false,
            });
        }
        assert_eq!(verdict, PollVerdict::Done("hello world".into()));
    }

    #[test]
    fn a_never_clearing_overlay_still_finishes_at_the_force_valve() {
        let mut tracker = ReplyTracker::new(&ReplyState::default());
        // The first poll sees the text; every later one repeats it. The force
        // valve fires on the STABLE_POLLS_FORCE-th repeat.
        let mut verdict = tracker.poll(&ReplyState {
            count: 1,
            last_text: "answer".into(),
            generating: true,
        });
        for _ in 0..STABLE_POLLS_FORCE {
            verdict = tracker.poll(&ReplyState {
                count: 1,
                last_text: "answer".into(),
                generating: true,
            });
        }
        assert_eq!(verdict, PollVerdict::Done("answer".into()));
    }

    #[test]
    fn the_image_prompt_carries_the_aspect_hint() {
        assert_eq!(
            image_prompt("a cat", Some("16:9")),
            "Generate an image (aspect ratio 16:9): a cat"
        );
        assert_eq!(image_prompt("a cat", None), "Generate an image: a cat");
    }

    #[test]
    fn a_ready_image_needs_an_edge_and_a_finished_turn() {
        let images = vec![
            ImageCandidate {
                src: "small.png".into(),
                width: 50,
                height: 50,
            },
            ImageCandidate {
                src: "big.png".into(),
                width: 1024,
                height: 572,
            },
        ];
        assert_eq!(
            pick_ready_image(&images, false).map(|image| image.src.as_str()),
            Some("big.png")
        );
        assert_eq!(pick_ready_image(&images, true), None);
        assert_eq!(pick_ready_image(&images[..1], false), None);
    }

    #[test]
    fn the_image_state_parser_drops_empty_sources() {
        let (count, generating, images) = parse_image_state(&json!({
            "count": 2,
            "generating": true,
            "images": [{"src": "", "w": 10, "h": 10}, {"src": "a.png", "w": 300, "h": 200}],
        }));
        assert_eq!(count, 2);
        assert!(generating);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].src, "a.png");
    }

    #[test]
    fn the_image_fetch_script_embeds_the_source_json() {
        let script = fetch_image_script("blob:https://gemini.google.com/abc");
        assert!(script.contains("\"blob:https://gemini.google.com/abc\""));
        assert!(script.contains("toDataURL"));
    }

    #[test]
    fn cookie_attributes_are_dropped() {
        let pairs = parse_cookies(
            "__Secure-1PSID=abc; Path=/; Domain=.google.com; Secure; HttpOnly; __Secure-1PSIDTS=def",
        );
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs[0], ("__Secure-1PSID".into(), "abc".into()));
        assert_eq!(pairs[1], ("__Secure-1PSIDTS".into(), "def".into()));
        assert!(parse_cookies(" ; = ; empty=  ").is_empty());
    }

    fn passthrough(raw: &str, name: &str) -> String {
        if name.is_empty() {
            raw.trim().to_string()
        } else {
            format!("{name}={}", raw.trim())
        }
    }

    #[test]
    fn the_cookie_cascade_prefers_the_direct_value() {
        let credentials =
            json!({"apiKey": "direct", "providerSpecificData": {"cookie": "fallback"}});
        assert_eq!(resolve_cookie(&credentials, passthrough), "direct");

        let cookie_only = json!({"cookie": "top", "providerSpecificData": {"cookie": "nested"}});
        assert_eq!(resolve_cookie(&cookie_only, passthrough), "top");

        let nested = json!({"providerSpecificData": {"cookie": "nested"}});
        assert_eq!(resolve_cookie(&nested, passthrough), "nested");
    }

    #[test]
    fn the_psid_pair_builds_a_header() {
        let credentials = json!({
            "providerSpecificData": {"__Secure-1PSID": "a", "__Secure-1PSIDTS": "b"},
        });
        assert_eq!(
            resolve_cookie(&credentials, passthrough),
            "__Secure-1PSID=a; __Secure-1PSIDTS=b"
        );
        let only_psid = json!({"providerSpecificData": {"__Secure-1PSID": "a"}});
        assert_eq!(resolve_cookie(&only_psid, passthrough), "__Secure-1PSID=a");
        assert_eq!(resolve_cookie(&json!({}), passthrough), "");
    }

    #[test]
    fn test_connection_is_a_format_check() {
        assert!(test_connection(
            &json!({"apiKey": "__Secure-1PSID=abc; Path=/"}),
            passthrough
        ));
        assert!(!test_connection(&json!({"apiKey": "   "}), passthrough));
        assert!(!test_connection(&json!({}), passthrough));
    }

    #[test]
    fn the_reply_scripts_carry_the_selectors() {
        let script = read_reply_state_script();
        assert!(script.contains("model-response, message-content"));
        assert!(script.contains("thinking-overlay-content"));
        let image = read_image_state_script();
        assert!(image.contains("naturalWidth"));
        assert!(image.contains("gstatic"));
    }
}
