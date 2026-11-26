//! Port of `open-sse/utils/sessionManager.js` (ADR-060).
//!
//! Session ids give upstream prompt caching a stable conversation key. Three
//! parts:
//!
//! 1. **Pure decision functions** — [`extract_client_session_id`],
//!    [`to_numeric_session_id`], [`accumulate_assistant_text`], and the public
//!    [`resolve_session_identity`] / [`resolve_session_id`] /
//!    [`resolve_continuation_id`] / [`capture_session_id`] entry points. State
//!    and the clock are injected.
//! 2. **`SessionStore`** — the three `Map`s the source keeps at module scope
//!    (`runtimeSessionStore`, `assistantSessionStore`, `continuationStore`),
//!    together with its eviction rules (TTL sweep, size cap, LRU re-insert on
//!    hit for the continuation store).
//! 3. **`stdio`-free** — `setInterval(...).unref()` becomes
//!    [`SessionStore::sweep_expired`], which the caller runs on its own timer.
//!
//! `crypto.randomUUID()` and `crypto.createHash("sha256")` are the only
//! platform calls; uuid generation is injected as `entropy: &str` (the same
//! convention as `claude-cloak-core`), and SHA-256 is local.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// `MEMORY_CONFIG.sessionTtlMs` — an entry unused for longer is evicted.
pub const SESSION_TTL_MS: i64 = 2 * 60 * 60 * 1000;
/// `MEMORY_CONFIG.sessionCleanupIntervalMs` — the source's timer period. The
/// Rust side does not create the timer; this documents the caller's cadence.
pub const SESSION_CLEANUP_INTERVAL_MS: i64 = 30 * 60 * 1000;

/// `MAX_SESSIONS` / `MAX_ASSISTANT_SESSIONS` / `MAX_CONTINUATION_SESSIONS`.
const MAX_SESSIONS: usize = 1000;
const MAX_ASSISTANT_SESSIONS: usize = 5000;
const MAX_CONTINUATION_SESSIONS: usize = 5000;

/// `ASSISTANT_MIN_LEN` / `ASSISTANT_CAP_LEN` (both 50 in the source).
const ASSISTANT_MIN_LEN: usize = 50;
const ASSISTANT_CAP_LEN: usize = 50;

/// `SESSION_HEADER_KEYS`, in priority order.
const SESSION_HEADER_KEYS: [&str; 4] = [
    "x-session-id",
    "session-id",
    "session_id",
    "x-amp-thread-id",
];

/// `CLAUDE_CODE_SESSION_HEADER`.
const CLAUDE_CODE_SESSION_HEADER: &str = "x-claude-code-session-id";

/// `crypto.createHash("sha256").update(text).digest("hex").slice(0, 16)`.
fn sha16(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// `normalizeSessionId(value)` — trim, then reject empty or >256 UTF-16 units.
///
/// `v.length > 256` counts UTF-16 code units, so an astral character costs 2.
pub fn normalize_session_id(value: &str) -> Option<String> {
    let v = js_trim(value);
    if v.is_empty() || v.encode_utf16().count() > 256 {
        return None;
    }
    Some(v.to_string())
}

/// JS `String.prototype.trim` (drops `U+FEFF`, keeps `U+0085`) — the local copy
/// other crates in this workspace use, per ADR-008 rule 1.
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}'
            | ' '
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
            | '\u{feff}'
    )
}

/// `extractClaudeCodeSession(metadata.user_id)`.
///
/// Two shapes: a `_session_{hex}` suffix inside the string, or the whole string
/// being JSON with a `session_id` key.
fn extract_claude_code_session(user_id: &str) -> Option<String> {
    if user_id.is_empty() {
        return None;
    }
    if let Some(rest) = claude_code_session_suffix(user_id) {
        return Some(rest.to_string());
    }
    if user_id.starts_with('{') {
        if let Ok(parsed) = serde_json::from_str::<Value>(user_id) {
            if let Some(session_id) = parsed.get("session_id").and_then(Value::as_str) {
                return normalize_session_id(session_id);
            }
        }
    }
    None
}

/// `/_session_([a-f0-9-]+)$/` — the source is not anchored to the string start,
/// so the **last** `_session_` occurrence wins and its capture must run to the
/// end. A single-char capture is valid (`"a"`).
fn claude_code_session_suffix(user_id: &str) -> Option<&str> {
    let marker = "_session_";
    let start = user_id.rfind(marker)? + marker.len();
    let tail = &user_id[start..];
    if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    Some(tail)
}

/// `headerValue(headers, key)` — reads `headers[key] ?? headers[key.toLowerCase()]`.
///
/// A header object is modelled as a JSON object; a non-string value is
/// `normalizeSessionId`'s `typeof value !== "string"` → `null`.
pub fn header_value(headers: Option<&Value>, key: &str) -> Option<String> {
    let headers = headers?.as_object()?;
    let lowered = key.to_ascii_lowercase();
    let raw = headers.get(key).or_else(|| headers.get(&lowered))?;
    let s = raw.as_str()?;
    normalize_session_id(s)
}

/// `extractAntigravitySession(body)` — `request.sessionId`, else the UUID inside
/// `requestId` (`/^[a-z]+\/([0-9a-f-]{36})\//i`).
pub fn extract_antigravity_session(body: &Value) -> Option<String> {
    if let Some(sid) = body.get("request").and_then(|r| r.get("sessionId")) {
        // `if (sid != null && sid !== "")` — the comparison is on the raw value,
        // so the number `0` counts as present and is stringified.
        if !sid.is_null() && sid.as_str() != Some("") {
            if let Some(text) = js_to_display_string(sid) {
                return normalize_session_id(&text);
            }
        }
    }
    let request_id = body.get("requestId").and_then(Value::as_str)?;
    let uuid = antigravity_conversation_uuid(request_id)?;
    normalize_session_id(uuid)
}

/// `String(value)` for the scalar shapes `request.sessionId` can hold.
fn js_to_display_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(_) | Value::Bool(_) | Value::Null => Some(js_number_core::js_string(v)),
        _ => None,
    }
}

/// `/^[a-z]+\/([0-9a-f-]{36})\//i` — case-insensitive on both the prefix and
/// the hex run.
fn antigravity_conversation_uuid(request_id: &str) -> Option<&str> {
    let (prefix_end, _) = request_id
        .char_indices()
        .take_while(|(_, c)| c.is_ascii_alphabetic())
        .last()?;
    let prefix_end = prefix_end + 1; // byte index after the last ASCII letter
    if request_id[..prefix_end].chars().count() != prefix_end {
        return None; // non-ASCII letters are outside `[a-z]`
    }
    let rest = request_id.get(prefix_end..)?;
    let rest = rest.strip_prefix('/')?;
    if rest.len() < 37 {
        return None;
    }
    let candidate = &rest[..36];
    if !candidate.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return None;
    }
    rest[36..].starts_with('/').then_some(candidate)
}

/// `extractClientSessionId(headers, body, scope)`.
///
/// Priority: Claude Code (metadata or header) → Antigravity → the four generic
/// headers → `x-client-request-id` (not for `kiro`) → body fields
/// (`prompt_cache_key`, `session_id`, `conversation_id`, and — not for `kiro` —
/// `metadata.user_id`).
pub fn extract_client_session_id(
    headers: Option<&Value>,
    body: &Value,
    scope: &str,
) -> Option<String> {
    let user_id = body.get("metadata").and_then(|m| m.get("user_id"));
    let claude = user_id
        .and_then(Value::as_str)
        .and_then(extract_claude_code_session)
        .or_else(|| header_value(headers, CLAUDE_CODE_SESSION_HEADER));
    if let Some(claude) = claude {
        return Some(format!("claude:{claude}"));
    }

    if let Some(antigravity) = extract_antigravity_session(body) {
        return Some(format!("antigravity:{antigravity}"));
    }

    for key in SESSION_HEADER_KEYS {
        if let Some(v) = header_value(headers, key) {
            return Some(v);
        }
    }

    let is_kiro = scope == "kiro";
    if !is_kiro {
        if let Some(request_id) = header_value(headers, "x-client-request-id") {
            return Some(request_id);
        }
    }

    let from_body = ["prompt_cache_key", "session_id", "conversation_id"]
        .iter()
        .find_map(|key| {
            body.get(*key)
                .and_then(Value::as_str)
                .and_then(normalize_session_id)
        })
        .or_else(|| {
            if is_kiro {
                None
            } else {
                body.get("metadata")
                    .and_then(|m| m.get("user_id"))
                    .and_then(Value::as_str)
                    .and_then(normalize_session_id)
            }
        });
    from_body
}

/// `requestMessages(body)` — `messages`, else `input`, else empty.
fn request_messages(body: &Value) -> &[Value] {
    if let Some(Value::Array(items)) = body.get("messages") {
        return items;
    }
    if let Some(Value::Array(items)) = body.get("input") {
        return items;
    }
    &[]
}

/// `accumulateAssistantText(body)` — concatenated assistant text, capped at
/// [`ASSISTANT_CAP_LEN`] **once the total reaches it**.
///
/// The cap is checked after each message, so the result can exceed it (a single
/// 80-char message yields all 80) — reproduced rather than truncated.
pub fn accumulate_assistant_text(body: &Value) -> String {
    let mut text = String::new();
    for item in request_messages(body) {
        if item.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        match item.get("content") {
            Some(Value::String(s)) => text.push_str(s),
            Some(Value::Array(parts)) => {
                for part in parts {
                    // `c?.text || c?.output || ""` — a falsy part contributes "".
                    let piece = part
                        .get("text")
                        .filter(|v| js_truthy(v))
                        .or_else(|| part.get("output").filter(|v| js_truthy(v)));
                    if let Some(piece) = piece {
                        text.push_str(&js_number_core::js_string(piece));
                    }
                }
            }
            _ => {}
        }
        if text.encode_utf16().count() >= ASSISTANT_CAP_LEN {
            break;
        }
    }
    text
}

/// `Number(value)` — ECMAScript `ToNumber` for the shapes JSON can carry.
///
/// `undefined` has no JSON form; `None` is that case and gives `NaN`, which is
/// what the guards in `geminiLongDecode` rely on (`NaN > n` is false).
pub fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => string_to_number(s),
        // `Array.prototype.toString` joins with ",": `[]` -> "" -> 0, `[3]` -> 3.
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [only] => string_to_number(&js_number_core::js_string(only)),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// `StringToNumber` after `String.prototype.trim`.
///
/// Handles the forms a request body can contain: decimal (with exponent),
/// signed, `Infinity`, and the `0x`/`0o`/`0b` prefixes. Anything else is `NaN`,
/// including the empty string which is `0`.
fn string_to_number(s: &str) -> f64 {
    let t = js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let (sign, rest) = match t.as_bytes()[0] {
        b'+' => (1.0, &t[1..]),
        b'-' => (-1.0, &t[1..]),
        _ => (1.0, t),
    };
    if rest.eq_ignore_ascii_case("infinity") {
        return sign * f64::INFINITY;
    }
    let lowered = rest.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16u32), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lowered.strip_prefix(prefix) {
            // A radix literal is never signed in JS (`-0x10` is NaN).
            if sign < 0.0 || digits.is_empty() {
                return f64::NAN;
            }
            return match i64::from_str_radix(digits, radix) {
                Ok(n) => n as f64,
                Err(_) => f64::NAN,
            };
        }
    }
    if !is_decimal_literal(rest) {
        return f64::NAN;
    }
    rest.parse::<f64>().map(|n| sign * n).unwrap_or(f64::NAN)
}

/// `StrDecimalLiteral` without the `Infinity` arm: digits with at most one dot.
fn is_decimal_literal(s: &str) -> bool {
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '0'..='9' => seen_digit = true,
            '.' if !seen_dot => seen_dot = true,
            'e' | 'E' => {
                if !seen_digit {
                    return false;
                }
                let next = chars.peek().copied();
                let exponent_signed = matches!(next, Some('+' | '-'));
                if exponent_signed {
                    chars.next();
                }
                let digits: String = chars.by_ref().collect();
                return !digits.is_empty() && digits.chars().all(|d| d.is_ascii_digit());
            }
            _ => return false,
        }
    }
    seen_digit
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `s.slice(0, ASSISTANT_CAP_LEN)` in UTF-16 code units.
fn slice_units(s: &str, end: usize) -> &str {
    let mut units = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if units >= end {
            return &s[..byte_idx];
        }
        units += ch.len_utf16();
    }
    s
}

/// One `{ id, lastUsed }` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredId {
    pub id: String,
    pub last_used: i64,
}

/// The three module-level maps, in one value the caller owns.
///
/// Keys are `connectionId` (runtime), `sha16(scope:text)` (assistant), and
/// `{scope}:{connectionId}:{sessionId}` (continuation). Insertion order is kept
/// because eviction removes the **first** key (`keys().next().value`).
#[derive(Debug, Default, Clone)]
pub struct SessionStore {
    runtime: Vec<(String, StoredId)>,
    assistant: Vec<(String, StoredId)>,
    continuation: Vec<(String, StoredId)>,
}

/// Borrow a stored entry, or insert one built by `make`.
fn get_or_insert(
    entries: &mut Vec<(String, StoredId)>,
    key: String,
    cap: usize,
    now_ms: i64,
    make: impl FnOnce(&str) -> String,
    entropy: &str,
) -> String {
    let _ = entropy;
    if let Some(slot) = entries.iter_mut().find(|(k, _)| *k == key) {
        slot.1.last_used = now_ms;
        return slot.1.id.clone();
    }
    if entries.len() >= cap {
        // `keys().next().value` — the oldest insertion, not the oldest use.
        if !entries.is_empty() {
            entries.remove(0);
        }
    }
    let id = make(&key);
    entries.push((
        key,
        StoredId {
            id: id.clone(),
            last_used: now_ms,
        },
    ));
    id
}

impl SessionStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// `clearSessionStore()`.
    pub fn clear(&mut self) {
        self.runtime.clear();
        self.assistant.clear();
        self.continuation.clear();
    }

    /// `deriveSessionId(connectionId)`.
    ///
    /// A falsy `connection_id` mints a fresh id every call and never stores it.
    pub fn derive_session_id(
        &mut self,
        connection_id: Option<&str>,
        now_ms: i64,
        uuid: &str,
    ) -> String {
        let Some(connection_id) = connection_id.filter(|c| !c.is_empty()) else {
            return generate_binary_style_id(uuid, now_ms);
        };
        get_or_insert(
            &mut self.runtime,
            connection_id.to_string(),
            MAX_SESSIONS,
            now_ms,
            |_| generate_binary_style_id(uuid, now_ms),
            uuid,
        )
    }

    /// `assistantTextSessionId(scope, body)` — `None` when the accumulated text
    /// is shorter than [`ASSISTANT_MIN_LEN`].
    fn assistant_text_session_id(
        &mut self,
        scope_and_connection: &str,
        body: &Value,
        now_ms: i64,
        uuid: &str,
    ) -> Option<String> {
        let text = accumulate_assistant_text(body);
        if text.encode_utf16().count() < ASSISTANT_MIN_LEN {
            return None;
        }
        let key = sha16(&format!(
            "{scope_and_connection}:{}",
            slice_units(&text, ASSISTANT_CAP_LEN)
        ));
        Some(get_or_insert(
            &mut self.assistant,
            key,
            MAX_ASSISTANT_SESSIONS,
            now_ms,
            |_| generate_binary_style_id(uuid, now_ms),
            uuid,
        ))
    }

    /// `resolveContinuationId({ sessionId, connectionId, scope, ephemeral })`.
    ///
    /// A hit is **re-inserted at the back** (LRU order), so the next size-cap
    /// eviction takes a different entry — reproduced.
    pub fn resolve_continuation_id(
        &mut self,
        session_id: Option<&str>,
        connection_id: Option<&str>,
        scope: &str,
        ephemeral: bool,
        uuid: &str,
    ) -> String {
        if ephemeral {
            return uuid.to_string();
        }
        let key = format!(
            "{scope}:{}:{}",
            connection_id.unwrap_or(""),
            session_id.unwrap_or("")
        );
        if let Some(pos) = self.continuation.iter().position(|(k, _)| *k == key) {
            let entry = self.continuation.remove(pos);
            let id = entry.1.id.clone();
            self.continuation.push(entry);
            return id;
        }
        if self.continuation.len() >= MAX_CONTINUATION_SESSIONS {
            self.continuation.remove(0);
        }
        let id = uuid.to_string();
        self.continuation.push((
            key,
            StoredId {
                id: id.clone(),
                last_used: 0,
            },
        ));
        id
    }

    /// `resolveSessionIdentity({headers, body, connectionId, workspaceId, scope})`.
    ///
    /// Priority: client session → assistant-text hash → `workspaceId` →
    /// per-connection (or a **one-shot** mint for `kiro`).
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_session_identity(
        &mut self,
        headers: Option<&Value>,
        body: &Value,
        connection_id: Option<&str>,
        workspace_id: Option<&str>,
        scope: &str,
        now_ms: i64,
        uuid: &str,
    ) -> SessionIdentity {
        if let Some(client) = extract_client_session_id(headers, body, scope) {
            return SessionIdentity {
                session_id: client,
                ephemeral: false,
            };
        }

        let is_kiro = scope == "kiro";
        if !is_kiro {
            let scope_key = format!("{scope}:{}", connection_id.unwrap_or(""));
            if let Some(from_assistant) =
                self.assistant_text_session_id(&scope_key, body, now_ms, uuid)
            {
                return SessionIdentity {
                    session_id: from_assistant,
                    ephemeral: false,
                };
            }
        }

        if let Some(ws) = workspace_id.and_then(normalize_session_id) {
            return SessionIdentity {
                session_id: ws,
                ephemeral: false,
            };
        }

        if is_kiro {
            return SessionIdentity {
                session_id: generate_binary_style_id(uuid, now_ms),
                ephemeral: true,
            };
        }

        SessionIdentity {
            session_id: self.derive_session_id(connection_id, now_ms, uuid),
            ephemeral: false,
        }
    }

    /// `clearKiroSessionReplayStore`-adjacent cleanup, minus the timers: evicts
    /// every entry whose `lastUsed` is older than [`SESSION_TTL_MS`].
    ///
    /// The source runs this on `setInterval(...)` and also `.unref()`s the
    /// timer; the Rust caller decides the cadence.
    pub fn sweep_expired(&mut self, now_ms: i64) {
        let expired = |(_, e): &(String, StoredId)| now_ms - e.last_used > SESSION_TTL_MS;
        self.runtime.retain(|e| !expired(e));
        self.assistant.retain(|e| !expired(e));
        self.continuation.retain(|e| !expired(e));
    }

    /// Lengths of the three stores, for tests and diagnostics.
    pub fn sizes(&self) -> (usize, usize, usize) {
        (
            self.runtime.len(),
            self.assistant.len(),
            self.continuation.len(),
        )
    }
}

/// `{ sessionId, ephemeral }`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionIdentity {
    pub session_id: String,
    pub ephemeral: bool,
}

/// `generateBinaryStyleId()` — `randomUUID() + Date.now().toString()`.
///
/// `uuid` is the injected `crypto.randomUUID()` value.
pub fn generate_binary_style_id(uuid: &str, now_ms: i64) -> String {
    format!("{uuid}{now_ms}")
}

/// `toNumericSessionId(sessionId)` — `-<int64>` for non-numeric ids, verbatim
/// for numeric ones.
///
/// The numeric form is `readBigUInt64BE(0) & 0x7fff_ffff_ffff_ffff`; the result
/// can reach `i64::MAX`, so it is formatted from `u64`.
pub fn to_numeric_session_id(session_id: &str) -> Option<String> {
    let v = normalize_session_id(session_id)?;
    let numeric = {
        let body = v.strip_prefix('-').unwrap_or(&v);
        !body.is_empty() && body.chars().all(|c| c.is_ascii_digit())
    };
    if numeric {
        return Some(v);
    }
    let digest = Sha256::digest(v.as_bytes());
    let mut first_eight = [0u8; 8];
    first_eight.copy_from_slice(&digest[..8]);
    let n = u64::from_be_bytes(first_eight) & 0x7fff_ffff_ffff_ffff;
    Some(format!("-{n}"))
}

/// `captureSessionId(body, credentials, connectionId, scope)` — the source reads
/// `credentials.rawHeaders`; the caller passes that object here.
pub fn capture_session_id(
    store: &mut SessionStore,
    body: &Value,
    credentials: &Value,
    connection_id: Option<&str>,
    scope: &str,
    now_ms: i64,
    uuid: &str,
) -> String {
    let headers = credentials.get("rawHeaders");
    store
        .resolve_session_identity(headers, body, connection_id, None, scope, now_ms, uuid)
        .session_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Every vector below was captured with
    //   node --input-type=module -e 'const m = await import("./open-sse/utils/sessionManager.js"); ...'
    // with `Date.now` and `crypto.randomUUID` stubbed to fixed values.

    #[test]
    fn claude_code_session_shapes() {
        assert_eq!(
            extract_claude_code_session("user_abc_session_0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0"),
            Some("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".to_string())
        );
        assert_eq!(
            extract_claude_code_session("{\"session_id\":\"abc\"}"),
            Some("abc".to_string())
        );
        // JSON without the key, a trailing non-hex char, and an empty marker.
        assert_eq!(extract_claude_code_session("{\"x\":1}"), None);
        assert_eq!(extract_claude_code_session("x_session_abz"), None);
        assert_eq!(extract_claude_code_session("_session_"), None);
        // The regex is unanchored, so the LAST occurrence wins.
        assert_eq!(
            extract_claude_code_session("_session_aa_session_bb"),
            Some("bb".to_string())
        );
    }

    #[test]
    fn antigravity_session_from_request_id() {
        assert_eq!(
            extract_antigravity_session(&json!({
                "requestId": "agent/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/2",
            })),
            Some("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0".to_string())
        );
        // A numeric sessionId is stringified (`0` is present, not empty).
        assert_eq!(
            extract_antigravity_session(&json!({"request": {"sessionId": 0}})),
            Some("0".to_string())
        );
        assert_eq!(
            extract_antigravity_session(&json!({"request": {"sessionId": ""}})),
            None
        );
        assert_eq!(
            extract_antigravity_session(&json!({"requestId": "nope"})),
            None
        );
    }

    #[test]
    fn client_session_priority_and_scopes() {
        let headers = json!({"x-session-id": "  h1  ", "x-client-request-id": "r1"});
        assert_eq!(
            extract_client_session_id(Some(&headers), &json!({}), ""),
            Some("h1".to_string())
        );
        // `headers[key] ?? headers[key.toLowerCase()]` — both spellings are
        // lowercase, so a mixed-case key is NOT found and the next source wins.
        // (`node -e 'resolveSessionIdentity({headers:{"X-Session-Id":"h1","x-client-request-id":"r1"}})'`
        // returns `r1`.)
        let mixed = json!({"X-Session-Id": "h1", "x-client-request-id": "r1"});
        assert_eq!(
            extract_client_session_id(Some(&mixed), &json!({}), ""),
            Some("r1".to_string())
        );

        // Claude Code header is prefixed and wins over the generic headers.
        let headers = json!({"x-claude-code-session-id": "cc1", "x-session-id": "s1"});
        assert_eq!(
            extract_client_session_id(Some(&headers), &json!({}), ""),
            Some("claude:cc1".to_string())
        );

        // `x-client-request-id` is skipped for kiro; metadata.user_id too.
        let headers = json!({"x-client-request-id": "r1"});
        assert_eq!(
            extract_client_session_id(Some(&headers), &json!({}), ""),
            Some("r1".into())
        );
        assert_eq!(
            extract_client_session_id(Some(&headers), &json!({}), "kiro"),
            None
        );
        let body = json!({"metadata": {"user_id": "plain"}});
        assert_eq!(
            extract_client_session_id(None, &body, ""),
            Some("plain".to_string())
        );
        assert_eq!(extract_client_session_id(None, &body, "kiro"), None);

        // Body fields are tried in order.
        assert_eq!(
            extract_client_session_id(
                None,
                &json!({"session_id": "a", "conversation_id": "b"}),
                ""
            ),
            Some("a".to_string())
        );
    }

    #[test]
    fn assistant_text_accumulates_with_the_post_message_cap() {
        let body = json!({"messages": [
            {"role": "assistant", "content": "x".repeat(80)},
            {"role": "user", "content": "ignored"},
            {"role": "assistant", "content": "yyyy"},
        ]});
        // The first message already exceeds the cap, so the loop stops there.
        assert_eq!(accumulate_assistant_text(&body).len(), 80);

        let body = json!({"input": [
            {"role": "assistant", "content": [{"text": "ab"}, {"output": "cd"}, {"text": ""}]},
        ]});
        assert_eq!(accumulate_assistant_text(&body), "abcd");
    }

    #[test]
    fn identity_priority_and_ephemeral_kiro() {
        let mut store = SessionStore::new();
        let body = json!({"prompt_cache_key": "pk"});
        let id = store.resolve_session_identity(None, &body, Some("conn"), None, "", 1, "u-");
        assert_eq!(
            id,
            SessionIdentity {
                session_id: "pk".into(),
                ephemeral: false
            }
        );

        let long_text = json!({"messages": [{"role": "assistant", "content": "a".repeat(60)}]});
        let id = store.resolve_session_identity(None, &long_text, Some("conn"), None, "", 1, "u-");
        assert!(!id.ephemeral);
        assert_eq!(id.session_id, "u-1");

        // Workspace beats the per-connection fallback.
        let id = store.resolve_session_identity(
            None,
            &json!({}),
            Some("conn"),
            Some(" ws "),
            "",
            1,
            "u-",
        );
        assert_eq!(id.session_id, "ws");

        // Kiro mints a one-shot id and never stores it.
        let before = store.sizes();
        let id =
            store.resolve_session_identity(None, &json!({}), Some("conn"), None, "kiro", 7, "k-");
        assert_eq!(
            id,
            SessionIdentity {
                session_id: "k-7".into(),
                ephemeral: true
            }
        );
        assert_eq!(store.sizes(), before);
    }

    #[test]
    fn continuation_hit_moves_to_the_back() {
        let mut store = SessionStore::new();
        assert_eq!(
            store.resolve_continuation_id(Some("s"), Some("c"), "", false, "u1"),
            "u1"
        );
        assert_eq!(
            store.resolve_continuation_id(Some("s"), Some("c"), "", false, "u2"),
            "u1"
        );
        assert_eq!(
            store.resolve_continuation_id(Some("t"), Some("c"), "", false, "u3"),
            "u3"
        );
        // Ephemeral skips the store entirely.
        assert_eq!(
            store.resolve_continuation_id(Some("s"), Some("c"), "", true, "u4"),
            "u4"
        );
    }

    #[test]
    fn runtime_store_caps_at_1000_by_insertion_order() {
        let mut store = SessionStore::new();
        for i in 0..1000 {
            store.derive_session_id(Some(&format!("c{i}")), i as i64, "u");
        }
        assert_eq!(store.sizes().0, 1000);
        // Touching the oldest does not protect it — eviction is by insertion.
        store.derive_session_id(Some("c0"), 5000, "u");
        store.derive_session_id(Some("c1000"), 5001, "u");
        assert_eq!(store.sizes().0, 1000);
    }

    #[test]
    fn ttl_sweep_drops_stale_entries() {
        let mut store = SessionStore::new();
        store.derive_session_id(Some("old"), 0, "u");
        store.derive_session_id(Some("new"), SESSION_TTL_MS, "u");
        store.sweep_expired(SESSION_TTL_MS + 1);
        assert_eq!(store.sizes().0, 1);
    }

    #[test]
    fn numeric_session_ids() {
        assert_eq!(to_numeric_session_id("123"), Some("123".into()));
        assert_eq!(to_numeric_session_id("-123"), Some("-123".into()));
        assert_eq!(to_numeric_session_id("  "), None);
        // `node --input-type=module -e 'm.toNumericSessionId("abc")'`.
        assert_eq!(
            to_numeric_session_id("abc"),
            Some("-4213142463398924266".into())
        );
        // Emoji proves UTF-16 keying is irrelevant here (bytes are hashed).
        assert_eq!(
            to_numeric_session_id("😀"),
            Some("-8089654826421384519".into())
        );
    }
}
