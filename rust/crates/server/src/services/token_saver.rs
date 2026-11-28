//! The token-saver pipeline of `open-sse/handlers/chatCore.js` (~lines 133–341),
//! applied to the final body just before dispatch — plus the Cursor-only
//! pre-translate RTK pass (chatCore.js ~139–143).
//!
//! Stage order is the source's: `compressMessages` (RTK) → `compressWithHeadroom`
//! → `applyReaAllow` → `injectCaveman` → `injectPonytail` → `injectCustomPrompt`
//! → `compressWithPxpipe`. Every stage **fail-open**: an error or unexpected
//! shape leaves the body untouched and the request proceeds.
//!
//! Headroom and PXPIPE are external pieces (a local proxy and a Node library).
//! The decision/projection/summary logic is ported here; the HTTP call goes
//! through the shared `reqwest` client, and the pxpipe transform reuses the
//! ADR-133 supervisor's Node child process.

use std::time::Duration;

use serde_json::{json, Value};

use formats_core::{
    ANTIGRAVITY, CLAUDE, COMMANDCODE, GEMINI, GEMINI_CLI, KIRO, OPENAI_RESPONSES, VERTEX,
};
use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE,
    COMMANDCODE_BLOCK_TOOL_CALL, COMMANDCODE_BLOCK_TOOL_RESULT, OPENAI_BLOCK_FUNCTION,
    OPENAI_BLOCK_TEXT, RESPONSES_ITEM_FUNCTION_CALL_OUTPUT, RESPONSES_ITEM_INPUT_TEXT,
    RESPONSES_ITEM_MESSAGE,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL};

use config_core::TOKEN_SAVER_HEADER;

/// `DEFAULT_TIMEOUT_MS` of `headroom.js`.
const HEADROOM_DEFAULT_TIMEOUT_MS: u64 = 3000;
/// `HEADROOM_TOOL_OUTPUT_MAX_DEPTH` of `rtk/constants.js`.
const HEADROOM_TOOL_OUTPUT_MAX_DEPTH: usize = 8;
/// `DEFAULT_TIMEOUT_MS` / `DEFAULT_MIN_CHARS` of `pxpipe.js`.
const PXPIPE_DEFAULT_TIMEOUT_MS: u64 = 15000;
const PXPIPE_DEFAULT_MIN_CHARS: f64 = 25000.0;
/// pxpipe's own profitability gate assumes ~4 chars/token.
const EST_CHARS_PER_TOKEN: f64 = 4.0;
/// Anthropic bills images by pixels/750.
const IMAGE_PIXELS_PER_TOKEN: f64 = 750.0;
/// The fallback image token estimate when neither tokens nor pixels are known.
const FALLBACK_IMAGE_TOKENS: f64 = 4761.0;

// ---------------------------------------------------------------------------
// Flags — the slice of `getSettings()` the pipeline reads
// ---------------------------------------------------------------------------

/// Every flag the stages read, resolved once per request from settings plus the
/// `x-5router-token-saver` opt-out header (chatCore.js ~133).
#[derive(Debug, Clone, Default)]
pub struct TokenSaverFlags {
    pub token_saver_enabled: bool,
    pub rtk_enabled: bool,
    pub headroom_enabled: bool,
    pub headroom_url: String,
    pub headroom_compress_user_messages: bool,
    pub headroom_timeout_ms: Option<u64>,
    pub caveman_enabled: bool,
    pub caveman_level: Option<String>,
    pub ponytail_enabled: bool,
    pub ponytail_level: Option<String>,
    pub custom_prompt_enabled: bool,
    pub custom_prompt: Option<String>,
    pub rea_allow_enabled: bool,
    pub pxpipe_enabled: bool,
    pub pxpipe_min_chars: Option<f64>,
    pub pxpipe_timeout_ms: Option<u64>,
}

/// `src/sse/handlers/chat.js` ~324–340: `!!chatSettings.x` on every flag, with
/// that call site's fallbacks (`cavemanLevel || "full"`, `customPrompt || ""`).
pub fn flags_from_settings(
    settings: &Value,
    headers: &std::collections::HashMap<String, String>,
) -> TokenSaverFlags {
    let truthy = |key: &str| settings.get(key).map(db_repos::js_truthy).unwrap_or(false);
    let saver_off = headers
        .get(TOKEN_SAVER_HEADER)
        .is_some_and(|v| v.to_lowercase() == "off");
    let opt_str = |key: &str| -> Option<String> {
        settings
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    TokenSaverFlags {
        token_saver_enabled: !saver_off,
        rtk_enabled: truthy("rtkEnabled"),
        headroom_enabled: truthy("headroomEnabled"),
        headroom_url: opt_str("headroomUrl").unwrap_or_else(|| "http://localhost:8787".into()),
        headroom_compress_user_messages: truthy("headroomCompressUserMessages"),
        headroom_timeout_ms: settings.get("headroomTimeoutMs").and_then(Value::as_u64),
        caveman_enabled: truthy("cavemanEnabled"),
        caveman_level: opt_str("cavemanLevel").or_else(|| Some("full".into())),
        ponytail_enabled: truthy("ponytailEnabled"),
        ponytail_level: opt_str("ponytailLevel").or_else(|| Some("full".into())),
        custom_prompt_enabled: truthy("customPromptEnabled"),
        custom_prompt: opt_str("customPrompt"),
        rea_allow_enabled: truthy("reaAllowEnabled"),
        pxpipe_enabled: truthy("pxpipeEnabled"),
        pxpipe_min_chars: settings.get("pxpipeMinChars").and_then(Value::as_f64),
        pxpipe_timeout_ms: settings.get("pxpipeTimeoutMs").and_then(Value::as_u64),
    }
}

/// One pipeline run's outcome: the `⚙` fragments in source order plus the
/// pxpipe summary for the request detail.
#[derive(Debug, Clone, Default)]
pub struct TokenSaverOutcome {
    pub xf: Vec<String>,
    pub pxpipe_summary: Option<Value>,
}

// ---------------------------------------------------------------------------
// RTK
// ---------------------------------------------------------------------------

/// `compressMessages(translatedBody, tokenSaverEnabled && rtkEnabled)` and the
/// `RTK:${hits.length}` fragment. Also used for the Cursor pre-translate pass
/// on the source body (same function there).
pub fn apply_rtk(body: &mut Value, flags: &TokenSaverFlags, xf: &mut Vec<String>) {
    let enabled = flags.token_saver_enabled && flags.rtk_enabled;
    if let Some(stats) = rtk_filters_core::compress::compress_messages(body, enabled) {
        if !stats.hits.is_empty() {
            xf.push(format!("RTK:{}", stats.hits.len()));
        }
    }
}

// ---------------------------------------------------------------------------
// Headroom
// ---------------------------------------------------------------------------

/// `captureSizeSnapshot(body)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SizeSnapshot {
    pub body_bytes: usize,
    pub message_bytes: usize,
    pub tool_schema_bytes: usize,
    pub tool_history_bytes: usize,
}

/// `JSON.stringify(value).length` — JS string length (UTF-16 units), not bytes.
fn json_bytes(value: &Value) -> usize {
    serde_json::to_string(value)
        .map(|s| s.chars().count())
        .unwrap_or(0)
}

fn json_bytes_slice(values: &[Value]) -> usize {
    json_bytes(&Value::Array(values.to_vec()))
}

impl SizeSnapshot {
    fn capture(body: &Value) -> Self {
        let messages = message_payload(body);
        let tool_history: Vec<Value> = messages
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter(|m| is_tool_history_message(m))
            .cloned()
            .collect();
        SizeSnapshot {
            body_bytes: json_bytes(body),
            message_bytes: messages.as_deref().map_or(0, json_bytes_slice),
            tool_schema_bytes: json_bytes(
                body.get("tools")
                    .or_else(|| body.get("params").and_then(|p| p.get("tools")))
                    .or_else(|| body.get("request").and_then(|r| r.get("tools")))
                    .unwrap_or(&Value::Array(Vec::new())),
            ),
            tool_history_bytes: json_bytes_slice(&tool_history),
        }
    }
}

/// `messagePayload(body)` — the first array that looks like the conversation.
fn message_payload(body: &Value) -> Option<Vec<Value>> {
    for (parent, key) in [
        (None, "messages"),
        (None, "input"),
        (Some("params"), "messages"),
        (Some("request"), "contents"),
        (None, "contents"),
    ] {
        let holder = match parent {
            Some(p) => body.get(p),
            None => Some(body),
        };
        if let Some(arr) = holder.and_then(|h| h.get(key)).and_then(Value::as_array) {
            return Some(arr.clone());
        }
    }
    let kiro = collect_kiro_headroom_messages(body)?;
    Some(kiro.0)
}

fn is_tool_history_message(m: &Value) -> bool {
    if matches!(
        m.get("role").and_then(Value::as_str),
        Some("tool") | Some("function")
    ) {
        return true;
    }
    if m.get("tool_calls")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return true;
    }
    if m.get("type").and_then(Value::as_str) == Some(RESPONSES_ITEM_FUNCTION_CALL_OUTPUT) {
        return true;
    }
    if m.get("parts")
        .and_then(Value::as_array)
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|p| p.get("functionResponse").is_some() || p.get("functionCall").is_some())
        })
    {
        return true;
    }
    m.get("content")
        .and_then(Value::as_array)
        .is_some_and(|blocks| {
            blocks.iter().any(|b| {
                matches!(
                    b.get("type").and_then(Value::as_str),
                    Some("tool_use")
                        | Some("tool_result")
                        | Some(COMMANDCODE_BLOCK_TOOL_CALL)
                        | Some(COMMANDCODE_BLOCK_TOOL_RESULT)
                )
            })
        })
}

/// Diagnostics of one headroom attempt — the `headroomDiagnostics` object.
#[derive(Debug, Clone, Default)]
pub struct HeadroomDiagnostics {
    pub reason: Option<String>,
    pub endpoint: Option<String>,
    pub before: Option<SizeSnapshot>,
    pub after: Option<SizeSnapshot>,
}

fn set_diagnostic(diagnostics: &mut HeadroomDiagnostics, reason: &str) {
    if diagnostics.reason.is_none() {
        diagnostics.reason = Some(reason.to_string());
    }
}

/// `formatHeadroomLog(stats)`.
pub fn format_headroom_log(stats: Option<&Value>) -> Option<String> {
    let stats = stats?;
    let before = stats
        .get("tokens_before")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let after = stats
        .get("tokens_after")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let delta = stats
        .get("tokens_saved")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let pct = if before > 0.0 {
        format!("{:.1}", delta / before * 100.0)
    } else {
        "0".into()
    };
    let mut line = format!(
        "reported token delta={} before={}",
        fmt_num(delta),
        fmt_num(before)
    );
    if after != 0.0 {
        line.push_str(&format!(" after={}", fmt_num(after)));
    }
    line.push_str(&format!(" ({pct}%)"));
    Some(line.trim().to_string())
}

/// The proxy reports integers; `0` prints without decimals like JS.
fn fmt_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// `formatHeadroomSizeLog(diagnostics)`.
pub fn format_headroom_size_log(diagnostics: &HeadroomDiagnostics) -> String {
    let (Some(before), Some(after)) = (&diagnostics.before, &diagnostics.after) else {
        return String::new();
    };
    let effective = if before.body_bytes > 0 {
        format!(
            "{:.1}",
            (before.body_bytes as f64 - after.body_bytes as f64) / before.body_bytes as f64 * 100.0
        )
    } else {
        "0.0".into()
    };
    format!(
        "body={}B→{}B messages={}B→{}B tools={}B→{}B toolHistory={}B→{}B effective={effective}%",
        before.body_bytes,
        after.body_bytes,
        before.message_bytes,
        after.message_bytes,
        before.tool_schema_bytes,
        after.tool_schema_bytes,
        before.tool_history_bytes,
        after.tool_history_bytes,
    )
}

/// `isHeadroomPhantomSavings(stats, diagnostics)` — the reported delta is real
/// only when the body and message bytes actually shrank ≥5%.
pub fn is_headroom_phantom_savings(
    stats: Option<&Value>,
    diagnostics: &HeadroomDiagnostics,
) -> bool {
    let saved = stats
        .and_then(|s| s.get("tokens_saved"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if saved <= 0.0 {
        return false;
    }
    let (Some(before), Some(after)) = (&diagnostics.before, &diagnostics.after) else {
        return false;
    };
    [
        (before.body_bytes, after.body_bytes),
        (before.message_bytes, after.message_bytes),
    ]
    .iter()
    .all(|(b, a)| *b > 0 && *a > 0 && (*a as f64) >= *b as f64 * 0.95)
}

/// `buildCompressEndpoint(url)` — no `url` crate in the workspace, so the two
/// `new URL` branches are hand-rolled over the same string operations.
pub fn build_compress_endpoint(url: &str) -> String {
    // The try branch: a parseable URL keeps its scheme/authority/query.
    if let Some((scheme, rest)) = url.split_once("://") {
        let (authority, path_and_more) = match rest.find(['/', '?', '#']) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (path, suffix) = match path_and_more.find(['?', '#']) {
            Some(i) => (&path_and_more[..i], &path_and_more[i..]),
            None => (path_and_more, ""),
        };
        let path = path.trim_end_matches('/');
        return format!("{scheme}://{authority}{path}/v1/compress{suffix}");
    }
    // The catch branch: strip the fragment, split the query, append the path.
    let raw = url.split('#').next().unwrap_or(url);
    let (base, query) = match raw.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (raw, None),
    };
    let endpoint = format!("{}/v1/compress", base.trim_end_matches('/'));
    match query {
        Some(q) => format!("{endpoint}?{q}"),
        None => endpoint,
    }
}

/// `maskEndpoint(endpoint)` — drop userinfo/query/fragment.
pub fn mask_endpoint(endpoint: &str) -> String {
    match endpoint.split_once("://") {
        Some((scheme, rest)) => {
            let rest = match rest.find('@') {
                Some(at) if rest[..at].find('/').is_none() => &rest[at + 1..],
                _ => rest,
            };
            let rest = match rest.find(['?', '#']) {
                Some(i) => &rest[..i],
                None => rest,
            };
            format!("{scheme}://{rest}")
        }
        None => {
            let scrubbed = scrub_userinfo(endpoint);
            scrubbed
                .find(['?', '#'])
                .map(|i| scrubbed[..i].to_string())
                .unwrap_or(scrubbed)
        }
    }
}

/// `scrubSensitiveUrlText`'s userinfo rule: `//user:pass@` → `//`.
fn scrub_userinfo(text: &str) -> String {
    if let Some(start) = text.find("//") {
        let after = &text[start + 2..];
        if let Some(at) = after.find('@') {
            if !after[..at].contains('/') && !after[..at].contains(char::is_whitespace) {
                return format!("{}//{}", &text[..start + 2], &after[at + 1..]);
            }
        }
    }
    text.to_string()
}

fn describe_fetch_error(err: &reqwest::Error) -> String {
    scrub_userinfo(&err.to_string())
}

/// `hasUnsafeResponsesInputForCompression(body)`.
fn has_unsafe_responses_input(body: &Value) -> bool {
    body.get("input")
        .and_then(Value::as_array)
        .is_some_and(|input| {
            input.iter().any(|item| {
                item.is_object()
                    && item
                        .get("type")
                        .and_then(Value::as_str)
                        .is_some_and(|t| t != RESPONSES_ITEM_MESSAGE)
            })
        })
}

/// A write-back target: a JSON Pointer into the live body plus the key the
/// source's object reference pointed at.
type Target = (String, String);
/// `(pointer, key, original text)` — the source stores object references; here
/// the write-back goes through the parent's pointer.
type ToolOutputTarget = (String, String, String);

/// `collectToolOutputText(body, format)` — OpenAI Responses / Gemini shapes only.
/// Returns the projected messages plus the write-back targets.
fn collect_tool_output_text(
    body: &Value,
    format: &str,
) -> Option<(Vec<Value>, Vec<ToolOutputTarget>)> {
    let mut messages: Vec<Value> = Vec::new();
    let mut targets: Vec<(String, String, String)> = Vec::new();

    fn visit(
        pointer: &str,
        object: &Value,
        key: &str,
        depth: usize,
        messages: &mut Vec<Value>,
        targets: &mut Vec<ToolOutputTarget>,
    ) {
        if depth > HEADROOM_TOOL_OUTPUT_MAX_DEPTH {
            return;
        }
        let child_pointer = format!("{pointer}/{key}");
        let Some(value) = object.get(key) else { return };
        if let Some(text) = value.as_str() {
            if text.trim().is_empty() {
                return;
            }
            if serde_json::from_str::<Value>(text).is_ok() {
                return; // structured payload, not plain text
            }
            messages.push(json!({
                "role": ROLE_TOOL,
                "tool_call_id": format!("headroom-tool-{}", messages.len()),
                "content": text,
            }));
            targets.push((child_pointer, key.to_string(), text.to_string()));
        } else if let Some(arr) = value.as_array() {
            for i in 0..arr.len() {
                visit(
                    &child_pointer,
                    value,
                    &i.to_string(),
                    depth + 1,
                    messages,
                    targets,
                );
            }
        } else if value.is_object() {
            if let Some(t) = value.get("type").and_then(Value::as_str) {
                if t != OPENAI_BLOCK_TEXT && t != RESPONSES_ITEM_INPUT_TEXT {
                    return;
                }
            }
            for field in ["result", "output", "content", "text"] {
                if value.as_object().is_some_and(|o| o.contains_key(field)) {
                    visit(&child_pointer, value, field, depth + 1, messages, targets);
                }
            }
        }
    }

    if format == OPENAI_RESPONSES {
        if !has_unsafe_responses_input(body) {
            return None;
        }
        if let Some(input) = body.get("input").and_then(Value::as_array) {
            for (i, item) in input.iter().enumerate() {
                if item.get("type").and_then(Value::as_str)
                    == Some(RESPONSES_ITEM_FUNCTION_CALL_OUTPUT)
                {
                    // The source visits `item.output` with `item` as the object;
                    // here the pointer prefix locates the same slot.
                    visit(
                        &format!("/input/{i}"),
                        item,
                        "output",
                        0,
                        &mut messages,
                        &mut targets,
                    );
                }
            }
        }
    } else if matches!(format, GEMINI | GEMINI_CLI | ANTIGRAVITY | VERTEX) {
        let contents = body
            .get("request")
            .and_then(|r| r.get("contents"))
            .or_else(|| body.get("contents"))
            .and_then(Value::as_array)?;
        let base = if body.get("request").is_some() {
            "/request"
        } else {
            ""
        };
        for (ci, content) in contents.iter().enumerate() {
            if let Some(parts) = content.get("parts").and_then(Value::as_array) {
                for (pi, part) in parts.iter().enumerate() {
                    if let Some(fr) = part.get("functionResponse") {
                        visit(
                            &format!("{base}/contents/{ci}/parts/{pi}"),
                            fr,
                            "response",
                            0,
                            &mut messages,
                            &mut targets,
                        );
                    }
                }
            }
        }
    } else {
        return None;
    }
    Some((messages, targets))
}

/// `applyToolOutputText` — verify the proxy answered in order, then shrink.
/// Write-back goes through the pointers.
fn apply_tool_output_text(
    body: &mut Value,
    targets: &[(String, String, String)],
    messages: &[Value],
    diagnostics: &mut HeadroomDiagnostics,
) -> bool {
    if messages.len() != targets.len() {
        set_diagnostic(
            diagnostics,
            "proxy response did not match tool-output count",
        );
        return false;
    }
    let mut updates: Vec<(String, String, String)> = Vec::new();
    for (i, actual) in messages.iter().enumerate() {
        let expected_id = format!("headroom-tool-{i}");
        if actual.get("role").and_then(Value::as_str) != Some(ROLE_TOOL)
            || actual.get("tool_call_id").and_then(Value::as_str) != Some(expected_id.as_str())
            || !actual.get("content").is_some_and(Value::is_string)
        {
            set_diagnostic(
                diagnostics,
                "proxy response did not preserve tool-output IDs, order, roles or text",
            );
            return false;
        }
        let content = actual.get("content").and_then(Value::as_str).unwrap_or("");
        let original = &targets[i].2;
        if !content.trim().is_empty() && content.chars().count() < original.chars().count() {
            updates.push((
                targets[i].0.clone(),
                targets[i].1.clone(),
                content.to_string(),
            ));
        }
    }
    for (pointer, _key, text) in updates {
        // The pointer's last segment IS the key; `key` re-states it for parity.
        set_pointer(body, &pointer, Value::String(text));
    }
    true
}

/// Writes `value` at a JSON Pointer, creating nothing on the way (the source
/// writes through live references; a missing path here means the shape changed
/// underneath us — fail-open by dropping the write).
fn set_pointer(root: &mut Value, pointer: &str, value: Value) {
    let segments: Vec<&str> = pointer.split('/').filter(|p| !p.is_empty()).collect();
    let Some((last, parents)) = segments.split_last() else {
        return;
    };
    let mut cursor = root;
    for part in parents {
        let idx = part.split('~').next().unwrap_or(part);
        if let Ok(i) = idx.parse::<usize>() {
            cursor = match cursor.get_mut(i) {
                Some(v) => v,
                None => return,
            };
        } else {
            cursor = match cursor.get_mut(idx) {
                Some(v) => v,
                None => return,
            };
        }
    }
    if let Some(map) = cursor.as_object_mut() {
        map.insert((*last).to_string(), value);
    }
}

/// Writes a projected text back into the live body at `pointer`/`key`.
/// `set_pointer` replaces the whole slot (a string leaf or a `value` field);
/// the `key` form is what the source's `object[key] = text` does.
fn write_update(root: &mut Value, pointer: &str, _key: &str, text: String) {
    set_pointer(root, pointer, Value::String(text));
}

/// Claude text-leaf projection (`collectClaudeHeadroomMessages`).
fn collect_claude_headroom_messages(body: &Value) -> Option<(Vec<Value>, Vec<Option<Target>>)> {
    let messages_arr = body.get("messages").and_then(Value::as_array)?;
    let mut messages: Vec<Value> = Vec::new();
    let mut targets: Vec<Option<Target>> = Vec::new();

    let add_text = |role: &str,
                    pointer: String,
                    key: &str,
                    text: &str,
                    messages: &mut Vec<Value>,
                    targets: &mut Vec<Option<Target>>| {
        messages.push(json!({ "role": role, "content": text }));
        targets.push(Some((pointer, key.to_string())));
    };

    match body.get("system") {
        Some(Value::String(s)) => {
            add_text(
                ROLE_SYSTEM,
                "/system".into(),
                "system",
                s,
                &mut messages,
                &mut targets,
            );
        }
        Some(Value::Array(blocks)) => {
            for (i, block) in blocks.iter().enumerate() {
                if block.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TEXT) {
                    if let Some(Value::String(s)) = block.get("text") {
                        add_text(
                            ROLE_SYSTEM,
                            format!("/system/{i}"),
                            "text",
                            s,
                            &mut messages,
                            &mut targets,
                        );
                    }
                }
            }
        }
        _ => {}
    }

    for (mi, message) in messages_arr.iter().enumerate() {
        let blocks = message
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let tool_uses: Vec<usize> = blocks
            .iter()
            .enumerate()
            .filter(|(_, b)| b.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TOOL_USE))
            .map(|(i, _)| i)
            .collect();
        if message.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT)
            && !tool_uses.is_empty()
        {
            let tool_calls: Vec<Value> = tool_uses
                .iter()
                .map(|&bi| {
                    let block = &blocks[bi];
                    json!({
                        "id": block.get("id").cloned().unwrap_or(Value::Null),
                        "type": OPENAI_BLOCK_FUNCTION,
                        "function": {
                            "name": block.get("name").cloned().unwrap_or(Value::Null),
                            "arguments": serde_json::to_string(&block.get("input").cloned().unwrap_or(json!({}))).unwrap_or_default(),
                        },
                    })
                })
                .collect();
            messages
                .push(json!({ "role": ROLE_ASSISTANT, "content": "", "tool_calls": tool_calls }));
            targets.push(None);
        }
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        match message.get("content") {
            Some(Value::String(s)) => {
                add_text(
                    role,
                    format!("/messages/{mi}"),
                    "content",
                    s,
                    &mut messages,
                    &mut targets,
                );
            }
            Some(Value::Array(parts)) => {
                for (bi, block) in parts.iter().enumerate() {
                    if block.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TEXT) {
                        if let Some(Value::String(s)) = block.get("text") {
                            add_text(
                                role,
                                format!("/messages/{mi}/content/{bi}"),
                                "text",
                                s,
                                &mut messages,
                                &mut targets,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
        for (bi, block) in blocks.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_RESULT) {
                continue;
            }
            let tool_use_id = block.get("tool_use_id").cloned().unwrap_or(Value::Null);
            match block.get("content") {
                Some(Value::String(s)) => {
                    let mut msg = json!({ "role": ROLE_TOOL, "content": s });
                    msg["tool_call_id"] = tool_use_id;
                    messages.push(msg);
                    targets.push(Some((
                        format!("/messages/{mi}/content/{bi}"),
                        "content".into(),
                    )));
                }
                Some(Value::Array(parts)) => {
                    for (pi, part) in parts.iter().enumerate() {
                        if part.get("type").and_then(Value::as_str) == Some(CLAUDE_BLOCK_TEXT) {
                            if let Some(Value::String(s)) = part.get("text") {
                                let mut msg = json!({ "role": ROLE_TOOL, "content": s });
                                msg["tool_call_id"] = tool_use_id.clone();
                                messages.push(msg);
                                targets.push(Some((
                                    format!("/messages/{mi}/content/{bi}/content/{pi}"),
                                    "text".into(),
                                )));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if targets.iter().any(|t| t.is_some()) {
        Some((messages, targets))
    } else {
        None
    }
}

/// Kiro projection (`collectKiroHeadroomMessages`).
fn collect_kiro_headroom_messages(body: &Value) -> Option<(Vec<Value>, Vec<Option<Target>>)> {
    let state = body.get("conversationState")?;
    if !state.is_object() {
        return None;
    }
    let mut messages: Vec<Value> = Vec::new();
    let mut targets: Vec<Option<Target>> = Vec::new();

    let visit = |prefix: &str,
                 item: &Value,
                 messages: &mut Vec<Value>,
                 targets: &mut Vec<Option<Target>>| {
        if let Some(user) = item.get("userInputMessage").filter(|v| !v.is_null()) {
            if let Some(Value::String(s)) = user.get("systemInstruction") {
                messages.push(json!({ "role": ROLE_SYSTEM, "content": s }));
                targets.push(Some((
                    format!("{prefix}/systemInstruction"),
                    "systemInstruction".into(),
                )));
            }
            if let Some(Value::String(s)) = user.get("content") {
                messages.push(json!({ "role": "user", "content": s }));
                targets.push(Some((format!("{prefix}/content"), "content".into())));
            }
            if let Some(tool_results) = user
                .get("userInputMessageContext")
                .and_then(|c| c.get("toolResults"))
                .and_then(Value::as_array)
            {
                for (ti, tool_result) in tool_results.iter().enumerate() {
                    let Some(content) = tool_result.get("content").and_then(Value::as_array) else {
                        continue;
                    };
                    for (pi, part) in content.iter().enumerate() {
                        if let Some(Value::String(text)) = part.get("text") {
                            let mut msg = json!({ "role": ROLE_TOOL, "content": text });
                            if let Some(id) = tool_result.get("toolUseId") {
                                msg["tool_call_id"] = id.clone();
                            }
                            messages.push(msg);
                            targets.push(Some((format!("{prefix}/userInputMessageContext/toolResults/{ti}/content/{pi}"), "text".into())));
                        }
                    }
                }
            }
            return;
        }
        if let Some(assistant) = item
            .get("assistantResponseMessage")
            .filter(|v| !v.is_null())
        {
            let mut msg = json!({ "role": ROLE_ASSISTANT, "content": assistant.get("content").and_then(Value::as_str).unwrap_or("") });
            let tool_uses = assistant
                .get("toolUses")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if !tool_uses.is_empty() {
                let calls: Vec<Value> = tool_uses
                    .iter()
                    .map(|u| {
                        json!({
                            "id": u.get("toolUseId").cloned().unwrap_or(Value::Null),
                            "type": "function",
                            "function": {
                                "name": u.get("name").and_then(Value::as_str).unwrap_or(""),
                                "arguments": serde_json::to_string(&u.get("input").cloned().unwrap_or(json!({}))).unwrap_or_default(),
                            },
                        })
                    })
                    .filter(|c| {
                        (c["id"].is_string() && !c["id"].as_str().unwrap_or("").is_empty())
                            || c["function"]["name"].as_str().is_some_and(|n| !n.is_empty())
                    })
                    .collect();
                if !calls.is_empty() {
                    msg["tool_calls"] = json!(calls);
                }
            }
            messages.push(msg);
            targets.push(Some((format!("{prefix}/content"), "content".into())));
        }
    };

    if let Some(history) = state.get("history").and_then(Value::as_array) {
        for (i, item) in history.iter().enumerate() {
            visit(
                &format!("/conversationState/history/{i}"),
                item,
                &mut messages,
                &mut targets,
            );
        }
    }
    if let Some(current) = state.get("currentMessage").filter(|v| !v.is_null()) {
        visit(
            "/conversationState/currentMessage",
            current,
            &mut messages,
            &mut targets,
        );
    }
    if messages.is_empty() {
        None
    } else {
        Some((messages, targets))
    }
}

/// CommandCode projection (`collectCommandCodeHeadroomMessages`).
fn collect_command_code_headroom_messages(
    body: &Value,
) -> Option<(Vec<Value>, Vec<Option<Target>>)> {
    let params = body.get("params")?;
    let msgs = params.get("messages").and_then(Value::as_array)?;
    let mut messages: Vec<Value> = Vec::new();
    let mut targets: Vec<Option<Target>> = Vec::new();

    if let Some(Value::String(s)) = params.get("system") {
        messages.push(json!({ "role": ROLE_SYSTEM, "content": s }));
        targets.push(Some(("/params/system".into(), "system".into())));
    }

    for (mi, message) in msgs.iter().enumerate() {
        let Some(content) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        let tool_calls: Vec<usize> = content
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.get("type").and_then(Value::as_str) == Some(COMMANDCODE_BLOCK_TOOL_CALL)
            })
            .map(|(i, _)| i)
            .collect();
        if message.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT)
            && !tool_calls.is_empty()
        {
            let calls: Vec<Value> = tool_calls
                .iter()
                .map(|&pi| {
                    let part = &content[pi];
                    json!({
                        "id": part.get("toolCallId").cloned().unwrap_or(Value::Null),
                        "type": OPENAI_BLOCK_FUNCTION,
                        "function": {
                            "name": part.get("toolName").cloned().unwrap_or(Value::Null),
                            "arguments": serde_json::to_string(&part.get("input").cloned().unwrap_or(json!({}))).unwrap_or_default(),
                        },
                    })
                })
                .collect();
            messages.push(json!({ "role": ROLE_ASSISTANT, "content": "", "tool_calls": calls }));
            targets.push(None);
        }
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        for (bi, part) in content.iter().enumerate() {
            if part.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_TEXT) {
                if let Some(Value::String(s)) = part.get("text") {
                    messages.push(json!({ "role": role, "content": s }));
                    targets.push(Some((
                        format!("/params/messages/{mi}/content/{bi}"),
                        "text".into(),
                    )));
                }
            } else if part.get("type").and_then(Value::as_str)
                == Some(COMMANDCODE_BLOCK_TOOL_RESULT)
                && part
                    .get("output")
                    .and_then(|o| o.get("type"))
                    .and_then(Value::as_str)
                    == Some(OPENAI_BLOCK_TEXT)
            {
                let mut msg = json!({ "role": ROLE_TOOL, "content": part["output"]["value"] });
                msg["tool_call_id"] = part.get("toolCallId").cloned().unwrap_or(Value::Null);
                msg["name"] = part.get("toolName").cloned().unwrap_or(Value::Null);
                messages.push(msg);
                targets.push(Some((
                    format!("/params/messages/{mi}/content/{bi}/output"),
                    "value".into(),
                )));
            }
        }
    }
    if messages.is_empty() {
        None
    } else {
        Some((messages, targets))
    }
}

/// `textFromHeadroomMessage(message)`.
fn text_from_headroom_message(message: &Value) -> Option<String> {
    match message.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let mut out: Vec<String> = Vec::new();
            for part in parts {
                if let Some(s) = part.as_str() {
                    out.push(s.to_string());
                } else if let Some(Value::String(t)) = part.get("text") {
                    out.push(t.clone());
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(out.join("\n"))
            }
        }
        _ => None,
    }
}

/// `applyProjectedHeadroomMessages` — verify order/roles, collect updates.
fn verify_projection(
    projection_messages: &[Value],
    targets: &[Option<Target>],
    compressed: &[Value],
    diagnostics: &mut HeadroomDiagnostics,
    label: &str,
) -> Option<Vec<(String, String, String)>> {
    if compressed.len() != projection_messages.len() {
        set_diagnostic(
            diagnostics,
            &format!("proxy response did not match {label} message count"),
        );
        return None;
    }
    let mut updates: Vec<(String, String, String)> = Vec::new();
    for (i, expected) in projection_messages.iter().enumerate() {
        let actual = &compressed[i];
        if actual.get("role") != expected.get("role")
            || actual.get("tool_call_id") != expected.get("tool_call_id")
        {
            set_diagnostic(
                diagnostics,
                &format!("proxy response did not preserve {label} message order"),
            );
            return None;
        }
        let Some(text) = text_from_headroom_message(actual) else {
            set_diagnostic(
                diagnostics,
                &format!("proxy response missing {label} text content"),
            );
            return None;
        };
        if let Some((pointer, key)) = &targets[i] {
            updates.push((pointer.clone(), key.clone(), text));
        }
    }
    Some(updates)
}

/// POST the projected messages to the headroom proxy (`callCompress`).
async fn call_compress(
    http: &reqwest::Client,
    url: &str,
    messages: &[Value],
    model: &str,
    timeout_ms: u64,
    compress_user_messages: bool,
    diagnostics: &mut HeadroomDiagnostics,
) -> Option<Value> {
    let endpoint = build_compress_endpoint(url);
    diagnostics.endpoint = Some(mask_endpoint(&endpoint));
    let mut payload = json!({ "messages": messages, "model": model });
    if compress_user_messages {
        payload["config"] = json!({ "compress_user_messages": true });
    }
    let res = http
        .post(&endpoint)
        .timeout(Duration::from_millis(timeout_ms))
        .json(&payload)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => {
            set_diagnostic(
                diagnostics,
                &format!("request failed: {}", describe_fetch_error(&e)),
            );
            return None;
        }
    };
    if !res.status().is_success() {
        set_diagnostic(
            diagnostics,
            &format!("proxy returned HTTP {}", res.status().as_u16()),
        );
        return None;
    }
    let data: Value = match res.json().await {
        Ok(d) => d,
        Err(_) => {
            set_diagnostic(diagnostics, "proxy response missing messages[]");
            return None;
        }
    };
    if !data.get("messages").is_some_and(Value::is_array) {
        set_diagnostic(diagnostics, "proxy response missing messages[]");
        return None;
    }
    Some(data)
}

/// `normalizeTimeout(value)`.
fn normalize_timeout(value: Option<u64>) -> u64 {
    value
        .filter(|v| *v > 0)
        .unwrap_or(HEADROOM_DEFAULT_TIMEOUT_MS)
}

/// The full headroom result the caller needs for logging.
pub struct HeadroomResult {
    pub stats: Option<Value>,
    pub diagnostics: HeadroomDiagnostics,
}

/// `compressWithHeadroom(body, opts)`. Fail-open: `stats: None`, body untouched.
#[allow(clippy::too_many_lines)]
pub async fn compress_with_headroom(
    http: &reqwest::Client,
    body: &mut Value,
    flags: &TokenSaverFlags,
    format: &str,
    model: &str,
) -> HeadroomResult {
    let mut diagnostics = HeadroomDiagnostics::default();
    let enabled = flags.token_saver_enabled && flags.headroom_enabled;
    if !enabled {
        set_diagnostic(&mut diagnostics, "disabled");
        return HeadroomResult {
            stats: None,
            diagnostics,
        };
    }
    if flags.headroom_url.is_empty() {
        set_diagnostic(&mut diagnostics, "missing proxy URL");
        return HeadroomResult {
            stats: None,
            diagnostics,
        };
    }
    if !body.is_object() {
        set_diagnostic(&mut diagnostics, "missing request body");
        return HeadroomResult {
            stats: None,
            diagnostics,
        };
    }

    diagnostics.before = Some(SizeSnapshot::capture(body));
    let timeout_ms = normalize_timeout(flags.headroom_timeout_ms);

    let stats: Option<Value> =
        if let Some((messages, targets)) = collect_tool_output_text(body, format) {
            if messages.is_empty() {
                set_diagnostic(&mut diagnostics, "no eligible plain-text tool output");
                None
            } else {
                match call_compress(
                    http,
                    &flags.headroom_url,
                    &messages,
                    model,
                    timeout_ms,
                    flags.headroom_compress_user_messages,
                    &mut diagnostics,
                )
                .await
                {
                    Some(data) => {
                        let compressed = data["messages"].as_array().cloned().unwrap_or_default();
                        if apply_tool_output_text(body, &targets, &compressed, &mut diagnostics) {
                            Some(data)
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            }
        } else if format == CLAUDE {
            let Some((messages, targets)) = collect_claude_headroom_messages(body) else {
                set_diagnostic(
                    &mut diagnostics,
                    "Claude request has no eligible text content",
                );
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let Some(data) = call_compress(
                http,
                &flags.headroom_url,
                &messages,
                model,
                timeout_ms,
                flags.headroom_compress_user_messages,
                &mut diagnostics,
            )
            .await
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let compressed = data["messages"].as_array().cloned().unwrap_or_default();
            let Some(updates) =
                verify_projection(&messages, &targets, &compressed, &mut diagnostics, "Claude")
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            for (pointer, _key, text) in updates {
                write_update(body, &pointer, &_key, text);
            }
            Some(data)
        } else if format == OPENAI_RESPONSES {
            if has_unsafe_responses_input(body) {
                set_diagnostic(
                    &mut diagnostics,
                    "skipped: openai-responses tool/reasoning input is not safe to compress",
                );
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            }
            // The request-side Responses translators are still JS (request_leg
            // returns None), so the input→OpenAI→compress→input round-trip cannot
            // run here yet — recorded as the same diagnostic the source produces
            // when translation fails.
            set_diagnostic(
                &mut diagnostics,
                "openai-responses request did not translate to messages[]",
            );
            return HeadroomResult {
                stats: None,
                diagnostics,
            };
        } else if format == KIRO {
            let Some((messages, targets)) = collect_kiro_headroom_messages(body) else {
                set_diagnostic(
                    &mut diagnostics,
                    "Kiro request did not project to messages[]",
                );
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let Some(data) = call_compress(
                http,
                &flags.headroom_url,
                &messages,
                model,
                timeout_ms,
                flags.headroom_compress_user_messages,
                &mut diagnostics,
            )
            .await
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let compressed = data["messages"].as_array().cloned().unwrap_or_default();
            let Some(updates) =
                verify_projection(&messages, &targets, &compressed, &mut diagnostics, "Kiro")
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            for (pointer, _key, text) in updates {
                write_update(body, &pointer, &_key, text);
            }
            Some(data)
        } else if format == COMMANDCODE {
            let Some((messages, targets)) = collect_command_code_headroom_messages(body) else {
                set_diagnostic(
                    &mut diagnostics,
                    "CommandCode request did not project to messages[]",
                );
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let Some(data) = call_compress(
                http,
                &flags.headroom_url,
                &messages,
                model,
                timeout_ms,
                flags.headroom_compress_user_messages,
                &mut diagnostics,
            )
            .await
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let compressed = data["messages"].as_array().cloned().unwrap_or_default();
            let Some(updates) = verify_projection(
                &messages,
                &targets,
                &compressed,
                &mut diagnostics,
                "CommandCode",
            ) else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            for (pointer, _key, text) in updates {
                write_update(body, &pointer, &_key, text);
            }
            Some(data)
        } else {
            let key = if body.get("messages").is_some_and(Value::is_array) {
                "messages"
            } else if body.get("input").is_some_and(Value::is_array) {
                "input"
            } else {
                set_diagnostic(
                    &mut diagnostics,
                    &format!("unsupported {format} request shape"),
                );
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            let items = body[key].as_array().cloned().unwrap_or_default();
            let Some(data) = call_compress(
                http,
                &flags.headroom_url,
                &items,
                model,
                timeout_ms,
                flags.headroom_compress_user_messages,
                &mut diagnostics,
            )
            .await
            else {
                return HeadroomResult {
                    stats: None,
                    diagnostics,
                };
            };
            if let Some(arr) = data.get("messages").and_then(Value::as_array).cloned() {
                body[key] = json!(arr);
            }
            Some(data)
        };

    let Some(stats) = stats else {
        return HeadroomResult {
            stats: None,
            diagnostics,
        };
    };
    diagnostics.after = Some(SizeSnapshot::capture(body));
    HeadroomResult {
        stats: Some(stats),
        diagnostics,
    }
}

// ---------------------------------------------------------------------------
// System-prompt stages
// ---------------------------------------------------------------------------

/// `applyReaAllow(translatedBody, finalFormat)` → `REAALLOW`.
pub fn apply_rea_allow_stage(
    body: &mut Value,
    flags: &TokenSaverFlags,
    format: &str,
    xf: &mut Vec<String>,
) {
    if flags.rea_allow_enabled && rtk_system_inject_core::rea_allow::apply_rea_allow(body, format) {
        xf.push("REAALLOW".into());
    }
}

/// `injectCaveman` → `CAVEMAN:level`. Gated on a truthy level like the source.
pub fn inject_caveman_stage(
    body: &mut Value,
    flags: &TokenSaverFlags,
    format: &str,
    xf: &mut Vec<String>,
) {
    if flags.token_saver_enabled && flags.caveman_enabled {
        if let Some(level) = flags
            .caveman_level
            .clone()
            .filter(|l| db_repos::js_truthy(&json!(l)))
        {
            rtk_system_inject_core::inject_caveman(body, format, Some(&level));
            xf.push(format!("CAVEMAN:{level}"));
        }
    }
}

/// `injectPonytail` → `PONYTAIL:level`.
pub fn inject_ponytail_stage(
    body: &mut Value,
    flags: &TokenSaverFlags,
    format: &str,
    xf: &mut Vec<String>,
) {
    if flags.token_saver_enabled && flags.ponytail_enabled {
        if let Some(level) = flags
            .ponytail_level
            .clone()
            .filter(|l| db_repos::js_truthy(&json!(l)))
        {
            rtk_system_inject_core::inject_ponytail(body, format, Some(&level));
            xf.push(format!("PONYTAIL:{level}"));
        }
    }
}

/// `injectCustomPrompt` → `CUSTOMPROMPT:Nc`.
pub fn inject_custom_prompt_stage(
    body: &mut Value,
    flags: &TokenSaverFlags,
    format: &str,
    xf: &mut Vec<String>,
) {
    if flags.custom_prompt_enabled {
        let text = flags.custom_prompt.clone();
        if rtk_system_inject_core::inject_custom_prompt(body, format, text.as_deref()) {
            let len = text.map(|t| t.trim().chars().count()).unwrap_or(0);
            xf.push(format!("CUSTOMPROMPT:{len}c"));
        }
    }
}

// ---------------------------------------------------------------------------
// PXPIPE
// ---------------------------------------------------------------------------

/// `skipped(reason, extra)` — the summary object alone.
pub fn pxpipe_skipped(reason: &str, extra: Value) -> Value {
    let mut summary = json!({ "applied": false, "reason": reason });
    if let (Some(map), Some(extra)) = (summary.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            map.insert(k.clone(), v.clone());
        }
    }
    summary
}

/// The pxpipe transform callable: takes the `{body, model, options}` request
/// (body as a byte array), returns the raw transform result or `None` on
/// failure/timeout. Provided by the caller so the decision logic stays testable.
pub type PxpipeTransform = Box<
    dyn FnOnce(Value) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send>>
        + Send,
>;

/// `compressWithPxpipe(body, opts)`. Fail-open: `(None, summary)` on any error.
/// On success the new body is returned for the caller to swap in.
pub async fn compress_with_pxpipe(
    body: &Value,
    enabled: bool,
    format: &str,
    model: &str,
    min_chars: Option<f64>,
    timeout_ms: Option<u64>,
    transform: Option<PxpipeTransform>,
) -> (Option<Value>, Value) {
    if !enabled {
        return (None, pxpipe_skipped("disabled", json!({})));
    }
    let Some(transform) = transform else {
        return (None, pxpipe_skipped("not_installed", json!({})));
    };
    if !body.is_object() {
        return (None, pxpipe_skipped("missing_body", json!({})));
    }
    if format != CLAUDE {
        return (
            None,
            pxpipe_skipped("unsupported_format", json!({ "detail": format })),
        );
    }

    let started_at = now_ms();
    let original_chars = json_bytes(body);
    let threshold = min_chars
        .filter(|m| *m > 0.0)
        .unwrap_or(PXPIPE_DEFAULT_MIN_CHARS);
    if (original_chars as f64) < threshold {
        return (
            None,
            pxpipe_skipped(
                "below_threshold",
                json!({ "originalChars": original_chars, "threshold": threshold }),
            ),
        );
    }

    let budget = timeout_ms
        .filter(|t| *t > 0)
        .unwrap_or(PXPIPE_DEFAULT_TIMEOUT_MS);
    let encoded = serde_json::to_vec(body).unwrap_or_default();
    let request = json!({
        "body": encoded,
        "model": model,
        "options": { "minCompressChars": threshold },
    });

    // Race the timer; a transform that loses is discarded (input never mutated).
    let result = tokio::select! {
        r = transform(request) => r,
        _ = tokio::time::sleep(Duration::from_millis(budget)) => None,
    };
    let Some(result) = result else {
        return (
            None,
            pxpipe_skipped(
                "timeout",
                json!({ "originalChars": original_chars, "durationMs": now_ms() - started_at }),
            ),
        );
    };
    if result.get("applied").and_then(Value::as_bool) != Some(true) {
        let reason = result
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("passthrough")
            .to_string();
        return (
            None,
            pxpipe_skipped(
                &reason,
                json!({
                    "detail": result.get("detail").cloned().unwrap_or(Value::Null),
                    "originalChars": original_chars,
                    "durationMs": now_ms() - started_at,
                }),
            ),
        );
    }

    // The Node child returns the transformed body as a byte array (IPC-safe).
    let new_body: Value = match result.get("body").and_then(Value::as_array).map(|bytes| {
        bytes
            .iter()
            .filter_map(|b| b.as_u64().map(|n| n as u8))
            .collect::<Vec<u8>>()
    }) {
        Some(bytes) => match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(e) => {
                return (
                    None,
                    pxpipe_skipped(
                        "transform_error",
                        json!({ "detail": e.to_string(), "originalChars": original_chars, "durationMs": now_ms() - started_at }),
                    ),
                )
            }
        },
        None => {
            return (
                None,
                pxpipe_skipped(
                    "transform_error",
                    json!({ "detail": "transform returned no body", "originalChars": original_chars, "durationMs": now_ms() - started_at }),
                ),
            )
        }
    };

    let compressed_body_chars = json_bytes(&new_body);
    let info = result.get("info").cloned().unwrap_or(json!({}));
    let imaged_chars = info
        .get("compressedChars")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    // The transformed body is BIGGER in bytes (base64 PNGs) but cheaper in
    // tokens: images bill by pixels, so the after-estimate is remaining-text
    // tokens + image tokens — never chars/4 of the new body.
    let image_tokens_est = info
        .get("imageTokens")
        .and_then(Value::as_f64)
        .or_else(|| {
            info.get("imagePixels")
                .and_then(Value::as_f64)
                .map(|p| (p / IMAGE_PIXELS_PER_TOKEN).round())
        })
        .unwrap_or_else(|| {
            (info
                .get("imageCount")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
                * FALLBACK_IMAGE_TOKENS)
                .round()
        });
    let tokens_before_est = info
        .get("baselineTokens")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| (original_chars as f64 / EST_CHARS_PER_TOKEN).round());
    let tokens_after_est =
        (((original_chars as f64 - imaged_chars).max(0.0) / EST_CHARS_PER_TOKEN).round())
            + image_tokens_est;
    let tokens_saved_est = (tokens_before_est - tokens_after_est).max(0.0);
    let saved_pct = if tokens_before_est > 0.0 {
        round2(tokens_saved_est / tokens_before_est * 100.0)
    } else {
        0.0
    };
    let summary = json!({
        "applied": true,
        "reason": "applied",
        "originalChars": original_chars,
        "compressedBodyChars": compressed_body_chars,
        "imagedChars": imaged_chars,
        "imageCount": info.get("imageCount").and_then(Value::as_f64).unwrap_or(0.0),
        "imageBytes": info.get("imageBytes").and_then(Value::as_f64).unwrap_or(0.0),
        "tokensBeforeEst": tokens_before_est,
        "tokensAfterEst": tokens_after_est,
        "durationMs": now_ms() - started_at,
        "cacheOwnsControl": result.get("cache").and_then(|c| c.get("ownsCacheControl")).and_then(Value::as_bool) == Some(true),
        "tokensSavedEst": tokens_saved_est,
        "savedPct": saved_pct,
    });
    (Some(new_body), summary)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `formatPxpipeLog(summary)`.
pub fn format_pxpipe_log(summary: Option<&Value>) -> Option<String> {
    let summary = summary?;
    if summary.get("applied").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(format!(
        "imaged {}ch → {} image(s) | est {}→{} tokens (-{}%) | {}ms",
        fmt_num(
            summary
                .get("imagedChars")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
        fmt_num(
            summary
                .get("imageCount")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
        fmt_num(
            summary
                .get("tokensBeforeEst")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
        fmt_num(
            summary
                .get("tokensAfterEst")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
        fmt_num(
            summary
                .get("savedPct")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
        fmt_num(
            summary
                .get("durationMs")
                .and_then(Value::as_f64)
                .unwrap_or(0.0)
        ),
    ))
}

#[cfg(test)]
mod tests {
    include!("token_saver/tests.rs");
}
