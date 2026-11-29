//! `open-sse/executors/opencode.js` — the pure half: session identity and the
//! request-side body shaping of the OpenCode Free lane.
//!
//! # What this covers
//!
//! * `buildUrl` lives in [`crate::url`] because it replaces the default method
//!   outright and every attempt must see it.
//! * The v2 client identity headers (`x-opencode-session` and friends) — the
//!   upstream pairs them and rejects any `x-opencode-request` (v1 only).
//! * The free-tier request fingerprint: the body must carry OpenCode's exact
//!   `read`/`shell` tool definitions and its `<env>` system marker.
//!
//! # What this does not cover
//!
//! The upstream free gate also keys on the TLS ClientHello. The source routes
//! through `wreq-js` (BoringSSL, BoringSSL cipher order); this build has no
//! TLS-impersonating transport, so a request built here can still be answered
//! `403 FreeTierError` / `429 FreeUsageLimitError` by the gate. The request is
//! otherwise correct: right endpoint, right shape, right identity.
//!
//! # Security notes
//!
//! The session id is derived from the clock and a per-process random seed; it
//! never embeds a credential and is never logged. The synthetic `Bearer public`
//! token is the provider's own public credential (`accounts::public_credentials`).

use serde_json::{json, Value};

use crate::url::{is_opencode_messages_model, is_opencode_responses_model};

/// `OPENCODE_UA` — v2 shape `opencode/<channel>/<version>/<client>`. Upstream
/// rejects the v1 `opencode/1.18.x` form with 403 FreeTierError.
pub const OPENCODE_UA: &str = "opencode/latest/2.0.26/cli";
const OPENCODE_CLIENT: &str = "cli";

/// `/^opencode\/[a-z0-9-]+\/(\d+)\.\d+\.\d+\/[a-z0-9-]+$/i` with major >= 2.
///
/// A downstream client already speaking v2 keeps its own `User-Agent`; anything
/// else is replaced by [`OPENCODE_UA`].
pub fn has_valid_opencode_version(ua: &str) -> bool {
    let mut parts = ua.split('/');
    if parts.next() != Some("opencode") {
        return false;
    }
    let Some(channel) = parts.next() else {
        return false;
    };
    let Some(version) = parts.next() else {
        return false;
    };
    let Some(client) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    if channel.is_empty() || client.is_empty() {
        return false;
    }
    if !channel
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    if !client
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    let mut numbers = version.split('.');
    let (Some(major), Some(minor), Some(patch), None) = (
        numbers.next(),
        numbers.next(),
        numbers.next(),
        numbers.next(),
    ) else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(major) || !digits(minor) || !digits(patch) {
        return false;
    }
    major.parse::<u64>().is_ok_and(|n| n >= 2)
}

/// `OPENCODE_SESSION_RE` — `^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$`.
pub fn is_opencode_session_id(value: &str) -> bool {
    let Some(rest) = value.strip_prefix("ses_") else {
        return false;
    };
    if rest.len() != 26 {
        return false;
    }
    rest[..12]
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && rest[12..].bytes().all(|b| b.is_ascii_alphanumeric())
}

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const SESSION_PREFIX_MASK: u64 = (1 << 48) - 1;

/// `descendingTimeHex(time, counter)` — the CLI encodes `~(time * 0x1000 + n)`
/// in the low 48 bits of the prefix and the upstream decodes it. A counter far
/// from zero is itself a rejection reason, so callers keep it small.
pub fn descending_time_hex(now_ms: u64, counter: u64) -> String {
    let value = !(now_ms.wrapping_mul(0x1000).wrapping_add(counter)) & SESSION_PREFIX_MASK;
    format!("{value:012x}")
}

/// `unstableRandom()` — 14 base62 characters from `bytes`.
pub fn session_random(bytes: &[u8; 14]) -> String {
    bytes
        .iter()
        .map(|b| BASE62[(*b as usize) % 62] as char)
        .collect()
}

/// `generateSessionId(timestamp)` — `ses_` + the descending time hex + 14
/// random base62 characters.
pub fn generate_session_id(now_ms: u64, counter: u64, random: &[u8; 14]) -> String {
    format!(
        "ses_{}{}",
        descending_time_hex(now_ms, counter),
        session_random(random)
    )
}

/// `prepareRequestCredentials(...)` — the session the request goes out with.
///
/// Priority: a downstream `x-opencode-session` that already matches the native
/// shape wins untouched; otherwise a stable session is minted per connection so
/// the free quota is accounted the way the real CLI accounts it.
pub fn resolve_session_id(credentials: &Value, raw_session_header: Option<&str>) -> String {
    if let Some(native) = raw_session_header.filter(|s| is_opencode_session_id(s.trim())) {
        return native.trim().to_string();
    }
    if let Some(existing) = credentials
        .get("__opencodeSession")
        .and_then(Value::as_str)
        .filter(|s| is_opencode_session_id(s))
    {
        return existing.to_string();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut random = [0u8; 14];
    if let Ok(mut file) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = file.read_exact(&mut random);
    }
    generate_session_id(now, 1, &random)
}

/// The v2 identity headers `buildHeaders` writes, in its order.
pub fn build_opencode_headers(
    session: &str,
    downstream_ua: &str,
    stream: bool,
    url: &str,
) -> Vec<(String, String)> {
    let ua = if has_valid_opencode_version(downstream_ua) {
        downstream_ua.to_string()
    } else {
        OPENCODE_UA.to_string()
    };
    let mut headers = vec![
        ("Authorization".to_string(), "Bearer public".to_string()),
        ("User-Agent".to_string(), ua),
        ("x-opencode-client".to_string(), OPENCODE_CLIENT.to_string()),
        ("x-opencode-session".to_string(), session.to_string()),
        ("x-opencode-session-id".to_string(), session.to_string()),
        ("x-session-affinity".to_string(), session.to_string()),
        ("x-session-id".to_string(), session.to_string()),
        ("x-opencode-project".to_string(), "global".to_string()),
        (
            "Accept".to_string(),
            if stream { "text/event-stream" } else { "*/*" }.to_string(),
        ),
    ];
    if url.ends_with("/messages") {
        headers.push((
            "anthropic-version".to_string(),
            crate::ANTHROPIC_API_VERSION.to_string(),
        ));
    }
    headers
}

/// `transformRequest`'s Responses-model arm.
fn shape_responses_model(model: &str, body: &mut Value, force_auto_tool_choice: bool) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    if obj.contains_key("tool_choice")
        && obj.get("tool_choice") != Some(&json!("auto"))
        && force_auto_tool_choice
    {
        obj.insert("tool_choice".into(), json!("auto"));
    }
    if let Some(normalized) = codex_normalize_input(obj.get("input")) {
        obj.insert("input".into(), normalized);
    }
    match obj.get("input") {
        Some(Value::Array(items)) if !items.is_empty() => {}
        _ => {
            obj.insert(
                "input".into(),
                json!([{
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "..." }]
                }]),
            );
        }
    }
    if !obj.contains_key("max_output_tokens") {
        if let Some(value) = obj.get("max_completion_tokens").cloned() {
            obj.insert("max_output_tokens".into(), value);
        } else if let Some(value) = obj.get("max_tokens").cloned() {
            obj.insert("max_output_tokens".into(), value);
        }
    }
    obj.remove("max_tokens");
    obj.remove("max_completion_tokens");
    if let Some(effort) = obj
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        let mut reasoning = obj
            .get("reasoning")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(map) = reasoning.as_object_mut() {
            map.insert("effort".into(), json!(effort.to_lowercase().trim()));
            if map.get("summary").is_none() {
                map.insert("summary".into(), json!("auto"));
            }
        }
        obj.insert("reasoning".into(), reasoning);
        obj.remove("reasoning_effort");
    }
    obj.insert("stream".into(), json!(true));
    obj.insert("store".into(), json!(false));
    normalize_responses_tools(obj);
    sanitize_responses_items(obj);
    let _ = model;
}

/// `normalizeResponsesInput` from `openai-responses` (a flat `input` string or
/// an empty array becomes the `...` seed).
fn codex_normalize_input(input: Option<&Value>) -> Option<Value> {
    match input {
        Some(Value::String(s)) => {
            let text = if s.trim().is_empty() {
                "..."
            } else {
                s.as_str()
            };
            Some(json!([{
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }]
            }]))
        }
        Some(Value::Array(items)) if items.is_empty() => Some(json!([{
            "type": "message",
            "role": "user",
            "content": [{ "type": "input_text", "text": "..." }]
        }])),
        Some(Value::Array(_)) => input.cloned(),
        _ => None,
    }
}

/// `normalizeResponsesTools(body)` — flatten to the flat Responses tool shape,
/// drop unnamed entries, and drop a `tool_choice` naming a tool that is gone.
fn normalize_responses_tools(obj: &mut serde_json::Map<String, Value>) {
    let Some(Value::Array(tools)) = obj.get("tools").cloned() else {
        return;
    };
    let mut valid: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    for tool in tools {
        let Some(tool_obj) = tool.as_object() else {
            continue;
        };
        let function = tool_obj
            .get("function")
            .filter(|f| f.is_object())
            .and_then(Value::as_object);
        let raw_name = tool_obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| function.and_then(|f| f.get("name")).and_then(Value::as_str))
            .unwrap_or("")
            .trim();
        if raw_name.is_empty() {
            continue;
        }
        let description = tool_obj
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                function
                    .and_then(|f| f.get("description"))
                    .and_then(Value::as_str)
            });
        let mut parameters = tool_obj
            .get("parameters")
            .filter(|p| p.is_object())
            .cloned()
            .or_else(|| function.and_then(|f| f.get("parameters")).cloned())
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        if parameters.get("type").and_then(Value::as_str) == Some("object")
            && parameters.get("properties").is_none()
        {
            if let Some(map) = parameters.as_object_mut() {
                map.insert("properties".into(), json!({}));
            }
        }
        let name: String = raw_name.chars().take(128).collect();
        let mut flat = serde_json::Map::new();
        flat.insert("type".into(), json!("function"));
        flat.insert("name".into(), json!(name));
        if let Some(d) = description {
            flat.insert("description".into(), json!(d));
        }
        flat.insert("parameters".into(), parameters);
        valid.push(name);
        out.push(Value::Object(flat));
    }
    obj.insert("tools".into(), Value::Array(out));
    if let Some(Value::Object(choice)) = obj.get("tool_choice").cloned() {
        if choice.get("type").and_then(Value::as_str) == Some("function") {
            let name = choice
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if name.is_empty() || !valid.iter().any(|v| v == name) {
                obj.remove("tool_choice");
            }
        }
    }
}

/// `sanitizeResponsesItems(body)` — prior-turn reasoning items cannot be
/// decrypted by the pooled upstream account, so they are dropped entirely.
fn sanitize_responses_items(obj: &mut serde_json::Map<String, Value>) {
    let Some(Value::Array(items)) = obj.get("input").cloned() else {
        return;
    };
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        let Some(mut item_obj) = item.as_object().cloned() else {
            out.push(item);
            continue;
        };
        if item_obj.get("type").and_then(Value::as_str) == Some("reasoning") {
            continue;
        }
        item_obj.remove("encrypted_content");
        item_obj.remove("reasoning_encrypted_content");
        if item_obj.get("type").and_then(Value::as_str) == Some("function_call") {
            let name = item_obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if name.is_empty() {
                continue;
            }
            let name: String = name.chars().take(128).collect();
            item_obj.insert("name".into(), json!(name));
            if let Some(call_id) = item_obj.get("call_id").and_then(Value::as_str) {
                let clamped: String = call_id.chars().take(64).collect();
                item_obj.insert("call_id".into(), json!(clamped));
            }
            if let Some(args) = item_obj.get("arguments") {
                let text = if args.is_string() {
                    args.as_str().unwrap_or("").to_string()
                } else {
                    serde_json::to_string(args).unwrap_or_else(|_| "{}".into())
                };
                item_obj.insert("arguments".into(), json!(text));
            }
            out.push(Value::Object(item_obj));
            continue;
        }
        out.push(Value::Object(item_obj));
    }
    obj.insert("input".into(), Value::Array(out));
}

/// `transformRequest(model, body, stream, credentials)` for `opencode`.
///
/// `env` is the fingerprint prompt's environment (tmp dir, cwd, platform).
pub fn transform_request(
    model: &str,
    body: &Value,
    force_auto_tool_choice: bool,
    env: opencode_fingerprint_core::EnvFingerprint<'_>,
) -> (Value, opencode_fingerprint_core::RenameMap) {
    let mut body = body.clone();
    let Some(obj) = body.as_object_mut() else {
        return (body, Vec::new());
    };
    if obj.get("model").is_none() && !model.is_empty() {
        obj.insert("model".into(), json!(model));
    }
    // Zen rejects non-streaming requests on free models; the handler layer
    // aggregates for a non-streaming client.
    obj.insert("stream".into(), json!(true));

    if is_opencode_responses_model(model) {
        shape_responses_model(model, &mut body, force_auto_tool_choice);
        // The free tier requires the fingerprint tools even when the client
        // already supplied tools; skipping the cloak trips 403 FreeTierError.
        let map = opencode_fingerprint_core::apply_fingerprint_tools(&mut body, true, false, env);
        return (body, map);
    }

    // Chat / Messages lanes: adaptive thinking arrives as `reasoning_effort:
    // "auto"`, which the upstream validates against the plain OpenAI enum.
    if body.get("reasoning_effort").and_then(Value::as_str) == Some("auto") {
        body.as_object_mut().map(|o| o.remove("reasoning_effort"));
    }
    let claude = is_opencode_messages_model(model);
    let map = opencode_fingerprint_core::apply_fingerprint_tools(&mut body, false, claude, env);
    // `injectReasoningContent` (the oracle's last line here) is the generic
    // `transform_request`'s own job: the registry carries `reasoningInject:
    // {scope:"all"}` for this provider and that pass runs on this body next.
    (body, map)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: opencode_fingerprint_core::EnvFingerprint<'_> =
        opencode_fingerprint_core::EnvFingerprint {
            tmp_dir: "/tmp/opencode",
            working_dir: "/work",
            platform: "linux",
        };

    #[test]
    fn session_shape_matches_the_native_regex() {
        let id = generate_session_id(1_800_000_000_000, 1, b"ABCDEFGHIJKLMN");
        assert!(is_opencode_session_id(&id), "{id}");
        assert!(!is_opencode_session_id("ses_short"));
        assert!(!is_opencode_session_id("ses_ABCDEFGHIJKLMNOPQRSTUVWXYZ12"));
        assert!(!is_opencode_session_id("ses_0123456789abcdefABCDEFGHIJKL"));
    }

    #[test]
    fn downstream_v2_user_agent_is_kept() {
        assert!(has_valid_opencode_version("opencode/latest/2.0.26/cli"));
        assert!(has_valid_opencode_version("opencode/beta/3.1.0/tui"));
        assert!(!has_valid_opencode_version("opencode/1.18.31"));
        assert!(!has_valid_opencode_version("opencode/latest/1.2.3/cli"));
        assert!(!has_valid_opencode_version("curl/8.0"));
        assert!(!has_valid_opencode_version("opencode/latest/2.0.26"));
    }

    #[test]
    fn messages_url_gets_anthropic_version() {
        let chat = build_opencode_headers(
            "ses_x",
            "",
            true,
            "https://opencode.ai/inference/v1/chat/completions",
        );
        assert!(!chat.iter().any(|(k, _)| k == "anthropic-version"));
        let messages = build_opencode_headers(
            "ses_x",
            "",
            true,
            "https://opencode.ai/inference/v1/messages",
        );
        assert!(messages.iter().any(|(k, _)| k == "anthropic-version"));
        assert!(chat
            .iter()
            .any(|(k, v)| k == "x-opencode-session" && v == "ses_x"));
    }

    #[test]
    fn chat_lane_gets_the_fingerprint_tools_and_env_marker() {
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "max_tokens": 16,
        });
        let (out, _) = transform_request("big-pickle", &body, false, ENV);
        assert_eq!(out["stream"], json!(true));
        let names: Vec<&str> = out["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t.pointer("/function/name").and_then(Value::as_str))
            .collect();
        assert!(names.contains(&"read"), "{names:?}");
        assert!(names.contains(&"shell"), "{names:?}");
        let system = out["messages"]
            .as_array()
            .expect("messages")
            .iter()
            .find(|m| m.get("role").and_then(Value::as_str) == Some("system"))
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("");
        assert!(
            system.contains(opencode_fingerprint_core::ENV_TAG),
            "{system}"
        );
    }

    #[test]
    fn responses_lane_moves_the_output_cap_and_forces_store_false() {
        let body = json!({
            "input": "hello",
            "max_tokens": 64,
            "messages": [],
        });
        let (out, _) = transform_request("muse-spark-1.3-contributor-free", &body, true, ENV);
        assert_eq!(out["max_output_tokens"], json!(64));
        assert!(out.get("max_tokens").is_none());
        assert_eq!(out["store"], json!(false));
        assert_eq!(out["stream"], json!(true));
        assert!(out["input"].is_array());
    }

    #[test]
    fn adaptive_reasoning_effort_is_dropped_on_the_chat_lane() {
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "reasoning_effort": "auto",
        });
        let (out, _) = transform_request("big-pickle", &body, false, ENV);
        assert!(out.get("reasoning_effort").is_none());
    }
}
