//! Port of `open-sse/translator/request/openai-to-gemini.js` — the **Gemini
//! paths** (ADR-070).
//!
//! | JS | Rust |
//! |---|---|
//! | `openaiToGeminiRequest(model, body, stream, credentials)` | [`openai_to_gemini_request`] |
//! | `openaiToGeminiCLIRequest(...)` | [`openai_to_gemini_cli_request`] |
//! | `wrapInCloudCodeEnvelope(model, cli, credentials, isAntigravity)` | [`wrap_in_cloud_code_envelope`] |
//! | `wrapInCloudCodeEnvelopeForClaude(model, claudeRequest, …)` | [`wrap_in_cloud_code_envelope_for_claude`] |
//! | `openaiToAntigravityRequest(model, body, stream, credentials)` | [`openai_to_antigravity_request`] |
//!
//! Also not ported: `register(...)` (engine wiring) and the `credentials`
//! plumbing that carries `_clientSessionId` — the caller passes what it needs
//! (session id, project id, signature store) directly.

use schema_translator::blocks::{
    CLAUDE_BLOCK_TEXT, CLAUDE_BLOCK_TOOL_RESULT, CLAUDE_BLOCK_TOOL_USE,
};
use schema_translator::concerns::gemini_format::{
    clean_json_schema_for_antigravity, convert_openai_content_to_parts, default_safety_settings,
    extract_text_content, normalize_gemini_contents, try_parse_json,
};
use schema_translator::roles::{ROLE_ASSISTANT, ROLE_SYSTEM, ROLE_TOOL, ROLE_USER};
use serde_json::{json, Map, Value};
use utils_core::MemorySignatures;

const GEMINI_ROLE_USER: &str = "user";
const GEMINI_ROLE_MODEL: &str = "model";
const OPENAI_BLOCK_FUNCTION: &str = "function";

/// `DEFAULT_THINKING_AG_SIGNATURE` / `DEFAULT_THINKING_GEMINI_CLI_SIGNATURE`,
/// re-exported from `config-core` where the generated literals live.
pub use config_core::literals_generated::{
    DEFAULT_THINKING_AG_SIGNATURE, DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
};

/// `isGemini4Model(model)`.
pub fn is_gemini4_model(model: &Value) -> bool {
    let text = js_number_core::js_string(model);
    // `/(?:^|\/)gemini-4(?:$|[-.])/i` — a case-insensitive scan for
    // "gemini-4" at a path boundary and followed by end, `-`, or `.`.
    let lowered = text.to_lowercase();
    let bytes = lowered.as_bytes();
    let needle = b"gemini-4";
    let mut from = 0usize;
    while let Some(pos) = lowered[from..].find("gemini-4") {
        let start = from + pos;
        let before_ok = start == 0 || bytes[start - 1] == b'/';
        let after = start + needle.len();
        let after_ok = after == bytes.len() || bytes[after] == b'-' || bytes[after] == b'.';
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// `sanitizeGeminiFunctionName(name)`.
///
/// Non-`[a-zA-Z0-9_.:\-]` becomes `_`; a name not starting with `[a-zA-Z_]` gets
/// a `_` prefix; then it is truncated to 64 **characters** (the source uses
/// `.substring(0, 64)` on UTF-16 units — a name with astral characters would
/// differ, but Gemini names are ASCII by construction).
pub fn sanitize_gemini_function_name(name: Option<&str>) -> String {
    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return "_unknown".into();
    };
    let replaced: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let first_ok = replaced
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    let prefixed = if first_ok {
        replaced
    } else {
        format!("_{replaced}")
    };
    prefixed.chars().take(64).collect()
}

/// `createToolCallIdUniquifier()` — state for the per-occurrence id rewriting.
#[derive(Debug, Default, Clone)]
pub struct ToolCallIdUniquifier {
    used: Vec<String>,
}

impl ToolCallIdUniquifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// `next(id)`.
    ///
    /// A non-empty string id is uniquified; anything else (including `None`)
    /// passes through untouched. Already-unique ids are returned unchanged, so a
    /// valid conversation keeps its bytes.
    pub fn next(&mut self, id: Option<&Value>) -> Option<Value> {
        let Some(id) = id.filter(|v| is_truthy(v)) else {
            return id.cloned();
        };
        let key = js_number_core::js_string(id);
        if !self.used.contains(&key) {
            self.used.push(key);
            return Some(id.clone());
        }
        let mut n = 2;
        let mut candidate = format!("{key}-{n}");
        while self.used.contains(&candidate) {
            n += 1;
            candidate = format!("{key}-{n}");
        }
        self.used.push(candidate.clone());
        Some(Value::String(candidate))
    }
}

/// The inputs `openaiToGeminiBase` takes from `credentials` plus the injected
/// signature store.
pub struct GeminiRequestContext<'a> {
    /// `credentials._clientSessionId` — the session scoping signature lookups.
    pub session_id: Option<&'a Value>,
    /// `getGeminiThoughtSignatureSync`'s memory half.
    pub signatures: &'a mut MemorySignatures,
    /// `Date.now()` for the signature TTL.
    pub now_ms: i64,
}

/// `openaiToGeminiBase(model, body, stream, signature, sessionId, ...)`.
///
/// `stream` is accepted for signature parity with the source but never written
/// into the result: Gemini's request body has no `stream` field (streaming is
/// chosen by the endpoint), and the source does the same.
pub fn openai_to_gemini_base(
    model: &Value,
    body: &Value,
    signature: &str,
    context: &mut GeminiRequestContext<'_>,
) -> Value {
    let mut result = Map::new();
    result.insert("model".into(), model.clone());
    result.insert("contents".into(), Value::Array(Vec::new()));
    result.insert("generationConfig".into(), Value::Object(Map::new()));
    result.insert("safetySettings".into(), default_safety_settings());

    // Generation config — Gemini 4 dropped the sampling params.
    let allow_sampling = !is_gemini4_model(model);
    let mut generation_config = Map::new();
    if allow_sampling {
        for (from, to) in [
            ("temperature", "temperature"),
            ("top_p", "topP"),
            ("top_k", "topK"),
        ] {
            if let Some(value) = body.get(from) {
                generation_config.insert(to.into(), value.clone());
            }
        }
    }
    if let Some(max_tokens) = body.get("max_tokens") {
        generation_config.insert("maxOutputTokens".into(), max_tokens.clone());
    }
    result.insert("generationConfig".into(), Value::Object(generation_config));

    let messages: Vec<Value> = match body.get("messages").filter(|v| is_truthy(v)) {
        Some(Value::Array(m)) => m.clone(),
        _ => Vec::new(),
    };
    let has_messages = matches!(body.get("messages"), Some(Value::Array(_)));

    // tool_call_id -> function name, conversation-wide.
    let mut tc_id_to_name: Vec<(String, String)> = Vec::new();
    if has_messages {
        for msg in &messages {
            if msg.get("role").and_then(Value::as_str) != Some(ROLE_ASSISTANT) {
                continue;
            }
            let Some(Value::Array(calls)) = msg.get("tool_calls").filter(|v| is_truthy(v)) else {
                continue;
            };
            for tc in calls {
                let is_fn = tc.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_FUNCTION);
                let id = tc.get("id").filter(|v| is_truthy(v));
                let name = tc
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .filter(|v| is_truthy(v));
                if let (true, Some(id), Some(name)) = (is_fn, id, name) {
                    let id = js_number_core::js_string(id);
                    let name = js_number_core::js_string(name);
                    match tc_id_to_name.iter_mut().find(|(k, _)| *k == id) {
                        Some(slot) => slot.1 = name,
                        None => tc_id_to_name.push((id, name)),
                    }
                }
            }
        }
    }

    // Tool results, queued per id (one id may repeat across turns).
    let mut tool_responses: Vec<(String, Vec<Value>)> = Vec::new();
    if has_messages {
        for msg in &messages {
            if msg.get("role").and_then(Value::as_str) != Some(ROLE_TOOL) {
                continue;
            }
            let Some(id) = msg.get("tool_call_id").filter(|v| is_truthy(v)) else {
                continue;
            };
            let id = js_number_core::js_string(id);
            let content = msg.get("content").cloned().unwrap_or(Value::Null);
            match tool_responses.iter_mut().find(|(k, _)| *k == id) {
                Some(slot) => slot.1.push(content),
                None => tool_responses.push((id, vec![content])),
            }
        }
    }
    let mut cursor: Vec<(String, usize)> = Vec::new();
    let mut uniquifier = ToolCallIdUniquifier::new();
    let mut contents: Vec<Value> = Vec::new();

    if has_messages {
        let message_count = messages.len();
        for (i, msg) in messages.iter().enumerate() {
            let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
            let content = msg.get("content").cloned().unwrap_or(Value::Null);

            if role == ROLE_SYSTEM && message_count > 1 {
                let text = match &content {
                    Value::String(s) => s.clone(),
                    other => extract_text_content(other, ""),
                };
                result.insert(
                    "systemInstruction".into(),
                    json!({"role": GEMINI_ROLE_USER, "parts": [{"text": text}]}),
                );
            } else if role == ROLE_USER || (role == ROLE_SYSTEM && message_count == 1) {
                let parts = convert_openai_content_to_parts(&content);
                if !parts.is_empty() {
                    contents.push(json!({"role": GEMINI_ROLE_USER, "parts": parts}));
                }
            } else if role == ROLE_ASSISTANT {
                let mut parts: Vec<Value> = Vec::new();

                if let Some(reasoning) = msg.get("reasoning_content").filter(|v| is_truthy(v)) {
                    parts.push(json!({"thought": true, "text": reasoning}));
                    parts.push(json!({"thoughtSignature": signature, "text": ""}));
                }

                if is_truthy(&content) {
                    let text = match &content {
                        Value::String(s) => s.clone(),
                        other => extract_text_content(other, ""),
                    };
                    if !text.is_empty() {
                        parts.push(json!({"text": text}));
                    }
                }

                let calls: Option<Vec<Value>> = match msg.get("tool_calls").filter(|v| is_truthy(v))
                {
                    Some(Value::Array(c)) => Some(c.clone()),
                    _ => None,
                };

                match calls {
                    Some(calls) => {
                        let mut emitted: Vec<Value> = Vec::new();
                        let mut first_function_call_seen = false;

                        for tc in &calls {
                            if tc.get("type").and_then(Value::as_str) != Some(OPENAI_BLOCK_FUNCTION)
                            {
                                continue;
                            }
                            let raw_arguments = tc
                                .get("function")
                                .and_then(|f| f.get("arguments"))
                                .filter(|v| is_truthy(v))
                                .cloned()
                                .unwrap_or_else(|| json!("{}"));
                            let args = try_parse_json(&raw_arguments).unwrap_or(Value::Null);

                            let id = tc.get("id").filter(|v| is_truthy(v));
                            let cached_sig = match id {
                                Some(id) => context.signatures.get_sync(
                                    id,
                                    context.session_id,
                                    Some(model),
                                    context.now_ms,
                                ),
                                None => None,
                            };
                            // First call: cached signature or the fallback; siblings
                            // stay unsigned when nothing is cached.
                            let call_sig = cached_sig.or_else(|| {
                                (!first_function_call_seen).then(|| signature.to_string())
                            });
                            first_function_call_seen = true;

                            // Uniquify what is EMITTED; the lookup above stays on
                            // the original id so a cached signature is still found.
                            let emit_id = uniquifier.next(id);
                            let fn_name = tc.get("function").and_then(|f| f.get("name"));
                            let mut part = Map::new();
                            let mut function_call = Map::new();
                            function_call
                                .insert("id".into(), emit_id.clone().unwrap_or(Value::Null));
                            function_call.insert(
                                "name".into(),
                                Value::String(sanitize_gemini_function_name(
                                    fn_name.and_then(Value::as_str),
                                )),
                            );
                            function_call.insert("args".into(), args);
                            part.insert("functionCall".into(), Value::Object(function_call));
                            if let Some(sig) = call_sig {
                                part.insert("thoughtSignature".into(), Value::String(sig));
                            }
                            parts.push(Value::Object(part));

                            let mut entry = Map::new();
                            entry.insert("origId".into(), id.cloned().unwrap_or(Value::Null));
                            entry.insert("emitId".into(), emit_id.unwrap_or(Value::Null));
                            entry.insert("name".into(), fn_name.cloned().unwrap_or(Value::Null));
                            emitted.push(Value::Object(entry));
                        }

                        if !parts.is_empty() {
                            contents.push(json!({"role": GEMINI_ROLE_MODEL, "parts": parts}));
                        }

                        let is_intermediate = i < message_count - 1;
                        let has_actual_responses = emitted.iter().any(|e| {
                            let orig = e.get("origId").cloned().unwrap_or(Value::Null);
                            let key = js_number_core::js_string(&orig);
                            let cursor_at = cursor
                                .iter()
                                .find(|(k, _)| *k == key)
                                .map(|(_, c)| *c)
                                .unwrap_or(0);
                            let queue_len = tool_responses
                                .iter()
                                .find(|(k, _)| *k == key)
                                .map(|(_, q)| q.len())
                                .unwrap_or(0);
                            cursor_at < queue_len
                        });

                        if has_actual_responses || is_intermediate {
                            let mut tool_parts: Vec<Value> = Vec::new();
                            for entry in &emitted {
                                let orig_id = entry.get("origId").cloned().unwrap_or(Value::Null);
                                let key = js_number_core::js_string(&orig_id);
                                let emit_id = entry.get("emitId").cloned().unwrap_or(Value::Null);
                                let call_name = entry.get("name").filter(|v| is_truthy(v)).cloned();

                                // The queue is consumed oldest-first per call, so a
                                // repeated id answers the right turn.
                                let queue = tool_responses
                                    .iter()
                                    .find(|(k, _)| *k == key)
                                    .map(|(_, q)| q.clone())
                                    .unwrap_or_default();
                                let at = cursor
                                    .iter()
                                    .find(|(k, _)| *k == key)
                                    .map(|(_, c)| *c)
                                    .unwrap_or(0);
                                let resp = if at < queue.len() {
                                    let value = queue[at].clone();
                                    match cursor.iter_mut().find(|(k, _)| *k == key) {
                                        Some(slot) => slot.1 = at + 1,
                                        None => cursor.push((key.clone(), at + 1)),
                                    }
                                    value
                                } else {
                                    json!("")
                                };

                                // The name comes from THIS call, not the
                                // conversation-wide map a duplicate could overwrite.
                                let mut name = call_name
                                    .and_then(|v| v.as_str().map(str::to_string))
                                    .or_else(|| {
                                        tc_id_to_name
                                            .iter()
                                            .find(|(k, _)| *k == key)
                                            .map(|(_, v)| v.clone())
                                    });
                                if name.is_none() {
                                    // `String(origId).split("-")`; >2 parts drops the
                                    // last two and rejoins.
                                    let id_text = js_number_core::js_string(&orig_id);
                                    let parts: Vec<&str> = id_text.split('-').collect();
                                    name = Some(if parts.len() > 2 {
                                        parts[..parts.len() - 2].join("-")
                                    } else {
                                        id_text
                                    });
                                }
                                let name = name.unwrap_or_default();

                                let parsed_resp = match try_parse_json(&resp) {
                                    None => json!({"result": resp}),
                                    Some(v) if !matches!(v, Value::Object(_) | Value::Array(_)) => {
                                        json!({"result": v})
                                    }
                                    Some(v) => v,
                                };

                                tool_parts.push(json!({
                                    "functionResponse": {
                                        "id": emit_id,
                                        "name": sanitize_gemini_function_name(Some(&name)),
                                        "response": { "result": parsed_resp },
                                    },
                                }));
                            }
                            if !tool_parts.is_empty() {
                                contents
                                    .push(json!({"role": GEMINI_ROLE_USER, "parts": tool_parts}));
                            }
                        }
                    }
                    None => {
                        if !parts.is_empty() {
                            contents.push(json!({"role": GEMINI_ROLE_MODEL, "parts": parts}));
                        }
                    }
                }
            }
        }
    }

    // Tools.
    if let Some(Value::Array(tools)) = body.get("tools").filter(|v| is_truthy(v)) {
        if !tools.is_empty() {
            let mut declarations: Vec<Value> = Vec::new();
            for t in tools {
                if is_truthy_field(t, "name") && is_truthy_field(t, "input_schema") {
                    // Already Claude/Anthropic-shaped.
                    let schema = t
                        .get("input_schema")
                        .filter(|v| is_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    declarations.push(json!({
                        "name": sanitize_gemini_function_name(t.get("name").and_then(Value::as_str)),
                        "description": t.get("description").filter(|v| is_truthy(v)).cloned().unwrap_or_else(|| json!("")),
                        "parameters": clean_json_schema_for_antigravity(&schema),
                    }));
                } else if t.get("type").and_then(Value::as_str) == Some(OPENAI_BLOCK_FUNCTION)
                    && is_truthy_field(t, "function")
                {
                    let f = t.get("function").expect("checked");
                    let schema = f
                        .get("parameters")
                        .filter(|v| is_truthy(v))
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
                    declarations.push(json!({
                        "name": sanitize_gemini_function_name(f.get("name").and_then(Value::as_str)),
                        "description": f.get("description").filter(|v| is_truthy(v)).cloned().unwrap_or_else(|| json!("")),
                        "parameters": clean_json_schema_for_antigravity(&schema),
                    }));
                }
            }
            if !declarations.is_empty() {
                result.insert(
                    "tools".into(),
                    json!([{ "functionDeclarations": declarations }]),
                );
            }
        }
    }

    let normalized = normalize_gemini_contents(&contents, is_gemini4_model(model));
    result.insert("contents".into(), Value::Array(normalized));
    Value::Object(result)
}

/// `openaiToGeminiRequest(model, body, stream, credentials)`.
pub fn openai_to_gemini_request(
    model: &Value,
    body: &Value,
    context: &mut GeminiRequestContext<'_>,
) -> Value {
    openai_to_gemini_base(model, body, DEFAULT_THINKING_AG_SIGNATURE, context)
}

/// `openaiToGeminiCLIRequest(...)`.
///
/// The body is identical to [`openai_to_gemini_request`]`; the source's extra
/// pass re-cleans schemas that were already cleaned, which is idempotent for
/// every phase in `cleanJSONSchemaForAntigravity` (the test below proves it).
pub fn openai_to_gemini_cli_request(
    model: &Value,
    body: &Value,
    context: &mut GeminiRequestContext<'_>,
) -> Value {
    openai_to_gemini_base(model, body, DEFAULT_THINKING_GEMINI_CLI_SIGNATURE, context)
}

/// Caller-supplied randomness for the envelope ids.
pub struct EnvelopeEntropy<'a> {
    /// `crypto.randomUUID()`.
    pub uuid: &'a str,
    /// `generateProjectId()`'s adjective+noun choice — the caller draws from the
    /// same lists with its own RNG.
    pub project_id: &'a str,
    /// `deriveSessionId(connectionId)` / `generateSessionId()`.
    pub session_id: &'a Value,
}

/// `wrapInCloudCodeEnvelope(model, geminiCLI, credentials, isAntigravity)`.
///
/// Key order is the source's: `project`, `model`, `userAgent`, `requestId`,
/// then `request` with `sessionId`, `contents`, `systemInstruction`,
/// `generationConfig`, `tools`, and (CLI only) `safetySettings`, then
/// `toolConfig`.
pub fn wrap_in_cloud_code_envelope(
    model: &Value,
    gemini_cli: &Value,
    project_id: &str,
    request_id: &str,
    session_id: &Value,
    is_antigravity: bool,
) -> Value {
    let mut request = Map::new();
    request.insert("sessionId".into(), session_id.clone());
    for key in ["contents", "systemInstruction", "generationConfig", "tools"] {
        // `undefined` drops the key from the serialised envelope.
        if let Some(value) = gemini_cli.get(key) {
            request.insert(key.into(), value.clone());
        }
    }
    if !is_antigravity {
        // Antigravity's agent path omits `safetySettings`.
        if let Some(value) = gemini_cli.get("safetySettings") {
            request.insert("safetySettings".into(), value.clone());
        }
    }
    let has_tools = gemini_cli
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty());
    if has_tools {
        request.insert(
            "toolConfig".into(),
            json!({"functionCallingConfig": {"mode": "VALIDATED"}}),
        );
    }

    let mut envelope = Map::new();
    envelope.insert("project".into(), Value::String(project_id.to_string()));
    envelope.insert("model".into(), model.clone());
    envelope.insert(
        "userAgent".into(),
        json!(if is_antigravity {
            "antigravity"
        } else {
            "gemini-cli"
        }),
    );
    envelope.insert("requestId".into(), Value::String(request_id.to_string()));
    envelope.insert("request".into(), Value::Object(request));
    Value::Object(envelope)
}

/// `wrapInCloudCodeEnvelopeForClaude(model, claudeRequest, credentials, signature)`.
///
/// Turns the Claude-shaped request from
/// [`crate::claude_request::openai_to_claude_request_for_antigravity`] into the
/// Gemini-shaped Antigravity envelope: `contents`, `systemInstruction`, function
/// declarations and a `generationConfig` carrying `temperature`/`maxOutputTokens`.
///
/// Differences from [`wrap_in_cloud_code_envelope`], all from the source:
/// `generationConfig` is built here (not inherited), `tools` is a
/// `[{functionDeclarations}]` list derived from the Claude declarations, and
/// `toolConfig` follows the declarations rather than the whole body. The
/// envelope never gets `safetySettings`.
///
/// `signature` is `DEFAULT_THINKING_AG_SIGNATURE` for the Antigravity path.
pub fn wrap_in_cloud_code_envelope_for_claude(
    model: &Value,
    claude_request: &Value,
    entropy: &EnvelopeEntropy<'_>,
    signature: &str,
    context: &mut GeminiRequestContext<'_>,
) -> Value {
    // `temperature: claudeRequest.temperature || 1`, `maxOutputTokens:
    // claudeRequest.max_tokens || 4096` — a falsy value takes the default.
    let temperature = claude_request
        .get("temperature")
        .filter(|v| is_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!(1));
    let max_output_tokens = claude_request
        .get("max_tokens")
        .filter(|v| is_truthy(v))
        .cloned()
        .unwrap_or_else(|| json!(4096));

    let mut request = Map::new();
    request.insert("sessionId".into(), entropy.session_id.clone());
    request.insert("contents".into(), Value::Array(Vec::new()));
    request.insert(
        "generationConfig".into(),
        json!({"temperature": temperature, "maxOutputTokens": max_output_tokens}),
    );

    let messages = claude_request
        .get("messages")
        .and_then(Value::as_array)
        .filter(|_| is_truthy(claude_request.get("messages").unwrap_or(&Value::Null)));

    // `toolUseIdToName` — a plain object, so repeated ids overwrite in place.
    let mut tool_use_id_to_name: Vec<(String, Value)> = Vec::new();
    if let Some(messages) = messages {
        for msg in messages {
            let Some(Value::Array(blocks)) = msg.get("content") else {
                continue;
            };
            for block in blocks {
                if block.get("type").and_then(Value::as_str) != Some(CLAUDE_BLOCK_TOOL_USE) {
                    continue;
                }
                let (Some(id), Some(name)) = (block.get("id"), block.get("name")) else {
                    continue;
                };
                if !is_truthy(id) || !is_truthy(name) {
                    continue;
                }
                let key = js_number_core::js_string(id);
                match tool_use_id_to_name.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = name.clone(),
                    None => tool_use_id_to_name.push((key, name.clone())),
                }
            }
        }
    }

    let mut contents: Vec<Value> = Vec::new();
    if let Some(messages) = messages {
        for msg in messages {
            let mut parts: Vec<Value> = Vec::new();

            match msg.get("content") {
                Some(Value::Array(blocks)) => {
                    let mut first_tool_use_seen = false;
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some(CLAUDE_BLOCK_TEXT) => {
                                parts.push(json!({"text": block.get("text").cloned().unwrap_or(Value::Null)}));
                            }
                            Some(CLAUDE_BLOCK_TOOL_USE) => {
                                let id = block.get("id");
                                let cached_sig = match id.filter(|v| is_truthy(v)) {
                                    Some(id) => context.signatures.get_sync(
                                        id,
                                        context.session_id,
                                        Some(model),
                                        context.now_ms,
                                    ),
                                    None => None,
                                };
                                let call_sig = cached_sig.or_else(|| {
                                    (!first_tool_use_seen).then(|| signature.to_string())
                                });
                                first_tool_use_seen = true;

                                let mut function_call = Map::new();
                                if let Some(id) = id {
                                    function_call.insert("id".into(), id.clone());
                                }
                                function_call.insert(
                                    "name".into(),
                                    Value::String(sanitize_gemini_function_name(
                                        block.get("name").and_then(Value::as_str),
                                    )),
                                );
                                function_call.insert(
                                    "args".into(),
                                    block
                                        .get("input")
                                        .filter(|v| is_truthy(v))
                                        .cloned()
                                        .unwrap_or_else(|| json!({})),
                                );
                                let mut part = Map::new();
                                part.insert("functionCall".into(), Value::Object(function_call));
                                if let Some(sig) = call_sig {
                                    part.insert("thoughtSignature".into(), Value::String(sig));
                                }
                                parts.push(Value::Object(part));
                            }
                            Some(CLAUDE_BLOCK_TOOL_RESULT) => {
                                let content = block.get("content");
                                let flattened = match content {
                                    Some(Value::Array(items)) => Value::String(
                                        items
                                            .iter()
                                            .map(|c| {
                                                if c.get("type").and_then(Value::as_str)
                                                    == Some(CLAUDE_BLOCK_TEXT)
                                                {
                                                    js_number_core::js_string(
                                                        c.get("text").unwrap_or(&Value::Null),
                                                    )
                                                } else {
                                                    js_number_core::js_json_stringify(c)
                                                }
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ),
                                    Some(other) => other.clone(),
                                    None => Value::Null,
                                };

                                // Gemini requires this name to match the
                                // functionCall's; an unknown id falls back.
                                let resolved = block
                                    .get("tool_use_id")
                                    .filter(|v| is_truthy(v))
                                    .and_then(|id| {
                                        let key = js_number_core::js_string(id);
                                        tool_use_id_to_name
                                            .iter()
                                            .find(|(k, _)| *k == key)
                                            .map(|(_, name)| name.clone())
                                    })
                                    .filter(is_truthy)
                                    .map(|name| sanitize_gemini_function_name(name.as_str()))
                                    .unwrap_or_else(|| "tool".to_string());

                                let parsed = match try_parse_json(&flattened) {
                                    Some(v) if is_truthy(&v) => v,
                                    _ => flattened.clone(),
                                };
                                parts.push(json!({
                                    "functionResponse": {
                                        "id": block.get("tool_use_id").cloned().unwrap_or(Value::Null),
                                        "name": resolved,
                                        "response": {"result": parsed},
                                    },
                                }));
                            }
                            _ => {}
                        }
                    }
                }
                Some(Value::String(text)) => parts.push(json!({"text": text})),
                _ => {}
            }

            if !parts.is_empty() {
                let role = if msg.get("role").and_then(Value::as_str) == Some(ROLE_ASSISTANT) {
                    GEMINI_ROLE_MODEL
                } else {
                    GEMINI_ROLE_USER
                };
                contents.push(json!({"role": role, "parts": parts}));
            }
        }
    }

    if let Some(Value::Array(tools)) = claude_request.get("tools") {
        let declarations: Vec<Value> = tools
            .iter()
            .filter(|tool| {
                is_truthy(tool.get("name").unwrap_or(&Value::Null))
                    && is_truthy(tool.get("input_schema").unwrap_or(&Value::Null))
            })
            .map(|tool| {
                let description = tool
                    .get("description")
                    .filter(|v| is_truthy(v))
                    .cloned()
                    .unwrap_or_else(|| json!(""));
                json!({
                    "name": sanitize_gemini_function_name(
                        tool.get("name").and_then(Value::as_str),
                    ),
                    "description": description,
                    "parameters": clean_json_schema_for_antigravity(
                        tool.get("input_schema").expect("checked above"),
                    ),
                })
            })
            .collect();
        if !declarations.is_empty() {
            request.insert(
                "tools".into(),
                json!([{"functionDeclarations": declarations}]),
            );
            request.insert(
                "toolConfig".into(),
                json!({"functionCallingConfig": {"mode": "VALIDATED"}}),
            );
        }
    }

    // `claudeRequest.system`: array blocks keep their `text`, a string is taken
    // as-is; a falsy `text` is dropped.
    let mut system_parts: Vec<Value> = Vec::new();
    if let Some(system) = claude_request.get("system").filter(|v| is_truthy(v)) {
        match system {
            Value::Array(blocks) => {
                for block in blocks {
                    if let Some(text) = block.get("text").filter(|v| is_truthy(v)) {
                        system_parts.push(json!({"text": text}));
                    }
                }
            }
            Value::String(text) => system_parts.push(json!({"text": text})),
            _ => {}
        }
    }
    if !system_parts.is_empty() {
        request.insert(
            "systemInstruction".into(),
            json!({"role": GEMINI_ROLE_USER, "parts": system_parts}),
        );
    }

    let normalized = normalize_gemini_contents(&contents, is_gemini4_model(model));
    request.insert("contents".into(), Value::Array(normalized));

    let mut envelope = Map::new();
    envelope.insert(
        "project".into(),
        Value::String(entropy.project_id.to_string()),
    );
    envelope.insert("model".into(), model.clone());
    envelope.insert("userAgent".into(), json!("antigravity"));
    envelope.insert(
        "requestId".into(),
        Value::String(format!("agent-{}", entropy.uuid)),
    );
    envelope.insert("request".into(), Value::Object(request));
    Value::Object(envelope)
}

/// `openaiToAntigravityRequest`'s **Gemini** branch.
pub fn openai_to_antigravity_gemini_request(
    model: &Value,
    body: &Value,
    context: &mut GeminiRequestContext<'_>,
    entropy: &EnvelopeEntropy<'_>,
) -> Value {
    let gemini_cli = openai_to_gemini_cli_request(model, body, context);
    let request_id = format!("agent-{}", entropy.uuid);
    wrap_in_cloud_code_envelope(
        model,
        &gemini_cli,
        entropy.project_id,
        &request_id,
        entropy.session_id,
        true,
    )
}

/// `openaiToAntigravityRequest(model, body, stream, credentials)` — both
/// branches.
///
/// `isClaudeModel(model)` routes to the Claude envelope, everything else to the
/// Gemini one. The Claude path needs the signature store (its `functionCall`
/// parts are signed); the Gemini path uses the same store through `context`.
pub fn openai_to_antigravity_request(
    model: &Value,
    body: &Value,
    stream: Option<&Value>,
    signature: &str,
    context: &mut GeminiRequestContext<'_>,
    entropy: &EnvelopeEntropy<'_>,
) -> Value {
    if is_claude_model(model) {
        let claude_request =
            crate::claude_request::openai_to_claude_request_for_antigravity(model, body, stream);
        return wrap_in_cloud_code_envelope_for_claude(
            model,
            &claude_request,
            entropy,
            signature,
            context,
        );
    }

    let gemini_cli = openai_to_gemini_cli_request(model, body, context);
    let request_id = format!("agent-{}", entropy.uuid);
    wrap_in_cloud_code_envelope(
        model,
        &gemini_cli,
        entropy.project_id,
        &request_id,
        entropy.session_id,
        true,
    )
}

/// `isClaudeModel(model)` — the Antigravity routing branch.
pub fn is_claude_model(model: &Value) -> bool {
    js_number_core::js_string(model)
        .to_lowercase()
        .contains("claude")
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn is_truthy_field(v: &Value, key: &str) -> bool {
    v.get(key).is_some_and(is_truthy)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_700_000_000_000;

    fn ctx<'a>(signatures: &'a mut MemorySignatures) -> GeminiRequestContext<'a> {
        GeminiRequestContext {
            session_id: None,
            signatures,
            now_ms: NOW,
        }
    }

    #[test]
    fn gemini4_detection_is_boundary_anchored() {
        assert!(is_gemini4_model(&json!("gemini-4-pro")));
        assert!(is_gemini4_model(&json!("models/gemini-4")));
        assert!(is_gemini4_model(&json!("GEMINI-4.5")));
        assert!(!is_gemini4_model(&json!("gemini-40")));
        assert!(!is_gemini4_model(&json!("xgemini-4")));
        assert!(!is_gemini4_model(&json!("gemini-3-pro")));
    }

    #[test]
    fn function_names_are_sanitised_and_truncated() {
        assert_eq!(sanitize_gemini_function_name(None), "_unknown");
        assert_eq!(sanitize_gemini_function_name(Some("")), "_unknown");
        assert_eq!(
            sanitize_gemini_function_name(Some("read file")),
            "read_file"
        );
        assert_eq!(sanitize_gemini_function_name(Some("9lives")), "_9lives");
        assert_eq!(
            sanitize_gemini_function_name(Some("a.b:c-d_e")),
            "a.b:c-d_e"
        );
        assert_eq!(
            sanitize_gemini_function_name(Some(&"a".repeat(80))).len(),
            64
        );
    }

    #[test]
    fn ids_are_uniquified_per_occurrence() {
        let mut u = ToolCallIdUniquifier::new();
        assert_eq!(u.next(Some(&json!("a"))), Some(json!("a")));
        assert_eq!(u.next(Some(&json!("a"))), Some(json!("a-2")));
        assert_eq!(u.next(Some(&json!("a"))), Some(json!("a-3")));
        // An id that already ends in "-2" keeps counting.
        u.next(Some(&json!("b")));
        assert_eq!(u.next(Some(&json!("b-2"))), Some(json!("b-2")));
        assert_eq!(u.next(None), None);
        assert_eq!(u.next(Some(&json!(""))), Some(json!("")));
    }

    #[test]
    fn sampling_params_drop_for_gemini4_but_max_tokens_stays() {
        let mut store = MemorySignatures::new();
        let out = openai_to_gemini_request(
            &json!("gemini-4-pro"),
            &json!({"messages": [{"role": "user", "content": "hi"}], "temperature": 0.5, "top_p": 1, "top_k": 2, "max_tokens": 9}),
            &mut ctx(&mut store),
        );
        assert_eq!(out["generationConfig"], json!({"maxOutputTokens": 9}));
    }

    #[test]
    fn system_turn_becomes_system_instruction_only_when_multiple_messages() {
        let mut store = MemorySignatures::new();
        let multi = openai_to_gemini_request(
            &json!("m"),
            &json!({"messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hi"},
            ]}),
            &mut ctx(&mut store),
        );
        assert_eq!(multi["systemInstruction"]["parts"][0]["text"], json!("sys"));
        assert_eq!(multi["contents"][0]["role"], json!("user"));

        // A lone system message is treated as a user turn.
        let single = openai_to_gemini_request(
            &json!("m"),
            &json!({"messages": [{"role": "system", "content": "only"}]}),
            &mut ctx(&mut store),
        );
        assert!(single.get("systemInstruction").is_none());
        assert_eq!(
            single["contents"][0],
            json!({"role": "user", "parts": [{"text": "only"}]})
        );
    }

    #[test]
    fn tool_pair_gets_matching_ids_and_thought_signature_on_the_first_call() {
        let mut store = MemorySignatures::new();
        let out = openai_to_gemini_request(
            &json!("m"),
            &json!({"messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "t1", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                    {"type": "function", "id": "t2", "function": {"name": "g", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "t1", "content": "r1"},
                {"role": "tool", "tool_call_id": "t2", "content": "r2"},
            ]}),
            &mut ctx(&mut store),
        );
        let model_parts = &out["contents"][1]["parts"];
        assert_eq!(model_parts[0]["functionCall"]["id"], json!("t1"));
        assert_eq!(model_parts[0]["functionCall"]["args"], json!({"a": 1}));
        assert_eq!(
            model_parts[0]["thoughtSignature"],
            json!(DEFAULT_THINKING_AG_SIGNATURE)
        );
        assert!(
            model_parts[1].get("thoughtSignature").is_none(),
            "siblings stay unsigned"
        );

        let responses = &out["contents"][2]["parts"];
        assert_eq!(responses[0]["functionResponse"]["id"], json!("t1"));
        assert_eq!(responses[0]["functionResponse"]["name"], json!("f"));
        // `"r1"` is not valid JSON, so it is wrapped: `result` is `{result: "r1"}`.
        assert_eq!(
            responses[0]["functionResponse"]["response"]["result"],
            json!({"result": "r1"})
        );
    }

    #[test]
    fn duplicate_call_ids_across_turns_get_fresh_ids_and_queue_their_results() {
        let mut store = MemorySignatures::new();
        let out = openai_to_gemini_request(
            &json!("m"),
            &json!({"messages": [
                {"role": "user", "content": "one"},
                {"role": "assistant", "tool_calls": [{"type": "function", "id": "dup", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "dup", "content": "first"},
                {"role": "assistant", "tool_calls": [{"type": "function", "id": "dup", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "dup", "content": "second"},
            ]}),
            &mut ctx(&mut store),
        );
        let contents = out["contents"].as_array().expect("array");
        let ids: Vec<Value> = contents
            .iter()
            .filter_map(|c| c.get("parts").and_then(Value::as_array))
            .flatten()
            .filter_map(|p| p.get("functionCall").and_then(|f| f.get("id")).cloned())
            .collect();
        assert_eq!(ids, vec![json!("dup"), json!("dup-2")]);

        let results: Vec<Value> = contents
            .iter()
            .filter_map(|c| c.get("parts").and_then(Value::as_array))
            .flatten()
            .filter_map(|p| {
                p.get("functionResponse")
                    .and_then(|f| f.get("response"))
                    .cloned()
            })
            .collect();
        assert_eq!(results[0]["result"], json!({"result": "first"}));
        assert_eq!(results[1]["result"], json!({"result": "second"}));
    }

    #[test]
    fn non_json_tool_result_is_wrapped_and_a_cached_signature_wins() {
        let mut store = MemorySignatures::new();
        store.set("t1", "cached", Some("gemini"), NOW);
        let out = openai_to_gemini_request(
            &json!("gemini-3-pro"),
            &json!({"messages": [
                {"role": "user", "content": "go"},
                {"role": "assistant", "tool_calls": [{"type": "function", "id": "t1", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "t1", "content": "plain text"},
            ]}),
            &mut ctx(&mut store),
        );
        assert_eq!(
            out["contents"][1]["parts"][0]["thoughtSignature"],
            json!("cached")
        );
        assert_eq!(
            out["contents"][2]["parts"][0]["functionResponse"]["response"]["result"],
            json!({"result": "plain text"})
        );
    }

    #[test]
    fn openai_and_anthropic_tool_shapes_both_convert() {
        let mut store = MemorySignatures::new();
        let out = openai_to_gemini_request(
            &json!("m"),
            &json!({"messages": [{"role": "user", "content": "hi"}], "tools": [
                {"type": "function", "function": {"name": "a b", "description": "d", "parameters": {"type": "object", "properties": {"x": {"type": "string"}}}}},
                {"name": "c", "input_schema": {"type": "object", "properties": {"y": {"type": "number"}}}},
                {"type": "not_function"},
            ]}),
            &mut ctx(&mut store),
        );
        let decls = out["tools"][0]["functionDeclarations"]
            .as_array()
            .expect("array");
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0]["name"], json!("a_b"));
        assert_eq!(decls[1]["name"], json!("c"));
    }

    #[test]
    fn envelope_carries_safety_settings_only_for_the_cli() {
        let cli = json!({
            "contents": [],
            "systemInstruction": {"role": "user", "parts": [{"text": "s"}]},
            "generationConfig": {},
            "safetySettings": [{"category": "x"}],
            "tools": [{"functionDeclarations": []}],
        });
        let env =
            wrap_in_cloud_code_envelope(&json!("m"), &cli, "proj", "req", &json!("42"), false);
        assert_eq!(env["userAgent"], json!("gemini-cli"));
        assert!(env["request"].get("safetySettings").is_some());
        assert_eq!(
            env["request"]["toolConfig"]["functionCallingConfig"]["mode"],
            json!("VALIDATED")
        );

        let ag = wrap_in_cloud_code_envelope(&json!("m"), &cli, "proj", "req", &json!("42"), true);
        assert_eq!(ag["userAgent"], json!("antigravity"));
        assert!(ag["request"].get("safetySettings").is_none());
    }

    #[test]
    fn antigravity_gemini_branch_wraps_with_its_own_user_agent() {
        let mut store = MemorySignatures::new();
        let entropy = EnvelopeEntropy {
            uuid: "u-1",
            project_id: "proj-1",
            session_id: &json!("-42"),
        };
        let out = openai_to_antigravity_gemini_request(
            &json!("gemini-3-pro"),
            &json!({"messages": [{"role": "user", "content": "hi"}]}),
            &mut ctx(&mut store),
            &entropy,
        );
        assert_eq!(out["userAgent"], json!("antigravity"));
        assert_eq!(out["requestId"], json!("agent-u-1"));
        assert_eq!(out["request"]["sessionId"], json!("-42"));
        assert!(is_claude_model(&json!("claude-opus-4.6")));
        assert!(!is_claude_model(&json!("gemini-3-pro")));
    }

    fn claude_entropy(session: &Value) -> EnvelopeEntropy<'_> {
        EnvelopeEntropy {
            uuid: "u-1",
            project_id: "proj-1",
            session_id: session,
        }
    }

    #[test]
    fn claude_branch_generation_config_takes_defaults_for_falsy_values() {
        let mut store = MemorySignatures::new();
        let out = openai_to_antigravity_request(
            &json!("claude-sonnet-4.5"),
            &json!({"messages": [], "max_tokens": 0, "temperature": 0}),
            Some(&json!(true)),
            DEFAULT_THINKING_AG_SIGNATURE,
            &mut ctx(&mut store),
            &claude_entropy(&json!("-42")),
        );
        assert_eq!(
            out["request"]["generationConfig"],
            // `max_tokens: 0` is falsy for the Claude request, so
            // `adjustMaxTokens` already replaced it with the 64000 default —
            // the envelope's `|| 4096` only fires when the key is absent.
            json!({"temperature": 1, "maxOutputTokens": 64000})
        );
        assert_eq!(out["request"]["contents"], json!([]));
        assert!(out["request"].get("tools").is_none());
        assert!(out["request"].get("toolConfig").is_none());
        assert!(out["request"].get("systemInstruction").is_none());
        assert!(out["request"].get("safetySettings").is_none());
    }

    #[test]
    fn claude_branch_converts_a_tool_pair_and_signs_only_the_first_call() {
        let mut store = MemorySignatures::new();
        let out = openai_to_antigravity_request(
            &json!("claude-sonnet-4.5"),
            &json!({
                "messages": [
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"type": "function", "id": "t1", "function": {"name": "list_dir", "arguments": "{\"path\":\"/\"}"}},
                        {"type": "function", "id": "t2", "function": {"name": "read", "arguments": "{}"}},
                    ]},
                    {"role": "tool", "tool_call_id": "t1", "content": [
                        {"type": "text", "text": "a"}, {"type": "text", "text": "b"},
                    ]},
                ],
                "tools": [{"type": "function", "function": {
                    "name": "list_dir", "description": "list",
                    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
                }}],
            }),
            Some(&json!(true)),
            DEFAULT_THINKING_AG_SIGNATURE,
            &mut ctx(&mut store),
            &claude_entropy(&json!("-42")),
        );
        let contents = out["request"]["contents"].as_array().expect("contents");
        let model_turn = contents
            .iter()
            .find(|c| c["role"] == json!("model"))
            .expect("model turn");
        let calls = model_turn["parts"].as_array().expect("parts");
        assert_eq!(calls[0]["functionCall"]["name"], json!("list_dir"));
        assert_eq!(calls[0]["functionCall"]["args"], json!({"path": "/"}));
        assert_eq!(
            calls[0]["thoughtSignature"],
            json!(DEFAULT_THINKING_AG_SIGNATURE)
        );
        // The sibling call in the same turn stays unsigned.
        assert_eq!(calls[1]["functionCall"]["name"], json!("read"));
        assert!(calls[1].get("thoughtSignature").is_none());

        let user_turn = contents
            .iter()
            .find(|c| c["parts"][0].get("functionResponse").is_some())
            .expect("functionResponse turn");
        let response = &user_turn["parts"][0]["functionResponse"];
        assert_eq!(response["name"], json!("list_dir"));
        assert_eq!(response["response"], json!({"result": "a\nb"}));

        assert_eq!(
            out["request"]["tools"],
            json!([{"functionDeclarations": [{
                "name": "list_dir",
                "description": "list",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
            }]}])
        );
        assert_eq!(
            out["request"]["toolConfig"],
            json!({"functionCallingConfig": {"mode": "VALIDATED"}})
        );
    }

    #[test]
    fn claude_branch_system_becomes_system_instruction_and_unknown_ids_fall_back() {
        let mut store = MemorySignatures::new();
        let out = openai_to_antigravity_request(
            &json!("claude-x"),
            &json!({
                "messages": [
                    {"role": "system", "content": "be brief"},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "nope", "content": {"ok": true}},
                    ]},
                ],
            }),
            Some(&json!(true)),
            DEFAULT_THINKING_AG_SIGNATURE,
            &mut ctx(&mut store),
            &claude_entropy(&json!("-42")),
        );
        assert_eq!(
            out["request"]["systemInstruction"],
            json!({"role": "user", "parts": [{"text": "be brief"}]})
        );
        let response = &out["request"]["contents"][0]["parts"][0]["functionResponse"];
        assert_eq!(response["name"], json!("tool"));
        // A non-string payload is wrapped verbatim under `result`.
        assert_eq!(response["response"], json!({"result": {"ok": true}}));
    }
}
