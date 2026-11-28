//! Port of the pure half of `open-sse/executors/deepseek-web.js` and its
//! companions.
//!
//! | JS | Rust |
//! |---|---|
//! | `lib/deepseek-pow-hash.js` `findDeepSeekPowNonce` | [`pow::find_nonce`] |
//! | `lib/deepseek-pow.js` `validateChallenge` | [`pow::validate_challenge`] |
//! | `executors/deepseek-web/stream-format.js` | [`clean_deepseek_token`], [`format_stream_content`], [`append_search_citations`], [`is_thinking_model`], [`is_search_model`] |
//! | `resolveModelOptions` | [`resolve_model_options`] |
//! | `extractUserToken` | [`extract_user_token`] |
//! | `messagesToPrompt` | [`messages_to_prompt`] |
//! | `parseDeepSeekErrorPayload` | [`parse_error_payload`] |
//! | the `transformSSE` / `collectSSEContent` state machine | [`StreamState::apply_line`] |
//! | `generateFakeCookie` | [`fake_cookie`] |
//!
//! **Not ported here:** the HTTP hops, the tool-call translator
//! (`translator/deepseekWebTools.js`) and the finish-once drain scheduler — the
//! executor module owns the first two's wiring and the drain is a timing
//! detail of the SSE writer, which the server implements with the response
//! stream it already has.
//!
//! # Fidelity notes
//!
//! - `formatStreamContent` removes `FINISHED` **anywhere** in a token, then a
//!   leading `SEARCH`/`WEB_SEARCH`/`SEARCHING` marker. The citation rewrite only
//!   applies to search models, and `search-silent` drops citations entirely.
//! - `messagesToPrompt` folds `tool` results into the transcript as
//!   `(name) text` and auto-applies a 20-turn window when more than one
//!   non-system turn exists and no explicit window was configured.
//! - The stream state machine keeps `currentPath` sticky: a fragment of type
//!   `THINK` switches it to reasoning and `ANSWER`/`RESPONSE` back to content.

pub mod pow;

use serde_json::{json, Value};

/// `isThinkingModel(model)`.
pub fn is_thinking_model(model: &str) -> bool {
    let lowered = model.to_lowercase();
    lowered.contains("think") || lowered.contains("r1") || lowered.contains("reason")
}

/// `isSearchModel(model)`.
pub fn is_search_model(model: &str) -> bool {
    let lowered = model.to_lowercase();
    lowered.contains("search") || lowered.contains("fold")
}

/// `cleanDeepSeekToken(text)`.
pub fn clean_deepseek_token(text: &str) -> String {
    let without_finished = text.replace("FINISHED", "");
    strip_leading_search_marker(&without_finished)
}

/// `text.replace(/^(SEARCH|WEB_SEARCH|SEARCHING)\s*/i, "")` — the alternatives
/// are tried in order, and the leading whitespace is part of the match.
fn strip_leading_search_marker(text: &str) -> String {
    for marker in ["SEARCH", "WEB_SEARCH", "SEARCHING"] {
        if text.len() >= marker.len() && text[..marker.len()].eq_ignore_ascii_case(marker) {
            let rest = &text[marker.len()..];
            let trimmed = rest.trim_start();
            return trimmed.to_string();
        }
    }
    text.to_string()
}

/// `formatStreamContent(raw, model)`.
pub fn format_stream_content(raw: &str, model: &str) -> String {
    let text = clean_deepseek_token(raw);
    if !is_search_model(model) {
        return text;
    }
    if model.to_lowercase().contains("search-silent") {
        return strip_citation_tags(&text, None);
    }
    strip_citation_tags(&text, Some("[$1]"))
}

/// `text.replace(/\[citation:(\d+)\]/g, replacement)`; `None` deletes.
fn strip_citation_tags(text: &str, replacement: Option<&str>) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"[citation:") {
            let mut cursor = index + "[citation:".len();
            let digits_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > digits_start && bytes.get(cursor) == Some(&b']') {
                if let Some(template) = replacement {
                    let number = &text[digits_start..cursor];
                    out.push_str(&template.replace("$1", number));
                }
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

/// `appendSearchCitations(searchResults, model)`.
pub fn append_search_citations(search_results: &[Value], model: &str) -> String {
    if search_results.is_empty() || model.to_lowercase().contains("search-silent") {
        return String::new();
    }
    let mut cited: Vec<(f64, String)> = search_results
        .iter()
        .filter_map(|result| {
            let index = result.get("cite_index").and_then(Value::as_f64)?;
            let title = js_string(result.get("title"));
            let url = js_string(result.get("url"));
            Some((index, format!("[{index}]: [{title}]({url})")))
        })
        .collect();
    cited.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    cited
        .into_iter()
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// `resolveModelOptions(model, body)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOptions {
    pub model_type: &'static str,
    pub thinking_enabled: bool,
    pub search_enabled: bool,
}

pub fn resolve_model_options(model: &str, body: &Value) -> ModelOptions {
    let lowered = model.to_lowercase();
    let model_type = if lowered.contains("pro") || lowered.contains("expert") {
        "expert"
    } else {
        "default"
    };
    let thinking_enabled = lowered.contains("r1")
        || lowered.contains("think")
        || lowered.contains("reason")
        || body.get("thinking_enabled").and_then(Value::as_bool) == Some(true)
        || body.get("thinking").and_then(Value::as_bool) == Some(true)
        || body
            .get("reasoning_effort")
            .is_some_and(|v| !v.is_null() && js_truthy(v));
    let search_enabled = lowered.contains("search")
        || body.get("search_enabled").and_then(Value::as_bool) == Some(true)
        || body.get("search").and_then(Value::as_bool) == Some(true)
        || body.get("web_search").and_then(Value::as_bool) == Some(true);
    ModelOptions {
        model_type,
        thinking_enabled,
        search_enabled,
    }
}

/// `extractUserToken(credentials)` — a JSON `{"value": "..."}` wrapper is
/// unwrapped, everything else is taken verbatim.
pub fn extract_user_token(credentials: &Value) -> Option<String> {
    let raw = credentials
        .get("apiKey")
        .and_then(Value::as_str)
        .or_else(|| credentials.get("accessToken").and_then(Value::as_str))?;
    if raw.is_empty() {
        return None;
    }
    if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
        if let Some(value) = parsed.get("value").and_then(Value::as_str) {
            return Some(value.to_string());
        }
    }
    Some(raw.to_string())
}

/// `extractMessageText(content)`.
fn extract_message_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::Array(items)) => items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
            .map(|item| js_string(item.get("text")))
            .collect::<Vec<_>>()
            .join("\n"),
        Some(value) => js_string(Some(value)),
        None => String::new(),
    }
}

/// `DEFAULT_AUTO_HISTORY_WINDOW`.
pub const DEFAULT_AUTO_HISTORY_WINDOW: usize = 20;

/// `messagesToPrompt(messages, historyWindow)`.
pub fn messages_to_prompt(messages: &[Value], history_window: usize) -> String {
    if messages.is_empty() {
        return String::new();
    }
    let mut system_parts: Vec<String> = Vec::new();
    let mut conversation: Vec<(String, String)> = Vec::new();
    let mut call_names: Vec<(String, String)> = Vec::new();
    let mut last_user_content = String::new();

    for message in messages {
        let text = extract_message_text(message.get("content"))
            .trim()
            .to_string();
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match role.as_str() {
            "system" => {
                if !text.is_empty() {
                    system_parts.push(text);
                }
            }
            "user" | "assistant" => {
                if !text.is_empty() {
                    conversation.push((role.clone(), text.clone()));
                }
                if role == "user" {
                    last_user_content = text;
                }
                for call in message
                    .get("tool_calls")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let Some(id) = call.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
                        continue;
                    };
                    call_names.push((id.to_string(), name.to_string()));
                }
            }
            "tool" if !text.is_empty() => {
                let name = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .and_then(|id| {
                        call_names
                            .iter()
                            .find(|(call_id, _)| call_id == id)
                            .map(|(_, name)| name.clone())
                    })
                    .or_else(|| {
                        message
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .unwrap_or_else(|| "tool".to_string());
                conversation.push(("tool".into(), format!("({name}) {text}")));
            }
            _ => {}
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !system_parts.is_empty() {
        parts.push(system_parts.join("\n\n"));
    }

    let effective_window = if history_window > 0 {
        history_window
    } else if conversation.len() > 1 {
        DEFAULT_AUTO_HISTORY_WINDOW
    } else {
        0
    };

    if effective_window > 0 && conversation.len() > 1 {
        let start = conversation.len().saturating_sub(effective_window);
        let transcript = conversation[start..]
            .iter()
            .map(|(role, text)| match role.as_str() {
                "assistant" => format!("Assistant: {text}"),
                "tool" => format!("Tool result {text}"),
                _ => format!("User: {text}"),
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        parts.push(transcript);
    } else if !last_user_content.is_empty() {
        parts.push(last_user_content);
    }

    strip_markdown_images(&parts.join("\n\n"))
}

/// `.replace(/!\[.*?\]\(.*?\)/g, "")` — non-greedy across a single line.
fn strip_markdown_images(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"![") {
            let Some(close_bracket) = text[index..].find("](") else {
                out.push('!');
                index += 1;
                continue;
            };
            let paren_start = index + close_bracket + 2;
            let Some(close_paren) = text[paren_start..].find(')') else {
                out.push('!');
                index += 1;
                continue;
            };
            // `.` does not match a newline without the `s` flag.
            if !text[index..paren_start + close_paren].contains('\n') {
                index = paren_start + close_paren + 1;
                continue;
            }
        }
        let ch = text[index..].chars().next().unwrap_or('\0');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// `parseDeepSeekErrorPayload(payload)`.
pub fn parse_error_payload(payload: &Value) -> Option<(i64, String)> {
    let code = payload.get("code").and_then(Value::as_i64)?;
    if code == 0 {
        return None;
    }
    let message = payload
        .get("msg")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            payload
                .pointer("/data/biz_msg")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("DeepSeek error {code}"));
    Some((code, message))
}

/// `generateFakeCookie()` — the fingerprint cookie the web client sends.
///
/// The uuid fields are randomness, so the caller supplies them.
pub fn fake_cookie(now_ms: i64, hex18: &str, uuid_a: &str, uuid_b: &str) -> String {
    format!(
        "intercom-HWWAFSESTIME={now_ms}; HWWAFSESID={hex18}; Hm_lvt_{uuid_a}={}; _frid={uuid_b}",
        now_ms / 1000
    )
}

/// Which bucket a fragment belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Thinking,
    Content,
}

/// One piece the SSE state machine emits.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamPiece {
    Thinking(String),
    Content(String),
}

/// `transformSSE` / `collectSSEContent`, minus the writer.
///
/// The caller feeds full `data:` lines; [`StreamState`] keeps `current_path`,
/// the collected answer and the search results, and reports whether DeepSeek
/// ever sent `response/status: FINISHED`.
#[derive(Debug, Default)]
pub struct StreamState {
    current_path: Option<Path>,
    pub content: String,
    pub reasoning_content: String,
    pub search_results: Vec<Value>,
    /// `sawFinished` — the source treats a body that closes without it as a
    /// dropped session, not a completion.
    pub saw_finished: bool,
    model: String,
}

impl StreamState {
    pub fn new(model: &str) -> Self {
        StreamState {
            model: model.to_string(),
            ..Default::default()
        }
    }

    /// Feed one `data:` payload (already stripped of the `data:` prefix).
    pub fn apply_payload(&mut self, payload: &str) -> Vec<StreamPiece> {
        let Ok(data) = serde_json::from_str::<Value>(payload) else {
            return Vec::new();
        };
        let p = data.get("p").and_then(Value::as_str).unwrap_or("");
        let o = data.get("o").and_then(Value::as_str).unwrap_or("");
        let v = data.get("v");

        let mut pieces = Vec::new();

        if p == "response/status" && v.and_then(Value::as_str) == Some("FINISHED") {
            self.saw_finished = true;
        }

        if let Some(response) = v.and_then(|v| v.get("response")) {
            match response.get("thinking_enabled").and_then(Value::as_bool) {
                Some(true) => self.current_path = Some(Path::Thinking),
                Some(false) => self.current_path = Some(Path::Content),
                None => {}
            }
            if let Some(fragments) = response.get("fragments").and_then(Value::as_array) {
                for fragment in fragments {
                    self.handle_fragment(fragment, false, &mut pieces);
                }
            }
        }

        if p == "response/fragments" {
            match v {
                Some(Value::Array(items)) => {
                    for fragment in items {
                        self.handle_fragment(fragment, true, &mut pieces);
                    }
                }
                Some(Value::Object(_)) => {
                    self.handle_fragment(v.unwrap(), true, &mut pieces);
                }
                _ => {}
            }
        }

        if p == "response" {
            if let Some(entries) = v.and_then(Value::as_array) {
                for entry in entries {
                    if entry.get("p").and_then(Value::as_str) == Some("response")
                        && entry
                            .pointer("/v/thinking_enabled")
                            .and_then(Value::as_bool)
                            == Some(true)
                    {
                        self.current_path = Some(Path::Thinking);
                    }
                }
            }
        }

        if p == "response/search_status" {
            return pieces;
        }

        if p == "response/search_results" {
            if let Some(entries) = v.and_then(Value::as_array) {
                if o != "BATCH" {
                    self.search_results = entries.clone();
                } else {
                    for op in entries {
                        let path = op.get("p").and_then(Value::as_str).unwrap_or("");
                        let Some(rest) = path.strip_suffix("/cite_index") else {
                            continue;
                        };
                        if rest.is_empty() || !rest.chars().all(|c| c.is_ascii_digit()) {
                            continue;
                        }
                        let Ok(index) = rest.parse::<usize>() else {
                            continue;
                        };
                        if let Some(slot) = self.search_results.get_mut(index) {
                            if !slot.is_object() {
                                *slot = json!({});
                            }
                            if let Some(object) = slot.as_object_mut() {
                                object.insert(
                                    "cite_index".into(),
                                    op.get("v").cloned().unwrap_or(Value::Null),
                                );
                            }
                        }
                    }
                }
            }
            return pieces;
        }

        if let Some(Value::String(text)) = v {
            self.append_by_path(text, &mut pieces);
        } else if p == "response" {
            if let Some(entries) = v.and_then(Value::as_array) {
                for entry in entries {
                    if let Some(items) = entry.get("v").and_then(Value::as_array) {
                        let joined: String = items
                            .iter()
                            .map(|item| js_string(item.get("content")))
                            .collect();
                        if !joined.is_empty() {
                            self.append_by_path(&joined, &mut pieces);
                        }
                    }
                }
            }
        }

        pieces
    }

    fn apply_fragment_type(&mut self, fragment: &Value) {
        match fragment
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_uppercase()
            .as_str()
        {
            "THINK" => self.current_path = Some(Path::Thinking),
            "ANSWER" | "RESPONSE" => self.current_path = Some(Path::Content),
            _ => {}
        }
    }

    fn handle_fragment(
        &mut self,
        fragment: &Value,
        set_path_from_type: bool,
        pieces: &mut Vec<StreamPiece>,
    ) {
        if set_path_from_type {
            self.apply_fragment_type(fragment);
        }
        let Some(content) = fragment.get("content").and_then(Value::as_str) else {
            return;
        };
        if content.is_empty() {
            return;
        }
        if !set_path_from_type {
            self.apply_fragment_type(fragment);
        }
        self.append_by_path(content, pieces);
    }

    fn append_by_path(&mut self, raw: &str, pieces: &mut Vec<StreamPiece>) {
        let text = format_stream_content(raw, &self.model);
        if text.is_empty() {
            return;
        }
        let path = match self.current_path {
            Some(path) => Some(path),
            None if is_thinking_model(&self.model) => Some(Path::Thinking),
            None if is_search_model(&self.model) => Some(Path::Content),
            None => None,
        };
        match path {
            Some(Path::Thinking) => {
                self.reasoning_content.push_str(&text);
                pieces.push(StreamPiece::Thinking(text));
            }
            _ => {
                self.content.push_str(&text);
                pieces.push(StreamPiece::Content(text));
            }
        }
    }

    /// The citations block `appendSearchCitations` appends to the final answer.
    pub fn citations(&self) -> String {
        append_search_citations(&self.search_results, &self.model)
    }
}

/// `String(value)`.
pub(crate) fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => js_number_core::js_number_to_string(n),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| js_string(Some(item)))
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `Boolean(value)`.
pub(crate) fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_cleaning_matches_the_source_order() {
        assert_eq!(clean_deepseek_token("hello"), "hello");
        assert_eq!(clean_deepseek_token("FINISHED"), "");
        assert_eq!(clean_deepseek_token("a FINISHED b"), "a  b");
        assert_eq!(clean_deepseek_token("SEARCH hello"), "hello");
        assert_eq!(clean_deepseek_token("web_search  hello"), "hello");
        // The `SEARCH` alternative wins over `SEARCHING` in the source regex,
        // so only the first six characters are stripped.
        assert_eq!(clean_deepseek_token("SEARCHING"), "ING");
        // Only a *leading* marker is removed.
        assert_eq!(clean_deepseek_token("say SEARCH hi"), "say SEARCH hi");
    }

    #[test]
    fn citations_only_apply_to_search_models() {
        assert_eq!(
            format_stream_content("see [citation:3] here", "deepseek-chat"),
            "see [citation:3] here"
        );
        assert_eq!(
            format_stream_content("see [citation:3] here", "deepseek-search"),
            "see [3] here"
        );
        assert_eq!(
            format_stream_content("see [citation:3] here", "deepseek-search-silent"),
            "see  here"
        );
    }

    #[test]
    fn citation_block_sorts_and_skips_uncited() {
        let results = vec![
            json!({"cite_index": 2, "title": "B", "url": "https://b"}),
            json!({"title": "no index", "url": "https://x"}),
            json!({"cite_index": 1, "title": "A", "url": "https://a"}),
        ];
        assert_eq!(
            append_search_citations(&results, "deepseek-search"),
            "[1]: [A](https://a)\n[2]: [B](https://b)"
        );
        assert_eq!(
            append_search_citations(&results, "deepseek-search-silent"),
            ""
        );
        assert_eq!(append_search_citations(&[], "deepseek-search"), "");
    }

    #[test]
    fn model_options_follow_the_source_predicates() {
        let opts = resolve_model_options("deepseek-reasoner-pro", &json!({}));
        assert_eq!(opts.model_type, "expert");
        assert!(opts.thinking_enabled);
        assert!(!opts.search_enabled);

        let opts = resolve_model_options("deepseek-chat", &json!({"search_enabled": true}));
        assert_eq!(opts.model_type, "default");
        assert!(!opts.thinking_enabled);
        assert!(opts.search_enabled);

        let opts = resolve_model_options("deepseek-chat", &json!({"reasoning_effort": "high"}));
        assert!(opts.thinking_enabled);
    }

    #[test]
    fn user_token_unwraps_the_json_value_wrapper() {
        assert_eq!(
            extract_user_token(&json!({"apiKey": "{\"value\":\"tok\"}"})),
            Some("tok".to_string())
        );
        assert_eq!(
            extract_user_token(&json!({"accessToken": "plain"})),
            Some("plain".to_string())
        );
        assert_eq!(extract_user_token(&json!({"apiKey": ""})), None);
        assert_eq!(extract_user_token(&json!({})), None);
    }

    #[test]
    fn single_turn_prompt_keeps_system_and_last_user() {
        let messages = vec![
            json!({"role": "system", "content": "be terse"}),
            json!({"role": "user", "content": "first"}),
            json!({"role": "assistant", "content": "ok"}),
            json!({"role": "user", "content": "second"}),
        ];
        // Two non-system turns → the auto window replays them as a transcript.
        assert_eq!(
            messages_to_prompt(&messages, 0),
            "be terse\n\nUser: first\n\nAssistant: ok\n\nUser: second"
        );
        // A single turn sends just the message.
        assert_eq!(messages_to_prompt(&messages[..2], 0), "be terse\n\nfirst");
    }

    #[test]
    fn tool_results_fold_into_the_transcript_by_name() {
        let messages = vec![
            json!({"role": "user", "content": "run it"}),
            json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "call-1", "function": {"name": "shell"}}
            ]}),
            json!({"role": "tool", "tool_call_id": "call-1", "content": "ok"}),
        ];
        assert_eq!(
            messages_to_prompt(&messages, 0),
            "User: run it\n\nTool result (shell) ok"
        );
    }

    #[test]
    fn markdown_images_are_stripped() {
        assert_eq!(
            messages_to_prompt(&[json!({"role": "user", "content": "a ![x](y) b"})], 0),
            "a  b"
        );
    }

    #[test]
    fn error_payloads_map_codes_to_messages() {
        assert_eq!(parse_error_payload(&json!({"code": 0})), None);
        assert_eq!(parse_error_payload(&json!({})), None);
        assert_eq!(
            parse_error_payload(&json!({"code": 40003, "msg": "expired"})),
            Some((40003, "expired".to_string()))
        );
        assert_eq!(
            parse_error_payload(&json!({"code": 40002, "data": {"biz_msg": "slow"}})),
            Some((40002, "slow".to_string()))
        );
        assert_eq!(
            parse_error_payload(&json!({"code": 500})),
            Some((500, "DeepSeek error 500".to_string()))
        );
    }

    #[test]
    fn stream_state_routes_think_and_answer_fragments() {
        let mut state = StreamState::new("deepseek-reasoner");
        state.apply_payload(r#"{"p":"response/fragments","v":[{"type":"THINK","content":"hm"}]}"#);
        state
            .apply_payload(r#"{"p":"response/fragments","v":[{"type":"ANSWER","content":"yes"}]}"#);
        state.apply_payload(r#"{"p":"response/status","v":"FINISHED"}"#);
        assert_eq!(state.reasoning_content, "hm");
        assert_eq!(state.content, "yes");
        assert!(state.saw_finished);
    }

    #[test]
    fn batch_cite_index_patches_the_results() {
        let mut state = StreamState::new("deepseek-search");
        state.apply_payload(r#"{"p":"response/search_results","v":[{"title":"A","url":"u"}]}"#);
        state.apply_payload(
            r#"{"p":"response/search_results","o":"BATCH","v":[{"p":"0/cite_index","v":1}]}"#,
        );
        assert_eq!(state.search_results[0]["cite_index"], json!(1));
        assert_eq!(state.citations(), "[1]: [A](u)");
    }
}
