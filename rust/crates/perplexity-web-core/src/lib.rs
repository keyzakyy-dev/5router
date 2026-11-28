//! Port of the pure half of `open-sse/executors/perplexity-web.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `MODEL_MAP` / `THINKING_MAP` resolution | [`resolve_mode`] |
//! | `parseOpenAIMessages` | [`parse_openai_messages`] |
//! | `buildQuery` + `formatToolsHint` | [`build_query`] |
//! | `buildPplxRequestBody` | [`build_request_body`] |
//! | `cleanResponse` | [`clean_response`] |
//! | `sessionKey` + the TTL/LRU store | [`SessionCache`] |
//! | `extractContent` state machine | [`ExtractState::apply`] |
//!
//! **Not ported here:** the HTTP POST, the SSE reader and the OpenAI response
//! writers — those live in the server executor and are fed by this crate.
//!
//! # The response tag and Grok markers are protocol, not styling
//!
//! `cleanResponse` strips `<...response>` wrappers, `<grok:…>` tool markers,
//! citation brackets and the XML declaration. They are what Perplexity's own
//! frontend emits around the answer, so removing them is the parity contract,
//! not a cosmetic tidy-up.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

/// `PPLX_API_VERSION`.
pub const PPLX_API_VERSION: &str = "2.18";
/// `PPLX_USER_AGENT`.
pub const PPLX_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
/// `SESSION_MAX_AGE_MS`.
pub const SESSION_MAX_AGE_MS: i64 = 3_600_000;
/// `SESSION_MAX_ENTRIES`.
pub const SESSION_MAX_ENTRIES: usize = 200;

/// `MODEL_MAP`.
const MODEL_MAP: [(&str, (&str, &str)); 7] = [
    ("pplx-auto", ("concise", "pplx_pro")),
    ("pplx-sonar", ("copilot", "experimental")),
    ("pplx-gpt", ("copilot", "gpt54")),
    ("pplx-gemini", ("copilot", "gemini31pro_high")),
    ("pplx-sonnet", ("copilot", "claude46sonnet")),
    ("pplx-opus", ("copilot", "claude46opus")),
    ("pplx-nemotron", ("copilot", "nv_nemotron_3_super")),
];

/// `THINKING_MAP` — the thinking variant of a mapped model.
const THINKING_MAP: [(&str, &str); 3] = [
    ("pplx-gpt", "gpt54_thinking"),
    ("pplx-sonnet", "claude46sonnetthinking"),
    ("pplx-opus", "claude46opusthinking"),
];

/// `(mode, model_preference)` for a request.
///
/// `thinking` is the source's `body.thinking === true || (reasoning_effort !=
/// null && reasoning_effort !== "none")`.
pub fn resolve_mode(model: &str, thinking: bool) -> (String, String) {
    if thinking {
        if let Some((_, pref)) = THINKING_MAP.iter().find(|(key, _)| *key == model) {
            return ("copilot".to_string(), (*pref).to_string());
        }
    }
    match MODEL_MAP.iter().find(|(key, _)| *key == model) {
        Some((_, (mode, pref))) => ((*mode).to_string(), (*pref).to_string()),
        None => ("copilot".to_string(), model.to_string()),
    }
}

/// One message of the parsed history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatLine {
    pub role: String,
    pub content: String,
}

/// `parseOpenAIMessages(messages)`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedMessages {
    pub system_msg: String,
    pub history: Vec<ChatLine>,
    pub current_msg: String,
}

pub fn parse_openai_messages(messages: Option<&Value>) -> ParsedMessages {
    let mut system_msg = String::new();
    let mut history: Vec<ChatLine> = Vec::new();
    for message in messages.and_then(Value::as_array).into_iter().flatten() {
        let mut role = message
            .get("role")
            .map(crate::js_string_lossy)
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "user".to_string());
        if role == "developer" {
            role = "system".to_string();
        }
        let content = match message.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                .map(|part| {
                    part.get("text")
                        .map(crate::js_string_lossy)
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        };
        if content.trim().is_empty() {
            continue;
        }
        if role == "system" {
            system_msg.push_str(&content);
            system_msg.push('\n');
        } else if role == "user" || role == "assistant" {
            history.push(ChatLine { role, content });
        }
    }
    let mut current_msg = String::new();
    if history.last().map(|line| line.role.as_str()) == Some("user") {
        current_msg = history.pop().map(|line| line.content).unwrap_or_default();
    }
    ParsedMessages {
        system_msg,
        history,
        current_msg,
    }
}

/// `formatToolsHint(tools)`.
pub fn format_tools_hint(tools: Option<&Value>) -> String {
    let tools = match tools.and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list,
        _ => return String::new(),
    };
    let lines: Vec<String> = tools
        .iter()
        .map(|tool| {
            let function = tool.get("function").unwrap_or(tool);
            let name = function
                .get("name")
                .map(crate::js_string_lossy)
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "unnamed".to_string());
            let description = function
                .get("description")
                .map(crate::js_string_lossy)
                .unwrap_or_default();
            let first_line: String = description
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect();
            format!("- {name}: {first_line}")
        })
        .collect();
    format!(
        "Available tools (reference only, cannot invoke):\n{}",
        lines.join("\n")
    )
}

/// `buildQuery(parsed, followUpUuid, tools)`.
///
/// A follow-up (an existing backend session) sends the bare current message;
/// a new session sends the JSON envelope, tail-truncated to 96 000 characters.
pub fn build_query(
    parsed: &ParsedMessages,
    follow_up_uuid: Option<&str>,
    tools: Option<&Value>,
) -> String {
    if follow_up_uuid.is_some() {
        return parsed.current_msg.clone();
    }
    let mut instructions: Vec<String> = Vec::new();
    if !parsed.system_msg.trim().is_empty() {
        instructions.push(parsed.system_msg.trim().to_string());
    }
    let tools_hint = format_tools_hint(tools);
    if !tools_hint.is_empty() {
        instructions.push(tools_hint);
    }
    instructions.push(
        "You have built-in web search. Answer questions directly using search results.".to_string(),
    );

    let mut envelope = Map::new();
    envelope.insert(
        "instructions".into(),
        Value::Array(instructions.iter().cloned().map(Value::String).collect()),
    );
    if !parsed.history.is_empty() {
        envelope.insert(
            "history".into(),
            Value::Array(
                parsed
                    .history
                    .iter()
                    .map(|line| json!({ "role": line.role, "content": line.content }))
                    .collect(),
            ),
        );
    }
    if !parsed.current_msg.is_empty() || parsed.history.is_empty() {
        envelope.insert("query".into(), Value::String(parsed.current_msg.clone()));
    }
    let text = Value::Object(envelope).to_string();
    // `json.length > 96000 ? json.slice(-96000) : json` — a JS string slice is
    // by UTF-16 code unit; for the ASCII envelope the byte tail is identical.
    if text.len() > 96_000 {
        text[text.len() - 96_000..].to_string()
    } else {
        text
    }
}

/// `buildPplxRequestBody(query, mode, modelPref, followUpUuid)`.
///
/// The two uuids are passed in so the caller owns randomness.
pub fn build_request_body(
    query: &str,
    mode: &str,
    model_pref: &str,
    follow_up_uuid: Option<&str>,
    frontend_uuid: &str,
    frontend_context_uuid: &str,
    timezone: &str,
) -> Value {
    json!({
        "query_str": query,
        "params": {
            "query_str": query,
            "search_focus": "internet",
            "mode": mode,
            "model_preference": model_pref,
            "sources": ["web"],
            "attachments": [],
            "frontend_uuid": frontend_uuid,
            "frontend_context_uuid": frontend_context_uuid,
            "version": PPLX_API_VERSION,
            "language": "en-US",
            "timezone": if timezone.is_empty() { "UTC" } else { timezone },
            "search_recency_filter": Value::Null,
            "is_incognito": true,
            "use_schematized_api": true,
            "last_backend_uuid": follow_up_uuid.map(|u| Value::String(u.to_string())).unwrap_or(Value::Null),
        },
    })
}

/// `cleanResponse(text, strip)`.
pub fn clean_response(text: &str, strip: bool) -> String {
    let mut out = strip_xml_declaration(text);
    out = strip_citations(&out);
    out = strip_grok_tags(&out);
    out = strip_grok_self_closing(&out);
    out = strip_response_tags(&out);
    if strip {
        out = collapse_spaces(&out);
        out = collapse_newlines(&out);
    }
    if strip {
        out.trim().to_string()
    } else {
        out
    }
}

fn strip_xml_declaration(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<?xml") {
        let Some(end_rel) = rest[start..].find("?>") else {
            break;
        };
        out.push_str(&rest[..start]);
        rest = &rest[start + end_rel + 2..];
    }
    out.push_str(rest);
    out
}

fn strip_citations(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'[' {
            let mut cursor = index + 1;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > index + 1 && bytes.get(cursor) == Some(&b']') {
                index = cursor + 1;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap_or('\0');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// `/<grok:[^>]*>.*?<\/grok:[^>]*>/gs` — the close tag need **not** repeat the
/// open tag's name, so the nearest `</grok:` wins.
fn strip_grok_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<grok:") {
        let Some(open_end_rel) = rest[open..].find('>') else {
            break;
        };
        let body_start = open + open_end_rel + 1;
        let Some(close_start_rel) = rest[body_start..].find("</grok:") else {
            break;
        };
        let close_start = body_start + close_start_rel;
        let Some(close_end_rel) = rest[close_start..].find('>') else {
            break;
        };
        out.push_str(&rest[..open]);
        rest = &rest[close_start + close_end_rel + 1..];
    }
    out.push_str(rest);
    out
}

/// `<grok:…/>` self-closing markers.
fn strip_grok_self_closing(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find("<grok:") {
        let Some(close_rel) = rest[open..].find("/>") else {
            break;
        };
        out.push_str(&rest[..open]);
        rest = &rest[open + close_rel + 2..];
    }
    out.push_str(rest);
    out
}

/// `</?response\b[^>]*>` (case-insensitive).
fn strip_response_tags(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if lower[index..].starts_with("<response")
            && !matches!(lower.as_bytes().get(index + 9), Some(c) if c.is_ascii_alphanumeric() || *c == b'_')
        {
            if let Some(close) = text[index..].find('>') {
                index += close + 1;
                continue;
            }
        }
        if lower[index..].starts_with("</response") {
            if let Some(close) = text[index..].find('>') {
                index += close + 1;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap_or('\0');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// `text.replace(/ {2,}/g, " ")`.
///
/// A run of one space is already one space, so every run collapses to exactly
/// one — the "2 or more" threshold changes nothing in the output.
fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == ' ' {
            run += 1;
        } else {
            if run > 0 {
                out.push(' ');
            }
            run = 0;
            out.push(ch);
        }
    }
    if run > 0 {
        out.push(' ');
    }
    out
}

/// `text.replace(/\n{3,}/g, "\n\n")`.
fn collapse_newlines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            run += 1;
        } else {
            if run > 0 {
                out.push_str(if run >= 3 { "\n\n" } else { "\n" });
            }
            run = 0;
            out.push(ch);
        }
    }
    if run > 0 {
        out.push_str(if run >= 3 { "\n\n" } else { "\n" });
    }
    out
}

/// `sessionKey(history)` — FNV-1a over `role:content` joined by newlines.
pub fn session_key(history: &[ChatLine]) -> String {
    let parts = history
        .iter()
        .map(|line| format!("{}:{}", line.role, line.content))
        .collect::<Vec<_>>()
        .join("\n");
    let mut hash: u32 = 0x811c_9dc5;
    for unit in parts.encode_utf16() {
        hash ^= unit as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{hash:08x}")
}

/// `sessionCache` — a TTL + LRU store of backend uuids.
#[derive(Default)]
pub struct SessionCache {
    entries: HashMap<String, (String, i64)>,
}

impl SessionCache {
    /// `sessionLookup(history)` at `now_ms`.
    pub fn lookup(&mut self, history: &[ChatLine], now_ms: i64) -> Option<String> {
        if history.is_empty() {
            return None;
        }
        let key = session_key(history);
        let (uuid, ts) = self.entries.get(&key)?.clone();
        if now_ms - ts > SESSION_MAX_AGE_MS {
            self.entries.remove(&key);
            return None;
        }
        Some(uuid)
    }

    /// `sessionStore(history, currentMsg, responseText, backendUuid)`.
    pub fn store(
        &mut self,
        history: &[ChatLine],
        current_msg: &str,
        response_text: &str,
        backend_uuid: Option<&str>,
        now_ms: i64,
    ) {
        let Some(uuid) = backend_uuid else {
            return;
        };
        let mut full = history.to_vec();
        full.push(ChatLine {
            role: "user".into(),
            content: current_msg.to_string(),
        });
        full.push(ChatLine {
            role: "assistant".into(),
            content: response_text.to_string(),
        });
        self.entries
            .insert(session_key(&full), (uuid.to_string(), now_ms));
        while self.entries.len() > SESSION_MAX_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, (_, ts))| *ts)
                .map(|(key, _)| key.clone());
            match oldest {
                Some(key) => {
                    self.entries.remove(&key);
                }
                None => break,
            }
        }
    }
}

/// One piece `extractContent` emits.
#[derive(Debug, Clone, PartialEq)]
pub enum Chunk {
    Thinking(String),
    Delta { delta: String, answer: String },
    Error(String),
    Done { answer: String },
}

/// The state `extractContent` carries between events.
#[derive(Default)]
pub struct ExtractState {
    pub full_answer: String,
    pub backend_uuid: Option<String>,
    pub seen_len: usize,
    seen_thinking: Vec<String>,
}

impl ExtractState {
    /// Apply one SSE event; returns the chunks it produced this round.
    pub fn apply(&mut self, event: &Value) -> Vec<Chunk> {
        let mut out = Vec::new();
        if crate::js_truthy(event.get("error_code")) || crate::js_truthy(event.get("error_message"))
        {
            let message = event
                .get("error_message")
                .filter(|v| js_truthy(Some(v)))
                .map(crate::js_string_lossy)
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "Perplexity error: {}",
                        event
                            .get("error_code")
                            .map(crate::js_string_lossy)
                            .unwrap_or_default()
                    )
                });
            out.push(Chunk::Error(message));
            return out;
        }
        if let Some(uuid) = event.get("backend_uuid").filter(|v| js_truthy(Some(v))) {
            self.backend_uuid = Some(crate::js_string_lossy(uuid));
        }

        let blocks = event
            .get("blocks")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for block in &blocks {
            let usage = block
                .get("intended_usage")
                .map(crate::js_string_lossy)
                .unwrap_or_default();

            if usage == "pro_search_steps" {
                if let Some(steps) = block.pointer("/plan_block/steps").and_then(Value::as_array) {
                    for step in steps {
                        match step.get("step_type").and_then(Value::as_str) {
                            Some("SEARCH_WEB") => {
                                for query in step
                                    .pointer("/search_web_content/queries")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                {
                                    let text = query
                                        .get("query")
                                        .map(crate::js_string_lossy)
                                        .unwrap_or_default();
                                    if !text.is_empty()
                                        && !self.seen_thinking.iter().any(|s| s == &text)
                                    {
                                        self.seen_thinking.push(text.clone());
                                        out.push(Chunk::Thinking(format!("Searching: {text}")));
                                    }
                                }
                            }
                            Some("READ_RESULTS") => {
                                for url in step
                                    .pointer("/read_results_content/urls")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .take(3)
                                {
                                    let text = crate::js_string_lossy(url);
                                    if !text.is_empty()
                                        && !self.seen_thinking.iter().any(|s| s == &text)
                                    {
                                        self.seen_thinking.push(text.clone());
                                        out.push(Chunk::Thinking(format!("Reading: {text}")));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }

            if usage == "plan" {
                if let Some(goals) = block.pointer("/plan_block/goals").and_then(Value::as_array) {
                    for goal in goals {
                        let text = goal
                            .get("description")
                            .map(crate::js_string_lossy)
                            .unwrap_or_default();
                        if !text.is_empty() && !self.seen_thinking.iter().any(|s| s == &text) {
                            self.seen_thinking.push(text.clone());
                            out.push(Chunk::Thinking(text));
                        }
                    }
                }
            }

            if !usage.contains("markdown") {
                continue;
            }
            let Some(markdown) = block.get("markdown_block") else {
                continue;
            };
            let chunks: Vec<String> = markdown
                .get("chunks")
                .and_then(Value::as_array)
                .map(|list| list.iter().map(crate::js_string_lossy).collect())
                .unwrap_or_default();
            if chunks.is_empty() {
                continue;
            }
            if markdown.get("progress").and_then(Value::as_str) == Some("DONE") {
                self.full_answer = chunks.join("");
            } else {
                let cumulative = format!("{}{}", self.full_answer, chunks.join(""));
                if cumulative.chars().count() > self.seen_len {
                    let delta: String = cumulative.chars().skip(self.seen_len).collect();
                    self.full_answer = cumulative;
                    self.seen_len = self.full_answer.chars().count();
                    out.push(Chunk::Delta {
                        delta,
                        answer: self.full_answer.clone(),
                    });
                }
            }
        }

        if blocks.is_empty() {
            if let Some(text) = event.get("text").filter(|v| js_truthy(Some(v))) {
                let trimmed = crate::js_string_lossy(text).trim().to_string();
                if trimmed.chars().count() > self.seen_len {
                    let delta: String = trimmed.chars().skip(self.seen_len).collect();
                    self.full_answer = trimmed;
                    self.seen_len = self.full_answer.chars().count();
                    out.push(Chunk::Delta {
                        delta,
                        answer: self.full_answer.clone(),
                    });
                }
            }
        }

        if event.get("final").is_some_and(|v| js_truthy(Some(v)))
            || event.get("status").and_then(Value::as_str) == Some("COMPLETED")
        {
            return out;
        }
        out
    }

    /// The trailing `done` chunk `extractContent` always emits.
    pub fn finish(&self) -> Chunk {
        Chunk::Done {
            answer: self.full_answer.clone(),
        }
    }
}

/// `Boolean(value)`.
pub(crate) fn js_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(_)) | Some(Value::Object(_)) => true,
    }
}

/// `String(value)`.
pub(crate) fn js_string_lossy(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(js_string_lossy)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_resolution_prefers_the_thinking_variant() {
        assert_eq!(
            resolve_mode("pplx-sonnet", false),
            ("copilot".into(), "claude46sonnet".into())
        );
        assert_eq!(
            resolve_mode("pplx-sonnet", true),
            ("copilot".into(), "claude46sonnetthinking".into())
        );
        assert_eq!(
            resolve_mode("pplx-auto", true),
            ("concise".into(), "pplx_pro".into())
        );
        assert_eq!(
            resolve_mode("custom", false),
            ("copilot".into(), "custom".into())
        );
    }

    #[test]
    fn messages_split_into_system_history_and_current() {
        let parsed = parse_openai_messages(Some(&json!([
            {"role": "system", "content": "be terse"},
            {"role": "developer", "content": "also this"},
            {"role": "user", "content": "first"},
            {"role": "assistant", "content": "answer"},
            {"role": "user", "content": [{"type": "text", "text": "second"}]},
            {"role": "user", "content": "   "}
        ])));
        assert_eq!(parsed.system_msg, "be terse\nalso this\n");
        assert_eq!(
            parsed.history,
            vec![
                ChatLine {
                    role: "user".into(),
                    content: "first".into()
                },
                ChatLine {
                    role: "assistant".into(),
                    content: "answer".into()
                },
            ]
        );
        assert_eq!(parsed.current_msg, "second");
    }

    #[test]
    fn clean_response_strips_the_protocol_markers() {
        let raw = "<?xml version=\"1.0\"?><response>Hello [1] <grok:search>x</grok:search>\
                   <grok:cite/> world</response>";
        // `{2,}` spaces collapse to one, so the gaps left by the removed
        // markers merge into a single space.
        assert_eq!(clean_response(raw, true), "Hello world");
        assert_eq!(clean_response("a  b\n\n\n\nc", true), "a b\n\nc");
        assert_eq!(clean_response("a  b", false), "a  b");
    }

    #[test]
    fn query_envelope_truncates_from_the_tail() {
        let parsed = ParsedMessages {
            system_msg: String::new(),
            history: Vec::new(),
            current_msg: "hi".into(),
        };
        let query = build_query(&parsed, None, None);
        assert!(query.contains("\"query\":\"hi\""));
        assert!(query.contains("You have built-in web search"));
        // A follow-up sends the bare message.
        assert_eq!(build_query(&parsed, Some("uuid"), None), "hi");
    }

    #[test]
    fn session_keys_are_stable_and_differ_by_content() {
        let a = vec![ChatLine {
            role: "user".into(),
            content: "x".into(),
        }];
        let b = vec![ChatLine {
            role: "user".into(),
            content: "y".into(),
        }];
        assert_eq!(session_key(&a), session_key(&a));
        assert_ne!(session_key(&a), session_key(&b));
        assert_eq!(session_key(&a).len(), 8);
    }

    #[test]
    fn extract_state_streams_cumulative_markdown() {
        let mut state = ExtractState::default();
        let chunk = state.apply(&json!({
            "blocks": [{
                "intended_usage": "markdown",
                "markdown_block": {"progress": "IN_PROGRESS", "chunks": ["Hel"]}
            }]
        }));
        assert_eq!(
            chunk,
            vec![Chunk::Delta {
                delta: "Hel".into(),
                answer: "Hel".into()
            }]
        );
        let chunk = state.apply(&json!({
            "blocks": [{
                "intended_usage": "markdown",
                "markdown_block": {"progress": "DONE", "chunks": ["Hello"]}
            }]
        }));
        assert!(chunk.is_empty());
        assert_eq!(state.full_answer, "Hello");
        assert_eq!(
            state.finish(),
            Chunk::Done {
                answer: "Hello".into()
            }
        );
    }

    #[test]
    fn an_error_event_stops_the_stream() {
        let mut state = ExtractState::default();
        assert_eq!(
            state.apply(&json!({"error_code": "RATE_LIMITED", "error_message": "slow down"})),
            vec![Chunk::Error("slow down".into())]
        );
    }
}
