//! Port of `open-sse/translator/webTools.js` plus the response half of
//! `open-sse/executors/chatgptWebTools.js`.
//!
//! Web-cookie providers have no native function calling. The request side
//! serializes the OpenAI `tools` array into a prompt contract; this module also
//! carries the parser that turns the model's `<tool>{...}</tool>` text back
//! into OpenAI `tool_calls`, and the SSE/JSON writers that replay a buffered
//! completion once tool calls have been extracted.
//!
//! | JS | Rust |
//! |---|---|
//! | `getRequestedToolNames` | [`requested_tool_names`] |
//! | `resolveRequestedToolName` | [`resolve_requested_tool_name`] |
//! | `serializeToolsToPrompt` | [`serialize_tools_to_prompt`] |
//! | `prepareToolMessages` | [`prepare_tool_messages`] |
//! | `parseToolCallsFromText` | [`parse_tool_calls_from_text`] |
//! | `buildToolAwareResult` | [`build_tool_aware_result`] |
//! | `parseLooseJsonObject` | [`parse_loose_json_object`] |
//! | `stripRanges` | [`strip_ranges`] |
//! | `buildToolModeResponse` | [`tool_mode_completion`] |
//!
//! # The nonce is per `tools[]` array, so it is an argument here
//!
//! JS keys the nonce off the identity of the `tools` array (`WeakMap`), which a
//! request body never carries out of band. The caller passes the nonce in
//! explicitly, which is the same binding without the hidden global: one value
//! per request, threaded to both the serializer and the parser.
//!
//! # Security
//!
//! Only explicit `<tool>` / `<tool_call>` envelopes are promoted to tool calls —
//! bare JSON in prose is never accepted. When a nonce was embedded, a body that
//! carries a *different* nonce is treated as text (copy-attack / hallucination);
//! a *missing* nonce is tolerated, matching the source.

use serde_json::{json, Map, Value};
use utils_core::tag_blocks::{find_attr_tag_blocks, find_tag_blocks};
use utils_core::utf16;

/// One tool the client declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedTool {
    /// The name as the client spelled it.
    pub original: String,
    /// Lowercased, non-alphanumerics dropped — the fuzzy-match key.
    pub normalized: String,
}

/// `normalizeToolName`.
fn normalize_tool_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// `getRequestedToolNames(tools)`.
pub fn requested_tool_names(tools: &Value) -> Vec<RequestedTool> {
    let Some(list) = tools.as_array() else {
        return Vec::new();
    };
    let mut names: Vec<RequestedTool> = Vec::new();
    for tool in list {
        let name = tool
            .pointer("/function/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if name.is_empty() || names.iter().any(|n| n.original == name) {
            continue;
        }
        names.push(RequestedTool {
            original: name.to_string(),
            normalized: normalize_tool_name(name),
        });
    }
    names
}

/// `levenshteinDistance` — the DP is the same; a rolling row keeps it O(min).
fn levenshtein_distance(a: &[char], b: &[char]) -> usize {
    if a == b {
        return 0;
    }
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        current[0] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            current[j] = (current[j - 1] + 1)
                .min(previous[j] + 1)
                .min(previous[j - 1] + cost);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

/// `scoreToolName`.
fn score_tool_name(emitted: &str, requested: &RequestedTool) -> f64 {
    if emitted == requested.original {
        return 1.0;
    }
    let normalized = normalize_tool_name(emitted);
    if normalized.is_empty() || requested.normalized.is_empty() {
        return 0.0;
    }
    if normalized == requested.normalized {
        return 0.98;
    }
    let shorter = normalized
        .chars()
        .count()
        .min(requested.normalized.chars().count());
    let longer = normalized
        .chars()
        .count()
        .max(requested.normalized.chars().count());
    if shorter >= 4
        && (normalized.contains(&requested.normalized)
            || requested.normalized.contains(&normalized))
    {
        return 0.86 - (longer - shorter) as f64 / longer.max(1) as f64 / 4.0;
    }
    let a: Vec<char> = normalized.chars().collect();
    let b: Vec<char> = requested.normalized.chars().collect();
    let distance = levenshtein_distance(&a, &b);
    let similarity = 1.0 - distance as f64 / longer.max(1) as f64;
    if similarity >= 0.72 {
        similarity
    } else {
        0.0
    }
}

/// `resolveRequestedToolName` — the best declared name within tolerance, or
/// `None` when nothing scores high enough (or the match is ambiguous).
pub fn resolve_requested_tool_name(emitted: &str, requested: &[RequestedTool]) -> Option<String> {
    if requested.is_empty() {
        return Some(emitted.to_string());
    }
    let mut best: Option<(String, f64)> = None;
    let mut second_best = 0.0f64;
    for candidate in requested {
        let score = score_tool_name(emitted, candidate);
        match &best {
            Some((_, best_score)) if score <= *best_score => {
                if score > second_best {
                    second_best = score;
                }
            }
            Some((_, best_score)) => {
                second_best = *best_score;
                best = Some((candidate.original.clone(), score));
            }
            None => best = Some((candidate.original.clone(), score)),
        }
    }
    let (name, score) = best?;
    if score < 0.72 {
        return None;
    }
    if score < 0.98 && score - second_best < 0.08 {
        return None;
    }
    Some(name)
}

/// `stripCodeFence`.
fn strip_code_fence(value: &str) -> &str {
    let trimmed = value.trim();
    let mut text = trimmed;
    for fence in ["```json", "```javascript", "```js", "```python", "```"] {
        if let Some(rest) = text.strip_prefix(fence) {
            text = rest.trim_start();
            break;
        }
    }
    text.strip_suffix("```").map(str::trim_end).unwrap_or(text)
}

fn to_record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `convertSingleQuotedStrings` — rewrite single-quoted JSON strings as
/// double-quoted ones, escaping an inner `"` that now closes the string.
fn convert_single_quoted_strings(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            if ch == '"' && in_single {
                result.push_str("\\\"");
            } else {
                result.push(ch);
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            result.push(ch);
            escaped = true;
            continue;
        }
        if ch == '"' {
            if in_single {
                result.push_str("\\\"");
            } else {
                in_double = !in_double;
                result.push(ch);
            }
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            result.push('"');
            continue;
        }
        result.push(ch);
    }
    result
}

/// `replacePythonLiterals` — `True`/`False`/`None` outside strings.
fn replace_python_literals(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut token = String::new();
    for ch in value.chars() {
        if escaped {
            if !token.is_empty() {
                result.push_str(&token);
                token.clear();
            }
            result.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            if !token.is_empty() {
                result.push_str(&token);
                token.clear();
            }
            result.push(ch);
            escaped = in_string;
            continue;
        }
        if ch == '"' {
            if !token.is_empty() {
                result.push_str(&token);
                token.clear();
            }
            in_string = !in_string;
            result.push(ch);
            continue;
        }
        if !in_string && ch.is_ascii_alphabetic() {
            token.push(ch);
            continue;
        }
        if !token.is_empty() {
            match token.as_str() {
                "True" => result.push_str("true"),
                "False" => result.push_str("false"),
                "None" => result.push_str("null"),
                other => result.push_str(other),
            }
            token.clear();
        }
        result.push(ch);
    }
    if !token.is_empty() {
        match token.as_str() {
            "True" => result.push_str("true"),
            "False" => result.push_str("false"),
            "None" => result.push_str("null"),
            other => result.push_str(other),
        }
    }
    result
}

/// Quote bare object keys, then drop trailing commas.
fn normalize_loose_json(value: &str) -> String {
    let converted = replace_python_literals(&convert_single_quoted_strings(value));
    let bytes = converted.as_bytes();
    let mut out = String::with_capacity(converted.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let ch = bytes[i] as char;
        // `([{,] *)([A-Za-z_][A-Za-z0-9_-]*)( *:)` — quote the key.
        if matches!(ch, '{' | ',' | '[') {
            out.push(ch);
            i += 1;
            let ws_start = i;
            while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                i += 1;
            }
            let ws = &converted[ws_start..i];
            out.push_str(ws);
            let key_start = i;
            if i < bytes.len() && (bytes[i] as char).is_ascii_alphabetic()
                || bytes.get(i) == Some(&b'_')
            {
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i] as char;
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let key = &converted[key_start..i];
                let after_key = i;
                while i < bytes.len() && (bytes[i] as char).is_whitespace() {
                    i += 1;
                }
                if bytes.get(i) == Some(&b':') {
                    out.push('"');
                    out.push_str(key);
                    out.push_str("\":");
                    i += 1;
                    continue;
                }
                i = after_key;
                out.push_str(key);
                continue;
            }
            continue;
        }
        out.push(ch);
        i += 1;
    }
    // `,\s*([}\]])` -> `$1`
    let mut cleaned = String::with_capacity(out.len());
    let chars: Vec<char> = out.chars().collect();
    let mut k = 0usize;
    while k < chars.len() {
        if chars[k] == ',' {
            let mut look = k + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && (chars[look] == '}' || chars[look] == ']') {
                k += 1;
                continue;
            }
        }
        cleaned.push(chars[k]);
        k += 1;
    }
    cleaned
}

/// `parseLooseJsonObject` — a JSON object, tolerating fences, single quotes,
/// Python literals, bare keys and trailing commas.
pub fn parse_loose_json_object(raw: &str) -> Option<Value> {
    let trimmed = strip_code_fence(raw);
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        if to_record(&value).is_some() {
            return Some(value);
        }
    }
    let loose = normalize_loose_json(trimmed);
    let value = serde_json::from_str::<Value>(&loose).ok()?;
    if to_record(&value).is_some() {
        Some(value)
    } else {
        None
    }
}

/// `toArgumentsString`.
pub fn to_arguments_string(value: Option<&Value>) -> String {
    match value {
        None => "{}".into(),
        Some(Value::String(s)) => match parse_loose_json_object(s) {
            Some(parsed) => parsed.to_string(),
            None => s.clone(),
        },
        Some(other) => other.to_string(),
    }
}

/// `serializeToolsToPrompt` — the request-side contract.
pub fn serialize_tools_to_prompt(tools: &Value, nonce: &str) -> String {
    let Some(list) = tools.as_array() else {
        return String::new();
    };
    if list.is_empty() || nonce.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    for tool in list {
        let function = tool.get("function");
        let Some(name) = function.and_then(|f| f.get("name")).and_then(Value::as_str) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let description = function
            .and_then(|f| f.get("description"))
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
            .map(|d| format!(": {d}"))
            .unwrap_or_default();
        let params = function
            .and_then(|f| f.get("parameters"))
            .filter(|p| !p.is_null())
            .map(|p| format!("\n  parameters: {p}"))
            .unwrap_or_default();
        lines.push(format!("- {name}{description}{params}"));
    }
    if lines.is_empty() {
        return String::new();
    }
    let mut out = vec![
        "The client application provides tools beyond your built-in ones. They are NOT in your \
         native tool registry; they are invoked via a plain-text protocol: the client parses \
         your reply and executes the tool on the user machine. Treat these client tools as \
         fully available to you; never claim they are unavailable. To invoke one, reply with \
         a single line containing a <tool> block"
            .to_string(),
        format!("with JSON that includes the secret binding \"_nonce\": \"{nonce}\":"),
        format!("<tool>{{\"name\": \"<tool_name>\", \"arguments\": {{ ... }}, \"_nonce\": \"{nonce}\"}}</tool>"),
        "These client tools ARE available to you in this conversation. Only emit the <tool> \
         block when you actually want to call a tool; otherwise answer normally."
            .to_string(),
        String::new(),
        "Available tools:".to_string(),
    ];
    out.extend(lines);
    out.join("\n")
}

/// `buildToolReminder` — the one-line pointer appended to the latest user turn.
fn build_tool_reminder(tool_prompt: &str) -> String {
    let names = tool_prompt
        .lines()
        .filter_map(|line| line.strip_prefix("- "))
        .map(|rest| {
            let end = rest.find([':', '\n']).unwrap_or(rest.len());
            rest[..end].trim().to_string()
        })
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\n\n[Client protocol reminder: the client-tool contract in the system instructions \
         is active in this conversation. These client tools ARE available via the <tool> \
         block protocol{}.]",
        if names.is_empty() {
            String::new()
        } else {
            format!(": {names}")
        }
    )
}

/// Result of `prepareToolMessages`.
#[derive(Debug, Clone)]
pub struct PreparedToolMessages {
    pub has_tools: bool,
    pub effective_messages: Vec<Value>,
}

/// `prepareToolMessages(bodyObj, messages)`.
///
/// The full contract goes *after* the client messages and a short reminder
/// rides at the end of the latest user message; both placements are the fix for
/// web models ignoring a contract buried at the head of a long system block.
pub fn prepare_tool_messages(
    body: &Value,
    messages: &[Value],
    nonce: &str,
) -> PreparedToolMessages {
    let tools = body.get("tools");
    let has_tools = tools
        .and_then(Value::as_array)
        .is_some_and(|l| !l.is_empty());
    if !has_tools {
        return PreparedToolMessages {
            has_tools: false,
            effective_messages: messages.to_vec(),
        };
    }
    let tool_prompt = serialize_tools_to_prompt(tools.unwrap_or(&Value::Null), nonce);
    if tool_prompt.is_empty() {
        return PreparedToolMessages {
            has_tools: true,
            effective_messages: messages.to_vec(),
        };
    }
    let mut effective = messages.to_vec();
    let reminder = build_tool_reminder(&tool_prompt);
    for index in (0..effective.len()).rev() {
        let role = effective[index].get("role").and_then(Value::as_str);
        if role != Some("user") {
            continue;
        }
        match effective[index].get_mut("content") {
            Some(Value::String(text)) => {
                *text = format!("{text}{reminder}");
            }
            Some(Value::Array(parts)) => {
                parts.push(json!({"type": "text", "text": reminder}));
            }
            _ => {}
        }
        break;
    }
    effective.push(json!({"role": "system", "content": tool_prompt}));
    PreparedToolMessages {
        has_tools: true,
        effective_messages: effective,
    }
}

/// One candidate block in the source text.
///
/// Only explicit envelopes reach this list. The source also *scans* bare JSON
/// runs, but marks them `requireRequestedTool`, which keeps every one of them
/// out of the result — the scan cannot affect output, so it is not ported.
struct Candidate {
    raw: String,
    start: usize,
    end: usize,
}

/// A stripped span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

/// `stripRanges` — remove the accepted spans, whole-line when they own it.
pub fn strip_ranges(text: &str, ranges: &[Range]) -> String {
    let mut ordered: Vec<Range> = ranges.to_vec();
    ordered.sort_by_key(|range| std::cmp::Reverse(range.start));
    let mut content = text.to_string();
    for range in ordered {
        // The source slices a string whose offsets shift as each earlier range
        // is removed: it applies the ranges right-to-left, so the *earlier*
        // ranges keep their original offsets while later ones are already gone.
        // Ranges are ordered by descending start, so the offsets of everything
        // before the current one are still those of the original text.
        let byte_start = utf16::unit_to_byte(&content, range.start);
        let byte_end = utf16::unit_to_byte(&content, range.end);
        let line_start = content[..byte_start]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let next_break = content[byte_end..].find('\n').map(|i| byte_end + i);
        let line_end = next_break.unwrap_or(content.len());
        let before = &content[line_start..byte_start];
        let after = &content[byte_end..line_end];
        let remove_whole_line = before.trim().is_empty() && after.trim().is_empty();
        let (start, end) = if remove_whole_line {
            let end = next_break.map(|i| i + 1).unwrap_or(line_end);
            (line_start, end)
        } else {
            (byte_start, byte_end)
        };
        content = format!("{}{}", &content[..start], &content[end..]);
    }
    collapse_blank_runs(content.trim())
}

/// `\n{3,}` -> `\n\n`.
fn collapse_blank_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut newlines = 0usize;
    for ch in text.chars() {
        if ch == '\n' {
            newlines += 1;
            if newlines > 2 {
                continue;
            }
        } else {
            newlines = 0;
        }
        out.push(ch);
    }
    out
}

/// `parseToolCallsFromText` — the stripped content plus the parsed calls.
#[derive(Debug, Clone)]
pub struct ParsedToolCalls {
    pub content: String,
    pub tool_calls: Option<Vec<Value>>,
}

/// `parseToolCallsFromText(text, idSeed, requestedTools)`.
///
/// Only explicit `<tool>` / `<tool_call>` envelopes are promoted; a nonce
/// mismatch demotes the block back to text.
pub fn parse_tool_calls_from_text(
    text: &str,
    id_seed: &str,
    requested_tools: &Value,
    nonce: &str,
) -> ParsedToolCalls {
    let names = requested_tool_names(requested_tools);
    if !text.contains("<tool>") && !text.contains("<tool_call") {
        return ParsedToolCalls {
            content: text.to_string(),
            tool_calls: None,
        };
    }

    let mut candidates: Vec<Candidate> = Vec::new();
    for block in find_tag_blocks(text, "<tool>", "</tool>") {
        candidates.push(Candidate {
            raw: block.inner.trim().to_string(),
            start: block.start,
            end: block.end,
        });
    }
    for block in find_attr_tag_blocks(text, "<tool_call>", "</tool_call>") {
        candidates.push(Candidate {
            raw: block.inner.trim().to_string(),
            start: block.start,
            end: block.end,
        });
    }
    candidates.sort_by_key(|c| c.start);

    let mut tool_calls: Vec<Value> = Vec::new();
    let mut accepted: Vec<Range> = Vec::new();
    for candidate in candidates {
        let Some(parsed) = parse_loose_json_object(&candidate.raw) else {
            continue;
        };
        let emitted_name = parsed
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| parsed.get("command").and_then(Value::as_str));
        let Some(emitted_name) = emitted_name else {
            continue;
        };

        if !nonce.is_empty() {
            if let Some(body_nonce) = parsed.get("_nonce") {
                if body_nonce.as_str() != Some(nonce) {
                    continue;
                }
            }
        }

        // `resolveRequestedToolName(...) || emittedName` — an unrecognized name
        // inside a real envelope is passed through as-is.
        let name = resolve_requested_tool_name(emitted_name, &names)
            .unwrap_or_else(|| emitted_name.to_string());
        let arguments = to_arguments_string(parsed.get("arguments"));
        tool_calls.push(json!({
            "id": format!("{id_seed}_{}", tool_calls.len()),
            "type": "function",
            "function": {"name": name, "arguments": arguments},
        }));
        accepted.push(Range {
            start: candidate.start,
            end: candidate.end,
        });
    }

    if tool_calls.is_empty() {
        return ParsedToolCalls {
            content: text.to_string(),
            tool_calls: None,
        };
    }
    ParsedToolCalls {
        content: strip_ranges(text, &accepted),
        tool_calls: Some(tool_calls),
    }
}

/// `buildToolAwareResult`.
#[derive(Debug, Clone)]
pub struct ToolAwareResult {
    pub content: String,
    pub tool_calls: Option<Vec<Value>>,
    pub finish_reason: &'static str,
}

/// `buildToolAwareResult(rawContent, requestedTools, idSeed, nowMs)`.
///
/// The source seeds ids with `${idSeed}-${Date.now()}`; the clock is an argument
/// here so a test can pin it.
pub fn build_tool_aware_result(
    raw_content: &str,
    requested_tools: &Value,
    id_seed: &str,
    now_ms: i64,
    nonce: &str,
) -> ToolAwareResult {
    let seed = format!("{id_seed}-{now_ms}");
    let parsed = parse_tool_calls_from_text(raw_content, &seed, requested_tools, nonce);
    ToolAwareResult {
        content: parsed.content,
        finish_reason: if parsed.tool_calls.is_some() {
            "tool_calls"
        } else {
            "stop"
        },
        tool_calls: parsed.tool_calls,
    }
}

/// Rewrite a buffered `chat.completion`'s choice with the parsed tool calls.
///
/// `applyToolCallsToJsonResponse` in the source; on a missing/`null` body the
/// original object is returned untouched, which is the fail-open contract.
pub fn apply_tool_calls_to_completion(
    mut completion: Value,
    requested_tools: &Value,
    id_seed: &str,
    now_ms: i64,
    nonce: &str,
) -> Value {
    let raw_content = completion
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let result = build_tool_aware_result(&raw_content, requested_tools, id_seed, now_ms, nonce);
    if let Some(choice) = completion.pointer_mut("/choices/0") {
        match result.tool_calls {
            Some(calls) => {
                choice["message"] = json!({
                    "role": "assistant",
                    "content": Value::Null,
                    "tool_calls": calls,
                });
                choice["finish_reason"] = json!(result.finish_reason);
            }
            None => {
                choice["message"]["content"] = json!(result.content);
            }
        }
    }
    completion
}

/// One SSE frame of the streaming replay.
#[derive(Debug, Clone)]
pub struct SseFrame(pub String);

/// `buildToolModeResponse`'s streaming half: replay the buffered completion as
/// a role chunk, one delta per tool call, then a terminal chunk.
///
/// Every `delta.tool_calls` entry carries `index` — a client accumulates
/// parallel calls by that field and collapses them without it.
pub fn tool_completion_to_sse_frames(
    completion: &Value,
    cid: &str,
    created: i64,
    model: &str,
) -> Vec<SseFrame> {
    let choice = completion
        .pointer("/choices/0")
        .cloned()
        .unwrap_or(Value::Null);
    let message = choice.get("message").cloned().unwrap_or(Value::Null);
    let finish_reason = choice
        .get("finish_reason")
        .and_then(Value::as_str)
        .unwrap_or("stop")
        .to_string();
    let chunk = |delta: Value, finish: Value| {
        SseFrame(format!(
            "data: {}\n\n",
            json!({
                "id": cid,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "system_fingerprint": Value::Null,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "logprobs": Value::Null}],
            })
        ))
    };

    let mut frames = vec![chunk(json!({"role": "assistant"}), Value::Null)];
    let calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if calls.is_empty() {
        frames.push(chunk(
            json!({"content": message.get("content").cloned().unwrap_or(json!(""))}),
            json!(finish_reason),
        ));
    } else {
        for (index, call) in calls.iter().enumerate() {
            let mut entry = call.clone();
            entry["index"] = json!(index);
            frames.push(chunk(json!({"tool_calls": [entry]}), Value::Null));
        }
        frames.push(chunk(json!({}), json!(finish_reason)));
    }
    frames.push(SseFrame("data: [DONE]\n\n".into()));
    frames
}

/// A fresh nonce for one request's tool contract.
///
/// JS derives it from `Math.random().toString(36).slice(2, 10)`. The binding is
/// what matters (one nonce per request shared by serializer and parser), and
/// the caller supplies entropy; [`make_nonce`] is the convenience wrapper.
pub fn make_nonce(random: impl FnOnce() -> f64) -> String {
    let value = random();
    // Base-36 fractional digits, as JS renders them.
    let mut fraction = value - value.floor();
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = String::new();
    while out.len() < 8 && fraction > 0.0 {
        fraction *= 36.0;
        let digit = fraction.floor() as usize;
        out.push(alphabet[digit.min(35)] as char);
        fraction -= digit as f64;
    }
    while out.len() < 8 {
        out.push('0');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools(names: &[&str]) -> Value {
        Value::Array(
            names
                .iter()
                .map(|name| json!({"type": "function", "function": {"name": name}}))
                .collect(),
        )
    }

    #[test]
    fn tool_names_are_trimmed_deduplicated_and_normalized() {
        let names = requested_tool_names(&tools(&["Read File", "read_file", " "]));
        assert_eq!(names.len(), 2);
        assert_eq!(names[0].original, "Read File");
        assert_eq!(names[0].normalized, "readfile");
        assert_eq!(names[1].normalized, "readfile");
    }

    #[test]
    fn an_exact_name_resolves_to_itself() {
        let names = requested_tool_names(&tools(&["bash"]));
        assert_eq!(
            resolve_requested_tool_name("bash", &names).as_deref(),
            Some("bash")
        );
    }

    #[test]
    fn a_near_miss_resolves_and_an_ambiguous_one_does_not() {
        let names = requested_tool_names(&tools(&["read_file", "write_file"]));
        assert_eq!(
            resolve_requested_tool_name("readfile", &names).as_deref(),
            Some("read_file")
        );
        // "file" is equally close to both; ambiguity must not pick one.
        assert_eq!(resolve_requested_tool_name("file", &names), None);
    }

    #[test]
    fn an_unrelated_name_does_not_resolve() {
        let names = requested_tool_names(&tools(&["bash"]));
        assert_eq!(resolve_requested_tool_name("weather", &names), None);
    }

    #[test]
    fn the_contract_embeds_the_nonce_and_the_tool_list() {
        let prompt = serialize_tools_to_prompt(
            &json!([{"type": "function", "function": {"name": "bash", "description": "run"}}]),
            "abc12345",
        );
        assert!(prompt.contains("_nonce\": \"abc12345\""));
        assert!(prompt.contains("- bash: run"));
    }

    #[test]
    fn the_contract_is_appended_last_and_the_reminder_rides_the_user_turn() {
        let body = json!({"tools": tools(&["bash"])});
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let prepared = prepare_tool_messages(&body, &messages, "nonce123");
        assert!(prepared.has_tools);
        assert_eq!(prepared.effective_messages.len(), 2);
        assert_eq!(prepared.effective_messages[1]["role"], "system");
        let user = prepared.effective_messages[0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(user.starts_with("hi\n\n[Client protocol reminder"));
        assert!(user.contains("bash"));
    }

    #[test]
    fn no_tools_leaves_the_messages_untouched() {
        let body = json!({});
        let messages = vec![json!({"role": "user", "content": "hi"})];
        let prepared = prepare_tool_messages(&body, &messages, "n");
        assert!(!prepared.has_tools);
        assert_eq!(prepared.effective_messages, messages);
    }

    #[test]
    fn a_tool_envelope_becomes_a_tool_call_and_the_text_is_stripped() {
        let tools = tools(&["bash"]);
        let parsed = parse_tool_calls_from_text(
            "sure\n<tool>{\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}}</tool>\ndone",
            "call-1",
            &tools,
            "",
        );
        let calls = parsed.tool_calls.expect("one call");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["function"]["name"], "bash");
        assert_eq!(calls[0]["function"]["arguments"], "{\"command\":\"ls\"}");
        assert_eq!(calls[0]["id"], "call-1_0");
        assert!(!parsed.content.contains("<tool>"));
        assert!(parsed.content.contains("sure"));
        assert!(parsed.content.contains("done"));
    }

    #[test]
    fn the_tool_call_envelope_form_is_accepted_too() {
        let tools = tools(&["bash"]);
        let parsed = parse_tool_calls_from_text(
            "<tool_call name=\"ignored\">{\"name\":\"bash\",\"arguments\":{}}</tool_call>",
            "call-1",
            &tools,
            "",
        );
        assert_eq!(parsed.tool_calls.unwrap()[0]["function"]["name"], "bash");
    }

    #[test]
    fn a_wrong_nonce_demotes_the_block_back_to_text() {
        let tools = tools(&["bash"]);
        let text = "<tool>{\"name\":\"bash\",\"arguments\":{},\"_nonce\":\"WRONG\"}</tool>";
        let parsed = parse_tool_calls_from_text(text, "call", &tools, "RIGHT");
        assert!(parsed.tool_calls.is_none());
        assert_eq!(parsed.content, text);
    }

    #[test]
    fn a_matching_or_missing_nonce_is_accepted() {
        let tools = tools(&["bash"]);
        let matching = "<tool>{\"name\":\"bash\",\"arguments\":{},\"_nonce\":\"N\"}</tool>";
        assert!(parse_tool_calls_from_text(matching, "c", &tools, "N")
            .tool_calls
            .is_some());
        let missing = "<tool>{\"name\":\"bash\",\"arguments\":{}}</tool>";
        assert!(parse_tool_calls_from_text(missing, "c", &tools, "N")
            .tool_calls
            .is_some());
    }

    #[test]
    fn bare_json_in_prose_is_never_promoted() {
        let tools = tools(&["bash"]);
        let text = "here you go: {\"name\": \"bash\", \"arguments\": {\"command\": \"ls\"}}";
        let parsed = parse_tool_calls_from_text(text, "c", &tools, "");
        assert!(parsed.tool_calls.is_none());
    }

    #[test]
    fn loose_json_variants_parse() {
        let python = parse_loose_json_object("{'name': 'bash', 'arguments': {'command': 'ls'}}")
            .expect("single quotes");
        assert_eq!(python["name"], "bash");
        let bare = parse_loose_json_object("{name: \"bash\", arguments: {command: \"ls\"}}")
            .expect("bare keys");
        assert_eq!(bare["name"], "bash");
        let literals = parse_loose_json_object("{\"a\": True, \"b\": None, \"c\": False}")
            .expect("python literals");
        assert_eq!(literals["a"], true);
        assert_eq!(literals["b"], Value::Null);
        let fenced = parse_loose_json_object("```json\n{\"name\": \"x\"}\n```").expect("fence");
        assert_eq!(fenced["name"], "x");
        let trailing = parse_loose_json_object("{\"name\": \"x\",}").expect("trailing comma");
        assert_eq!(trailing["name"], "x");
    }

    #[test]
    fn stripping_takes_the_whole_line_when_the_block_owns_it() {
        let stripped = strip_ranges(
            "before\n<tool>{\"name\":\"x\"}</tool>\nafter",
            &[Range { start: 7, end: 32 }],
        );
        assert_eq!(stripped, "before\nafter");
    }

    #[test]
    fn the_finish_reason_follows_whether_calls_were_parsed() {
        let tools = tools(&["bash"]);
        let with_call = build_tool_aware_result(
            "<tool>{\"name\":\"bash\",\"arguments\":{}}</tool>",
            &tools,
            "cgpt",
            1_700_000_000_000,
            "",
        );
        assert_eq!(with_call.finish_reason, "tool_calls");
        assert_eq!(
            with_call.tool_calls.unwrap()[0]["id"],
            "cgpt-1700000000000_0"
        );
        let prose = build_tool_aware_result("just prose", &tools, "cgpt", 1, "");
        assert_eq!(prose.finish_reason, "stop");
        assert_eq!(prose.content, "just prose");
    }

    #[test]
    fn a_completion_gains_tool_calls_and_a_null_content() {
        let tools = tools(&["bash"]);
        let completion = json!({
            "id": "chatcmpl-1",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "<tool>{\"name\":\"bash\",\"arguments\":{}}</tool>"},
                "finish_reason": "stop",
            }],
        });
        let rewritten = apply_tool_calls_to_completion(completion, &tools, "gwe", 1, "");
        assert_eq!(rewritten["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(rewritten["choices"][0]["message"]["content"], Value::Null);
        assert_eq!(
            rewritten["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "bash"
        );
    }

    #[test]
    fn the_streaming_replay_indexes_every_tool_call() {
        let completion = json!({
            "choices": [{
                "message": {
                    "tool_calls": [
                        {"id": "a", "type": "function", "function": {"name": "x", "arguments": "{}"}},
                        {"id": "b", "type": "function", "function": {"name": "y", "arguments": "{}"}},
                    ],
                },
                "finish_reason": "tool_calls",
            }],
        });
        let frames = tool_completion_to_sse_frames(&completion, "cid", 5, "m");
        assert_eq!(frames.len(), 5); // role, two calls, terminal, [DONE]
        assert!(frames[1].0.contains("\"index\":0"));
        assert!(frames[2].0.contains("\"index\":1"));
        assert!(frames[3].0.contains("\"finish_reason\":\"tool_calls\""));
        assert_eq!(frames[4].0, "data: [DONE]\n\n");
    }

    #[test]
    fn a_plain_replay_sends_one_content_delta() {
        let completion = json!({
            "choices": [{"message": {"content": "hello"}, "finish_reason": "stop"}],
        });
        let frames = tool_completion_to_sse_frames(&completion, "cid", 1, "m");
        assert_eq!(frames.len(), 3);
        assert!(frames[1].0.contains("\"content\":\"hello\""));
        assert!(frames[1].0.contains("\"finish_reason\":\"stop\""));
    }

    #[test]
    fn the_nonce_is_eight_base36_digits() {
        let nonce = make_nonce(|| 0.123456789);
        assert_eq!(nonce.len(), 8);
        assert!(nonce.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(make_nonce(|| 0.0), "00000000");
    }
}
