//! Pure half of `open-sse/executors/chatgpt-web.js` and its `chatgpt-web/`
//! modules.
//!
//! | JS | Rust |
//! |---|---|
//! | `sentinel.sentinelHash` | [`sentinel_hash`] |
//! | `sentinel.buildFingerprint` | [`build_fingerprint`] |
//! | `sentinel.buildPrepareToken` | [`build_prepare_token`] |
//! | `sentinel.solveProofOfWork` | [`solve_proof_of_work`] |
//! | `sentinel.fetchSentinelHeaders` (reply parsing) | [`sentinel_tokens_from_requirements`] |
//! | `deltaV1.parseChatGptWebEncodedItem` | [`parse_encoded_item`] |
//! | `deltaV1.ChatGptWebDeltaV1Decoder` | [`DeltaDecoder`] |
//! | `chatHttp.flattenMessages` + `withToolOrder` | [`build_http_prompt`] |
//! | `chatHttp.finishedAssistantText` | [`finished_assistant_text`] |
//! | `chatHttp`'s prepare/conversation request bodies | [`prepare_body`], [`conversation_body`] |
//! | `browserSession.parseChatGptWebDirectConversation` | [`parse_direct_conversation`] |
//! | `adapter.readStorageState` / cookie-header parsing | [`storage_state_from_cookie_header`] |
//! | `adapter.resolveSelection` | [`resolve_selection`] |
//! | `adapter.buildChatGptWebOpenAiResponse` | [`openai_response`], [`openai_stream_frames`] |
//! | `imageGenHttp.collectIds` / image polling rules | [`collect_image_ids`] |
//! | `imageSniff.sniffImageFormat` / `sniffImageDimensions` | [`sniff_image_format`], [`sniff_image_dimensions`] |
//! | `statusForAdapterError` | [`status_for_adapter_error`] |
//!
//! # What is *not* here
//!
//! The browser fallback (`chatgpt-web/firstParty.js`, `browserSession.js`'s
//! Playwright binding, `attachments.js`'s upload) runs ChatGPT's own module
//! inside a logged-in page and needs the CDP driver, so it lives in the server
//! transport. The HTTP path — the one that runs when Turnstile is not enforced —
//! is fully described here.
//!
//! # Sentinel is a fingerprint, not a secret
//!
//! The three token layers (`prepare`, `requirements`, `proof`) are derived from
//! a 24-slot array of browser facts. The array is rebuilt here verbatim so a
//! format change upstream surfaces as a failed prepare/requirements call rather
//! than a silent mis-hash. Turnstile is the one layer that cannot be solved
//! outside a real page, and is reported as [`SentinelOutcome::TurnstileRequired`]
//! so the caller can fall back to the browser.

use serde_json::{json, Map, Value};
use utils_core::tag_blocks::find_tag_blocks;
use utils_core::utf16;

/// `PREPARE_PREFIX`.
pub const PREPARE_PREFIX: &str = "gAAAAAC";
/// `PROOF_PREFIX`.
pub const PROOF_PREFIX: &str = "gAAAAAB";
/// `PROOF_SUFFIX`.
pub const PROOF_SUFFIX: &str = "~S";
/// `MAX_POW_ITERATIONS`.
pub const MAX_POW_ITERATIONS: u32 = 500_000;

/// `SENTINEL_HEADERS`.
pub const HEADER_PREPARE: &str = "OpenAI-Sentinel-Chat-Requirements-Prepare-Token";
/// `SENTINEL_HEADERS.requirements`.
pub const HEADER_REQUIREMENTS: &str = "OpenAI-Sentinel-Chat-Requirements-Token";
/// `SENTINEL_HEADERS.proof`.
pub const HEADER_PROOF: &str = "OpenAI-Sentinel-Proof-Token";
/// `SENTINEL_HEADERS.turnstile`.
pub const HEADER_TURNSTILE: &str = "OpenAI-Sentinel-Turnstile-Token";

/// `CHATGPT_WEB_URL`.
pub const CHATGPT_WEB_URL: &str = "https://chatgpt.com";
/// `DEFAULT_USER_AGENT`.
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";
/// `CHATGPT_WEB_PAGE_URL`.
pub const CHATGPT_WEB_PAGE_URL: &str = "https://chatgpt.com/?temporary-chat=true";
/// `MAX_PROMPT_BYTES`.
pub const MAX_PROMPT_BYTES: usize = 4 * 1024 * 1024;
/// `chatHttp.MAX_SSE_BYTES`.
pub const MAX_SSE_BYTES: usize = 16 * 1024 * 1024;
/// `chatHttp.SSE_DEADLINE_MS`.
pub const SSE_DEADLINE_MS: u64 = 120_000;
/// `chatHttp.POLL_INTERVAL_MS`.
pub const POLL_INTERVAL_MS: u64 = 1_500;
/// `chatHttp.POLL_TIMEOUT_MS`.
pub const POLL_TIMEOUT_MS: u64 = 180_000;
/// `imageGenHttp.MAX_CONVERSATION_BYTES`.
pub const MAX_CONVERSATION_BYTES: usize = 32 * 1024 * 1024;
/// `browserSession.DEFAULT_TURN_TIMEOUT_MS`.
pub const DEFAULT_TURN_TIMEOUT_MS: u64 = 180_000;

/// `FIRST_PARTY_COOKIE_HOSTS`.
const FIRST_PARTY_COOKIE_HOSTS: [&str; 2] = ["chatgpt.com", "openai.com"];

// ── Sentinel ───────────────────────────────────────────────────────────────

/// `SENTINEL_HASH` — FNV-1a with three avalanche rounds, 8 lowercase hex.
///
/// The multiply is `Math.imul`, i.e. 32-bit wrapping; every step is a wrapping
/// `u32` op here so the digests agree exactly.
pub fn sentinel_hash(input: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    // `charCodeAt` is a UTF-16 code unit — a char above the BMP contributes its
    // surrogate pair, iterated here as two units.
    for unit in input.encode_utf16() {
        h ^= unit as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^= h >> 16;
    format!("{:08x}", h)
}

/// `SCRIPT_CANDIDATES`.
const SCRIPT_CANDIDATES: [&str; 2] = [
    "https://chatgpt.com/cdn/assets/685809.dec86dcdc1.js",
    "https://chatgpt.com/cdn/assets/399565.a1117ca8b4.js",
];
/// `DOCUMENT_KEYS`.
const DOCUMENT_KEYS: [&str; 7] = [
    "cookie",
    "domain",
    "readyState",
    "title",
    "URL",
    "charset",
    "location",
];
/// `WINDOW_KEYS`.
const WINDOW_KEYS: [&str; 6] = [
    "caches",
    "crypto",
    "fetch",
    "indexedDB",
    "localStorage",
    "origin",
];
/// `NAV_PROTOTYPE`.
const NAV_PROTOTYPE: [&str; 3] = ["userAgent", "language", "hardwareConcurrency"];

/// `new Date().toString()` in the V8 shape.
///
/// V8 renders the *local* wall clock and names the zone, so the offset is an
/// argument here rather than assumed. The fingerprint only has to look like a
/// real page (the server checks shape, not value), but passing the host's own
/// offset keeps the token indistinguishable from one a browser would mint.
/// The parenthesized zone name V8 prints.
///
/// V8 takes it from the host's ICU data; the exact string depends on the
/// platform's zone database (hence the crosscheck normalizing it out). This
/// follows the tz database's own naming for the zone at that offset, with UTC
/// spelled the way ICU spells it.
fn zone_name(offset_minutes: i32) -> String {
    match offset_minutes {
        0 => "Coordinated Universal Time".to_string(),
        // Indonesia WIB, the zone the source histogram was captured in.
        420 => "Western Indonesia Time".to_string(),
        other => format!(
            "GMT{}{:02}{:02}",
            if other < 0 { '-' } else { '+' },
            other.abs() / 60,
            other.abs() % 60
        ),
    }
}

pub fn date_to_string(now_ms: i64, offset_minutes: i32) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let local_ms = now_ms + i64::from(offset_minutes) * 60_000;
    let days = local_ms.div_euclid(86_400_000);
    let millis_of_day = local_ms.rem_euclid(86_400_000);
    let (year, month, day) = js_date_core::civil_from_days(days);
    let hour = millis_of_day / 3_600_000;
    let minute = (millis_of_day / 60_000) % 60;
    let second = (millis_of_day / 1_000) % 60;
    // 1970-01-01 was a Thursday (`getDay()` = 4).
    let weekday = ((days + 4).rem_euclid(7)) as usize;
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let abs = offset_minutes.abs();
    // `GMT+0700 (Western Indonesia Time)` — the numeric offset is the part the
    // token depends on; the parenthesized name is the host's zone database, so
    // it is whatever the OS reports (chrono's `%Z` is the same rule).
    let name = zone_name(offset_minutes);
    let zone = format!("GMT{sign}{:02}{:02} ({name})", abs / 60, abs % 60);
    format!(
        "{} {} {:02} {} {:02}:{:02}:{:02} {zone}",
        DAYS[weekday],
        MONTHS[(month as usize).saturating_sub(1).min(11)],
        day,
        year,
        hour,
        minute,
        second
    )
}

/// The choices the fingerprint samples. In JS each is `pick(list)` from
/// `Math.random()`; the caller supplies the random draws so a test can pin them.
#[derive(Debug, Clone, Default)]
pub struct FingerprintChoice {
    /// `Math.random()` draws in call order: nav key, script, document key,
    /// window key. One draw per `pick`, exactly as the source consumes them.
    pub picks: Vec<f64>,
}

impl FingerprintChoice {
    fn pick<'a>(&self, index: usize, list: &[&'a str]) -> &'a str {
        let draw = self.picks.get(index).copied().unwrap_or(0.0);
        let slot = (draw * list.len() as f64).floor() as usize;
        list[slot.min(list.len().saturating_sub(1))]
    }
}

/// Inputs the fingerprint cannot invent.
#[derive(Debug, Clone)]
pub struct FingerprintInput {
    pub user_agent: String,
    pub now_ms: i64,
    /// `new Date().getTimezoneOffset()` style offset, in minutes east of UTC.
    pub offset_minutes: i32,
    /// `crypto.randomUUID()` — a uuid v4 string.
    pub uuid: String,
    pub choice: FingerprintChoice,
}

impl FingerprintInput {
    /// The four `pick()` draws the source makes, in order.
    pub fn choose(&self) -> (&str, &str, &str, &str) {
        (
            self.choice.pick(0, &NAV_PROTOTYPE),
            self.choice.pick(1, &SCRIPT_CANDIDATES),
            self.choice.pick(2, &DOCUMENT_KEYS),
            self.choice.pick(3, &WINDOW_KEYS),
        )
    }
}

/// `buildFingerprint(userAgent)` — the 24-slot array.
///
/// Slot 10 joins with U+2212 MINUS SIGN, as the bundle does; a plain `-` would
/// hash differently.
pub fn build_fingerprint(input: &FingerprintInput) -> Vec<Value> {
    let (nav_key, script, document_key, window_key) = input.choose();
    let mut slots = vec![
        json!(1280 + 800), // 0  screen width + height
        json!(date_to_string(input.now_ms, input.offset_minutes)), // 1  new Date().toString()
        Value::Null,       // 2  jsHeapSizeLimit (Chromium-only)
        json!(0),          // 3  overwritten by the PoW counter
        json!(input.user_agent), // 4
        json!(script),     // 5
        Value::Null,       // 6  document build id
        json!("en-US"),    // 7
        json!("en-US,en"), // 8
        json!(0),          // 9  overwritten by elapsed ms
        json!(format!("{nav_key}\u{2212}{}", input.user_agent)), // 10 U+2212 MINUS SIGN
        json!(document_key), // 11
        json!(window_key), // 12
        json!(0),          // 13 performance.now()
        json!(input.uuid), // 14
        json!(""),         // 15 search-param keys
        json!(8),          // 16 hardwareConcurrency
        json!(0),          // 17 performance.timeOrigin
    ];
    // The source's literal carries seven trailing feature probes, giving 25
    // slots — two more than its own comment claims. The count is what the
    // server hashes, so it is reproduced exactly.
    slots.extend(std::iter::repeat_n(json!(0), 7));
    slots
}

/// `encodeFingerprint` — base64 of the JSON text.
fn encode_fingerprint(slots: &[Value]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(Value::Array(slots.to_vec()).to_string())
}

/// `buildPrepareToken(userAgent)`.
pub fn build_prepare_token(input: &FingerprintInput) -> String {
    let mut slots = build_fingerprint(input);
    slots[3] = json!(1);
    slots[9] = json!(0);
    format!("{PREPARE_PREFIX}{}", encode_fingerprint(&slots))
}

/// Solve a proof-of-work challenge. Returns the `gAAAAAB…~S` token.
///
/// `elapsed_ms` is `performance.now() - started`; JS re-reads it every
/// iteration, so this takes a closure rather than a fixed value. `None` means
/// the budget was exhausted.
pub fn solve_proof_of_work(
    seed: &str,
    difficulty: &str,
    input: &FingerprintInput,
    mut elapsed_ms: impl FnMut() -> f64,
) -> Option<String> {
    if seed.is_empty() || difficulty.is_empty() {
        return None;
    }
    let mut slots = build_fingerprint(input);
    for counter in 0..MAX_POW_ITERATIONS {
        slots[3] = json!(counter);
        slots[9] = json!(elapsed_ms().round() as i64);
        let encoded = encode_fingerprint(&slots);
        let hashed = sentinel_hash(&format!("{seed}{encoded}"));
        let window = difficulty.chars().count().min(hashed.len());
        if hashed[..window] <= difficulty[..window] {
            return Some(format!("{PROOF_PREFIX}{encoded}{PROOF_SUFFIX}"));
        }
    }
    None
}

/// The sentinel headers a `/backend-api` call carries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SentinelTokens {
    pub requirements: Option<String>,
    pub proof: Option<String>,
}

/// What the `chat-requirements` reply asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SentinelOutcome {
    /// Header values to send.
    Tokens(SentinelTokens),
    /// Turnstile is enforced — only a real page can clear it.
    TurnstileRequired,
}

/// `fetchSentinelHeaders`'s reply handling.
///
/// `requirements` is the parsed `chat-requirements` body; the proof is solved
/// here when asked for. Turnstile is reported rather than silently ignored so
/// the caller can pick the browser path, which the source does by falling back
/// on `TURNSTILE_REQUIRED`.
pub fn sentinel_tokens_from_requirements(
    requirements: &Value,
    input: &FingerprintInput,
    elapsed_ms: impl FnMut() -> f64,
) -> SentinelOutcome {
    let turnstile_required = requirements
        .pointer("/turnstile/required")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || requirements
            .get("turnstile_required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if turnstile_required {
        return SentinelOutcome::TurnstileRequired;
    }
    let mut tokens = SentinelTokens {
        requirements: requirements
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .map(str::to_string),
        proof: None,
    };
    if requirements
        .pointer("/proofofwork/required")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let seed = requirements
            .pointer("/proofofwork/seed")
            .and_then(Value::as_str)
            .unwrap_or("");
        let difficulty = requirements
            .pointer("/proofofwork/difficulty")
            .and_then(Value::as_str)
            .unwrap_or("");
        tokens.proof = solve_proof_of_work(seed, difficulty, input, elapsed_ms);
    }
    SentinelOutcome::Tokens(tokens)
}

// ── delta_encoding: v1 ─────────────────────────────────────────────────────

/// One parsed SSE frame of an `encoded_item`.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodedEvent {
    pub event: String,
    pub data: String,
    /// The parsed JSON body, when the data was JSON.
    pub json: Option<Value>,
    pub done: bool,
}

/// `parseChatGptWebEncodedItem` — one plain-text item into its SSE frames.
pub fn parse_encoded_item(encoded_item: &str) -> Vec<EncodedEvent> {
    let normalized = encoded_item.replace("\r\n", "\n").replace('\r', "\n");
    let mut events = Vec::new();
    let mut event_name = "message".to_string();
    let mut data_lines: Vec<String> = Vec::new();
    let mut has_data = false;

    let dispatch = |event_name: &mut String,
                    data_lines: &mut Vec<String>,
                    has_data: &mut bool,
                    events: &mut Vec<EncodedEvent>| {
        if !*has_data {
            *event_name = "message".into();
            data_lines.clear();
            return;
        }
        let data = data_lines.join("\n");
        let parsed = if data == "[DONE]" {
            None
        } else {
            serde_json::from_str::<Value>(&data).ok()
        };
        events.push(EncodedEvent {
            event: event_name.clone(),
            data: data.clone(),
            json: parsed,
            done: data == "[DONE]",
        });
        *event_name = "message".into();
        data_lines.clear();
        *has_data = false;
    };

    for line in normalized.split('\n') {
        if line.is_empty() {
            dispatch(&mut event_name, &mut data_lines, &mut has_data, &mut events);
            continue;
        }
        if line.starts_with(':') {
            continue;
        }
        // `line.slice(0, colon)` / `line.slice(colon + 1)`, then one leading
        // space stripped — a tab or a second space stays part of the value.
        let (field, raw_value) = match line.find(':') {
            Some(index) => (&line[..index], &line[index + 1..]),
            None => (line, ""),
        };
        let value = raw_value.strip_prefix(' ').unwrap_or(raw_value);
        match field {
            "event" => {
                event_name = if value.is_empty() {
                    "message".to_string()
                } else {
                    value.to_string()
                };
            }
            "data" => {
                data_lines.push(value.to_string());
                has_data = true;
            }
            _ => {}
        }
    }
    dispatch(&mut event_name, &mut data_lines, &mut has_data, &mut events);
    events
}

/// `encodeParsedEvent` — frames back into an `encoded_item`.
fn encode_parsed_event(event: &EncodedEvent) -> String {
    let event_line = if event.event == "message" {
        String::new()
    } else {
        format!("event: {}\n", event.event)
    };
    format!("{event_line}data: {}\n\n", event.data)
}

const UNSAFE_SEGMENTS: [&str; 3] = ["__proto__", "constructor", "prototype"];

/// `assertSafeValue` — reject prototype-polluting keys anywhere in the payload.
fn assert_safe_value(value: &Value) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            for item in items {
                assert_safe_value(item)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, item) in map {
                if UNSAFE_SEGMENTS.contains(&key.as_str()) {
                    return Err(format!("Unsafe object key in ChatGPT Web delta: {key}"));
                }
                assert_safe_value(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// `pointerSegments` — a JSON Pointer with the unsafe segments rejected.
fn pointer_segments(pointer: &str) -> Result<Vec<String>, String> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    let Some(rest) = pointer.strip_prefix('/') else {
        return Err(format!("Invalid ChatGPT Web JSON Pointer: {pointer}"));
    };
    rest.split('/')
        .map(|segment| {
            let decoded = segment.replace("~1", "/").replace("~0", "~");
            if UNSAFE_SEGMENTS.contains(&decoded.as_str()) {
                return Err(format!("Unsafe JSON Pointer segment: {decoded}"));
            }
            Ok(decoded)
        })
        .collect()
}

/// `arrayIndex`.
fn array_index(segment: &str, length: usize, allow_end: bool) -> Result<usize, String> {
    if allow_end && segment == "-" {
        return Ok(length);
    }
    let valid = !segment.is_empty()
        && segment.bytes().all(|b| b.is_ascii_digit())
        && (segment == "0" || !segment.starts_with('0'));
    if !valid {
        return Err(format!("Invalid ChatGPT Web array index: {segment}"));
    }
    let index: usize = segment
        .parse()
        .map_err(|_| format!("Invalid ChatGPT Web array index: {segment}"))?;
    let upper = if allow_end {
        length
    } else {
        length.saturating_sub(1)
    };
    if !allow_end && length == 0 {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {segment}"
        ));
    }
    if index > upper {
        return Err(format!(
            "ChatGPT Web array index is out of bounds: {segment}"
        ));
    }
    Ok(index)
}

/// `appendValue`.
fn append_value(current: Option<&Value>, incoming: &Value) -> Result<Value, String> {
    assert_safe_value(incoming)?;
    match current {
        None | Some(Value::Null) => Ok(incoming.clone()),
        Some(Value::String(text)) => match incoming {
            Value::String(extra) => Ok(Value::String(format!("{text}{extra}"))),
            other => Err(append_error("string", js_typeof(other))),
        },
        Some(Value::Array(items)) => {
            let mut result = items.clone();
            match incoming {
                Value::Array(more) => result.extend(more.iter().cloned()),
                other => result.push(other.clone()),
            }
            Ok(Value::Array(result))
        }
        Some(Value::Object(map)) => match incoming {
            Value::Object(more) => {
                let mut merged = map.clone();
                for (key, value) in more {
                    merged.insert(key.clone(), value.clone());
                }
                Ok(Value::Object(merged))
            }
            other => Err(append_error("object", js_typeof(other))),
        },
        Some(other) => Err(append_error(js_typeof(other), js_typeof(incoming))),
    }
}

fn append_error(current: &str, incoming: &str) -> String {
    format!("Cannot append ChatGPT Web delta values ({current}, {incoming})")
}

/// `typeof` for the message text only.
fn js_typeof(value: &Value) -> &'static str {
    match value {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "object",
    }
}

/// `Stateful decoder for the compact `delta_encoding: v1` document stream.`
#[derive(Debug, Clone, Default)]
pub struct DeltaDecoder {
    document: Option<Value>,
    last_path: Option<String>,
    last_operation: Option<String>,
    stream_done: bool,
}

impl DeltaDecoder {
    pub fn new() -> DeltaDecoder {
        DeltaDecoder::default()
    }

    /// `snapshot()`.
    pub fn snapshot(&self) -> Value {
        self.document.clone().unwrap_or(Value::Null)
    }

    /// `ingest(encodedItem)`.
    pub fn ingest(&mut self, encoded_item: &str) -> Result<(), String> {
        for event in parse_encoded_item(encoded_item) {
            if event.event == "delta_encoding" {
                let Some(encoding) = event.json.as_ref().and_then(Value::as_str) else {
                    return Err(format!(
                        "Unsupported ChatGPT Web delta encoding: {}",
                        event.json.map(|v| v.to_string()).unwrap_or_default()
                    ));
                };
                if encoding != "v1" {
                    return Err(format!(
                        "Unsupported ChatGPT Web delta encoding: {encoding}"
                    ));
                }
                self.document = None;
                self.last_path = None;
                self.last_operation = None;
                self.stream_done = false;
                continue;
            }
            if event.event == "delta" {
                self.apply_delta(event.json.as_ref().unwrap_or(&Value::Null))?;
            }
            if event.done {
                self.stream_done = true;
            }
        }
        Ok(())
    }

    /// `applyDelta(value)`.
    pub fn apply_delta(&mut self, value: &Value) -> Result<(), String> {
        let Some(map) = value.as_object() else {
            return Err("ChatGPT Web delta payload must be an object".into());
        };
        let path = match map.get("p") {
            None => self.last_path.clone(),
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => None,
        };
        let operation = match map.get("o") {
            None => self.last_operation.clone(),
            Some(Value::String(op)) => {
                if !matches!(op.as_str(), "add" | "append" | "patch" | "replace") {
                    return Err(format!("Unsupported delta operation: {op}"));
                }
                Some(op.clone())
            }
            Some(_) => {
                return Err(format!(
                    "Unsupported delta operation: {}",
                    map.get("o").cloned().unwrap_or(Value::Null)
                ))
            }
        };
        let (Some(path), Some(operation)) = (path, operation) else {
            return Err(
                "ChatGPT Web delta requires a current or inherited path and operation".into(),
            );
        };
        self.last_path = Some(path.clone());
        self.last_operation = Some(operation.clone());
        self.apply_at(
            &path,
            &operation,
            map.get("v").cloned().unwrap_or(Value::Null),
        )
    }

    fn apply_at(&mut self, path: &str, operation: &str, value: Value) -> Result<(), String> {
        assert_safe_value(&value)?;
        let segments = pointer_segments(path)?;
        if segments.is_empty() {
            return self.apply_at_root(operation, value);
        }

        let (last, parents) = segments.split_last().expect("non-empty");
        let mut cursor: &mut Value = match self.document.as_mut() {
            Some(document) => document,
            // A null document cannot be descended into, and it is not a
            // record either: the source's per-segment branch reports
            // "does not exist" when there is a parent to walk and
            // "not mutable" when the missing value is the target itself.
            None if parents.is_empty() => {
                return Err(format!("ChatGPT Web delta path is not mutable: {path}"))
            }
            None => return Err(format!("ChatGPT Web delta path does not exist: {path}")),
        };
        for segment in parents {
            cursor = match cursor {
                Value::Array(items) => {
                    let index = array_index(segment, items.len(), false)?;
                    &mut items[index]
                }
                Value::Object(map) => match map.get_mut(segment) {
                    Some(next) => next,
                    None => return Err(format!("ChatGPT Web delta path does not exist: {path}")),
                },
                _ => return Err(format!("ChatGPT Web delta path is not mutable: {path}")),
            };
        }
        match cursor {
            Value::Array(items) => Self::apply_to_array(items, last, operation, value),
            Value::Object(map) => Self::apply_to_object(map, last, operation, value),
            _ => Err(format!("ChatGPT Web delta path is not mutable: {path}")),
        }
    }

    fn apply_at_root(&mut self, operation: &str, value: Value) -> Result<(), String> {
        match operation {
            "add" | "replace" => {
                self.document = Some(value);
                Ok(())
            }
            "append" => {
                self.document = Some(append_value(self.document.as_ref(), &value)?);
                Ok(())
            }
            _ => {
                let Value::Array(entries) = value else {
                    return Err("ChatGPT Web patch value must be an array".into());
                };
                for entry in entries {
                    let (Some(path), Some(op)) = (
                        entry.get("p").and_then(Value::as_str),
                        entry.get("o").and_then(Value::as_str),
                    ) else {
                        return Err(
                            "ChatGPT Web patch entry requires an explicit path and operation"
                                .into(),
                        );
                    };
                    if !matches!(op, "add" | "append" | "patch" | "replace") {
                        return Err(format!("Unsupported delta operation: {op}"));
                    }
                    self.apply_at(path, op, entry.get("v").cloned().unwrap_or(Value::Null))?;
                }
                Ok(())
            }
        }
    }

    fn apply_to_array(
        items: &mut Vec<Value>,
        key: &str,
        operation: &str,
        value: Value,
    ) -> Result<(), String> {
        if operation == "patch" {
            return Err("Nested ChatGPT Web patch is unsupported".into());
        }
        if operation == "add" {
            let index = array_index(key, items.len(), true)?;
            items.insert(index, value);
            return Ok(());
        }
        let index = array_index(key, items.len(), false)?;
        if operation == "append" {
            items[index] = append_value(Some(&items[index]), &value)?;
        } else {
            items[index] = value;
        }
        Ok(())
    }

    fn apply_to_object(
        map: &mut Map<String, Value>,
        key: &str,
        operation: &str,
        value: Value,
    ) -> Result<(), String> {
        if operation == "patch" {
            return Err("Nested ChatGPT Web patch is unsupported".into());
        }
        if operation != "add" && !map.contains_key(key) {
            return Err(format!("ChatGPT Web delta target does not exist: {key}"));
        }
        if operation == "append" {
            let next = append_value(map.get(key), &value)?;
            map.insert(key.to_string(), next);
        } else {
            map.insert(key.to_string(), value);
        }
        Ok(())
    }
}

// ── Direct conversation document ───────────────────────────────────────────

/// The finished turn of a direct `/f/conversation` stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectTurn {
    pub text: String,
    pub conversation_id: String,
    pub turn_exchange_id: String,
}

/// `maybeTerminalResult` — the finished assistant document, or `None`.
fn maybe_terminal(snapshot: &Value) -> Option<String> {
    let message = snapshot.get("message")?;
    let role = message.pointer("/author/role").and_then(Value::as_str);
    let content_type = message
        .pointer("/content/content_type")
        .and_then(Value::as_str);
    let parts = message
        .pointer("/content/parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let all_strings = parts.iter().all(|p| p.is_string());
    let status = message.get("status").and_then(Value::as_str);
    let end_turn = message.get("end_turn").and_then(Value::as_bool);
    if role != Some("assistant")
        || content_type != Some("text")
        || !all_strings
        || status != Some("finished_successfully")
        || end_turn != Some(true)
    {
        return None;
    }
    Some(
        parts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(""),
    )
}

/// `terminalResult`'s failure message — names what the document was missing.
fn terminal_failure(snapshot: &Value) -> String {
    let Some(map) = snapshot.as_object() else {
        return format!(
            "ChatGPT Web assistant document is incomplete (root={})",
            if snapshot.is_null() {
                "non-object".to_string()
            } else {
                "scalar".to_string()
            }
        );
    };
    let message = map.get("message").and_then(Value::as_object);
    let Some(message) = message else {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        return format!(
            "ChatGPT Web assistant document is incomplete (root={})",
            keys.iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
    };
    let mut message_keys: Vec<&String> = message.keys().collect();
    message_keys.sort();
    let parts = message
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let message_value = Value::Object(message.clone());
    let summary = json!({
        "messageKeys": message_keys.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
        "role": message_value.pointer("/author/role").cloned().unwrap_or(Value::Null),
        "contentType": message_value.pointer("/content/content_type").cloned().unwrap_or(Value::Null),
        "partCount": parts.len(),
        "partTypes": parts.iter().map(js_typeof).collect::<Vec<_>>(),
        "status": message.get("status").cloned().unwrap_or(Value::Null),
        "endTurn": message.get("end_turn").cloned().unwrap_or(Value::Null),
    });
    format!("ChatGPT Web assistant document is incomplete ({summary})")
}

/// `parseChatGptWebDirectConversation(sseText)`.
///
/// The decoder is reset on every `delta_encoding` boundary; the latest terminal
/// document wins, so a turn that finishes inside a delta batch is not lost.
pub fn parse_direct_conversation(sse_text: &str) -> Result<DirectTurn, String> {
    if sse_text.trim().is_empty() {
        return Err("ChatGPT Web direct conversation returned an empty stream".into());
    }
    let mut decoder = DeltaDecoder::new();
    let mut conversation_id = String::new();
    let mut turn_exchange_id = String::new();
    let mut latest_terminal: Option<String> = None;
    for event in parse_encoded_item(sse_text) {
        if let Some(body) = event.json.as_ref().and_then(Value::as_object) {
            if let Some(id) = body.get("conversation_id").and_then(Value::as_str) {
                conversation_id = id.to_string();
            }
            if let Some(id) = body.get("turn_exchange_id").and_then(Value::as_str) {
                turn_exchange_id = id.to_string();
            }
        }
        if event.event == "delta_encoding" {
            if let Some(text) = maybe_terminal(&decoder.snapshot()) {
                latest_terminal = Some(text);
            }
            decoder = DeltaDecoder::new();
        }
        // The decoder owns the `delta_encoding` boundary itself; feeding the
        // event back through `ingest` would process that boundary twice.
        decoder.ingest(&encode_parsed_event(&event))?;
        if let Some(text) = maybe_terminal(&decoder.snapshot()) {
            latest_terminal = Some(text);
        }
    }
    let snapshot = decoder.snapshot();
    let text = maybe_terminal(&snapshot)
        .or(latest_terminal)
        .ok_or_else(|| terminal_failure(&snapshot))?;
    Ok(DirectTurn {
        text,
        conversation_id,
        turn_exchange_id,
    })
}

// ── Prompt building (HTTP path) ────────────────────────────────────────────

/// `TOOL_ORDER` — ChatGPT ignores the contract unless told, in the last turn.
pub const TOOL_ORDER: &str = "Respond with ONLY <tool> blocks, one per line. No prose, no code \
     fences, no explanation before or after the blocks.";
/// `TOOL_LEAD` — the order has to lead *and* trail.
pub const TOOL_LEAD: &str =
    "Use the client tools provided below. Do not answer with prose when a tool is needed.";

/// The result of flattening a request into the single web prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpPrompt {
    pub prompt: String,
    pub has_tools: bool,
}

/// `flattenMessages(messages)` — the source's `chatHttp` variant.
fn flatten_messages(messages: &[Value]) -> String {
    let mut system_lines: Vec<String> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        let mut parts: Vec<String> = Vec::new();
        match message.get("content") {
            Some(Value::String(text)) => parts.push(text.clone()),
            Some(Value::Array(items)) => {
                for part in items {
                    match part {
                        Value::String(text) => parts.push(text.clone()),
                        other => {
                            if let Some(text) = other.get("text").and_then(Value::as_str) {
                                parts.push(text.to_string());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
                    continue;
                };
                let raw = call
                    .pointer("/function/arguments")
                    .cloned()
                    .unwrap_or(json!({}));
                let arguments = match &raw {
                    Value::String(text) => {
                        serde_json::from_str::<Value>(text).unwrap_or_else(|_| raw.clone())
                    }
                    other => other.clone(),
                };
                parts.push(format!(
                    "<tool>{}</tool>",
                    json!({"name": name, "arguments": arguments})
                ));
            }
        }
        let text = parts.join("\n").trim().to_string();
        if text.is_empty() {
            continue;
        }
        match role {
            "system" | "developer" => system_lines.push(text),
            "tool" => {
                let id = message
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .map(|id| format!(" ({id})"))
                    .unwrap_or_default();
                lines.push(format!("Tool result{id}: {text}"));
            }
            "assistant" => lines.push(format!("Assistant: {text}")),
            _ => lines.push(text),
        }
    }
    // System first: the client-tool contract loses authority when it trails.
    let mut all = system_lines;
    all.extend(lines);
    all.join("\n\n")
}

/// `withToolOrder(prompt, hasTools, messages)`.
fn with_tool_order(prompt: &str, has_tools: bool, messages: &[Value]) -> String {
    if !has_tools {
        return prompt.to_string();
    }
    let has_tool_results = messages
        .iter()
        .any(|m| m.get("role").and_then(Value::as_str) == Some("tool"));
    if has_tool_results {
        prompt.to_string()
    } else {
        format!("{TOOL_LEAD}\n\n{prompt}\n\n{TOOL_ORDER}")
    }
}

/// `runChatGptWebHttpTurn`'s prompt shaping: tool contract, flatten, ordering.
///
/// The nonce binds this request's contract; the caller threads the same value
/// to [`crate::web_tools::build_tool_aware_result`] on the way back.
pub fn build_http_prompt(body: &Value, nonce: &str) -> Result<HttpPrompt, String> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if messages.is_empty() {
        return Err("ChatGPT Web requires messages".into());
    }
    let prepared = crate::web_tools::prepare_tool_messages(body, &messages, nonce);
    let flattened = flatten_messages(&prepared.effective_messages);
    let prompt = with_tool_order(&flattened, prepared.has_tools, &messages);
    if prompt.trim().is_empty() {
        return Err("ChatGPT Web requires non-empty text".into());
    }
    Ok(HttpPrompt {
        prompt,
        has_tools: prepared.has_tools,
    })
}

// ── Request bodies ─────────────────────────────────────────────────────────

/// `partial_query` — the message id and the prompt.
fn partial_query(id: &str, prompt: &str) -> Value {
    json!({
        "id": id,
        "author": {"role": "user"},
        "content": {"content_type": "text", "parts": [prompt]},
    })
}

/// The `/backend-api/f/conversation/prepare` body.
pub fn prepare_body(parent_message_id: &str, query_id: &str, prompt: &str) -> Value {
    json!({
        "action": "next",
        "parent_message_id": parent_message_id,
        "model": "auto",
        "client_prepare_state": "success",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": {"kind": "primary_assistant"},
        "partial_query": partial_query(query_id, prompt),
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": {"app_name": "chatgpt.com"},
    })
}

/// The `/backend-api/f/conversation` body (chat turn).
///
/// `create_time` is `Date.now() / 1000` — a float, so the field stays a number
/// with the same fractional precision.
pub fn conversation_body(
    message_id: &str,
    parent_message_id: &str,
    prompt: &str,
    now_ms: i64,
) -> Value {
    json!({
        "action": "next",
        "messages": [{
            "id": message_id,
            "author": {"role": "user"},
            "create_time": now_ms as f64 / 1000.0,
            "content": {"content_type": "text", "parts": [prompt]},
            "metadata": {"serialization_metadata": {"custom_symbol_offsets": []}},
        }],
        "parent_message_id": parent_message_id,
        "model": "auto",
        "client_prepare_state": "sent",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": {"kind": "primary_assistant"},
        "enable_message_followups": true,
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": {"app_name": "chatgpt.com"},
        "force_parallel_switch": "auto",
    })
}

/// The `picture_v2` prepare body (`imageGenHttp.runImageConversation`).
pub fn image_prepare_body(parent_message_id: &str, query_id: &str, prompt: &str) -> Value {
    json!({
        "action": "next",
        "fork_from_shared_post": false,
        "parent_message_id": parent_message_id,
        "model": "auto",
        "client_prepare_state": "success",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": {"kind": "primary_assistant"},
        "system_hints": ["picture_v2"],
        "partial_query": partial_query(query_id, prompt),
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": {"app_name": "chatgpt.com"},
    })
}

/// The `picture_v2` conversation body.
pub fn image_conversation_body(
    message_id: &str,
    parent_message_id: &str,
    prompt: &str,
    size_hint: Option<&str>,
    now_ms: i64,
) -> Value {
    let text = match size_hint {
        Some(hint) if !hint.is_empty() => format!("{prompt} (aspect ratio {hint})"),
        _ => prompt.to_string(),
    };
    json!({
        "action": "next",
        "messages": [{
            "id": message_id,
            "author": {"role": "user"},
            "create_time": now_ms as f64 / 1000.0,
            "content": {"content_type": "text", "parts": [text]},
            "metadata": {
                "developer_mode_connector_ids": [],
                "selected_github_repos": [],
                "selected_all_github_repos": false,
                "system_hints": ["picture_v2"],
                "serialization_metadata": {"custom_symbol_offsets": []},
            },
        }],
        "parent_message_id": parent_message_id,
        "model": "auto",
        "client_prepare_state": "sent",
        "timezone_offset_min": 0,
        "timezone": "UTC",
        "conversation_mode": {"kind": "primary_assistant"},
        "enable_message_followups": true,
        "system_hints": ["picture_v2"],
        "supports_buffering": true,
        "supported_encodings": ["v1"],
        "client_contextual_info": {
            "is_dark_mode": false,
            "time_since_loaded": 1200,
            "page_height": 1072,
            "page_width": 1724,
            "pixel_ratio": 1.2,
            "screen_height": 1440,
            "screen_width": 2560,
            "app_name": "chatgpt.com",
        },
        "paragen_cot_summary_display_override": "allow",
        "force_parallel_switch": "auto",
    })
}

// ── Conversation polling ───────────────────────────────────────────────────

/// `finishedAssistantText(document)` — `None` while the turn is unfinished.
///
/// The text is the concatenation of every assistant message in the mapping, in
/// mapping order; `is_error` messages surface as `error_text` so a refusal can
/// be reported instead of an empty success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedTurn {
    pub text: String,
    pub error_text: String,
}

/// `finishedAssistantText`.
pub fn finished_assistant_text(document: &Value) -> Option<FinishedTurn> {
    let mapping = document.get("mapping").and_then(Value::as_object)?;
    let mut text = String::new();
    let mut complete = false;
    let mut error_text = String::new();
    for node in mapping.values() {
        let Some(message) = node.get("message") else {
            continue;
        };
        if message.is_null() {
            continue;
        }
        let role = message
            .pointer("/author/role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if role != "assistant" {
            continue;
        }
        if message
            .pointer("/metadata/is_complete")
            .and_then(Value::as_bool)
            == Some(true)
        {
            complete = true;
        }
        if message
            .pointer("/content/content_type")
            .and_then(Value::as_str)
            == Some("text")
        {
            if let Some(parts) = message.pointer("/content/parts").and_then(Value::as_array) {
                for part in parts.iter().filter_map(Value::as_str) {
                    text.push_str(part);
                }
            }
        }
        if message
            .pointer("/metadata/is_error")
            .and_then(Value::as_bool)
            == Some(true)
        {
            if let Some(parts) = message.pointer("/content/parts").and_then(Value::as_array) {
                let joined: String = parts.iter().filter_map(Value::as_str).collect();
                if !joined.is_empty() {
                    error_text = joined;
                }
            }
        }
    }
    if !complete {
        return None;
    }
    Some(FinishedTurn { text, error_text })
}

/// The `"conversation_id":"<uuid>"` the SSE body carried.
pub fn conversation_id_from_sse(sse_text: &str) -> Option<String> {
    const KEY: &str = "\"conversation_id\"";
    let mut search = sse_text;
    loop {
        let index = search.find(KEY)?;
        let after = &search[index + KEY.len()..];
        let after = after.trim_start();
        let after = after.strip_prefix(':')?.trim_start();
        let after = after.strip_prefix('"')?;
        let end = after.find('"')?;
        let candidate = &after[..end];
        if candidate.len() == 36
            && candidate
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b'-')
        {
            return Some(candidate.to_string());
        }
        search = &after[end..];
    }
}

/// `imageGenHttp.collectIds` — file-service and sediment ids, in order.
pub fn collect_image_ids(text: &str) -> (Vec<String>, Vec<String>, String) {
    let mut file_ids: Vec<String> = Vec::new();
    let mut sediment_ids: Vec<String> = Vec::new();
    for (prefix, target) in [("file-service://", true), ("sediment://", false)] {
        let mut rest = text;
        while let Some(index) = rest.find(prefix) {
            let after = &rest[index + prefix.len()..];
            let id: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if !id.is_empty() {
                let list = if target {
                    &mut file_ids
                } else {
                    &mut sediment_ids
                };
                if !list.contains(&id) {
                    list.push(id);
                }
            }
            rest = after;
        }
    }
    // `\bfile_00000000[a-f0-9]{24}\b`
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index + 37 <= bytes.len() {
        let candidate = &text[index..index + 37];
        if candidate.starts_with("file_00000000")
            && candidate[13..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            let boundary_before = index == 0 || !is_word_byte(bytes[index - 1]);
            let boundary_after = index + 37 == bytes.len() || !is_word_byte(bytes[index + 37]);
            if boundary_before && boundary_after && !file_ids.iter().any(|id| id == candidate) {
                file_ids.push(candidate.to_string());
            }
        }
        index += 1;
    }
    let conversation_id = conversation_id_from_sse(text).unwrap_or_default();
    (file_ids, sediment_ids, conversation_id)
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

// ── Image sniffing ─────────────────────────────────────────────────────────

/// `MAX_IMAGE_DECODE_EDGE`.
pub const MAX_IMAGE_DECODE_EDGE: u64 = 11_264;
/// `MAX_IMAGE_PIXELS`.
pub const MAX_IMAGE_PIXELS: u64 = 40 * 1000 * 1000;

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn le_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// `pngDimensions`.
fn png_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 24 || be_u32(bytes, 0)? != 0x8950_4e47 {
        return None;
    }
    Some((be_u32(bytes, 16)? as u64, be_u32(bytes, 20)? as u64))
}

/// `gifDimensions`.
fn gif_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 10 || bytes.get(0..3)? != b"GIF" {
        return None;
    }
    Some((le_u16(bytes, 6)? as u64, le_u16(bytes, 8)? as u64))
}

/// `webpDimensions`.
fn webp_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 30 || bytes.get(0..4)? != b"RIFF" || bytes.get(8..12)? != b"WEBP" {
        return None;
    }
    match bytes.get(12..16)? {
        b"VP8X" => {
            let width = 1 + u64::from(
                (u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16))
                    & 0x00ff_ffff,
            );
            let height = 1 + u64::from(
                (u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16))
                    & 0x00ff_ffff,
            );
            Some((width, height))
        }
        b"VP8 " => Some((
            u64::from(le_u16(bytes, 26)? & 0x3fff),
            u64::from(le_u16(bytes, 28)? & 0x3fff),
        )),
        b"VP8L" => {
            if bytes.len() < 25 {
                return None;
            }
            let packed = le_u32(bytes, 21)?;
            Some((
                u64::from((packed & 0x3fff) + 1),
                u64::from(((packed >> 14) & 0x3fff) + 1),
            ))
        }
        _ => None,
    }
}

/// `jpegDimensions` — walk the marker chain to the first SOF.
fn jpeg_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] != 0xd8 {
        return None;
    }
    let mut offset = 2usize;
    while offset + 9 < bytes.len() {
        if bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        let marker = bytes[offset + 1];
        let is_sof = matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf);
        if is_sof {
            let height = u16::from_be_bytes(bytes.get(offset + 5..offset + 7)?.try_into().ok()?);
            let width = u16::from_be_bytes(bytes.get(offset + 7..offset + 9)?.try_into().ok()?);
            return Some((u64::from(width), u64::from(height)));
        }
        if marker == 0xd8 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        let length = u16::from_be_bytes(bytes.get(offset + 2..offset + 4)?.try_into().ok()?);
        offset += 2 + usize::from(length);
    }
    None
}

/// `sniffImageFormat` — `"png" | "jpeg" | "gif" | "webp"`.
pub fn sniff_image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && be_u32(bytes, 0) == Some(0x8950_4e47) {
        return Some("png");
    }
    if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 {
        return Some("jpeg");
    }
    if bytes.len() >= 3 && bytes.get(0..3) == Some(b"GIF") {
        return Some("gif");
    }
    if bytes.len() >= 12 && bytes.get(0..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some("webp");
    }
    None
}

/// `sniffImageDimensions` — `(width, height)` or `None`.
pub fn sniff_image_dimensions(bytes: &[u8]) -> Option<(u64, u64)> {
    png_dimensions(bytes)
        .or_else(|| jpeg_dimensions(bytes))
        .or_else(|| gif_dimensions(bytes))
        .or_else(|| webp_dimensions(bytes))
}

// ── Credentials ────────────────────────────────────────────────────────────

/// A cookie in a Playwright storage state.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires: f64,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: String,
}

/// A validated storage state — the cookie jar and the origins.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StorageState {
    pub cookies: Vec<StorageCookie>,
    pub origins: Vec<Value>,
}

fn is_first_party_host(host: &str) -> bool {
    let host = host.to_lowercase();
    let host = host.strip_prefix('.').unwrap_or(&host);
    FIRST_PARTY_COOKIE_HOSTS
        .iter()
        .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

/// `validateCookie` + `validateOrigin` + the `__Host-` normalisation.
pub fn normalize_storage_state(value: &Value) -> Result<StorageState, String> {
    let object = value
        .as_object()
        .ok_or("ChatGPT Web browser storage state is invalid")?;
    let cookies = object
        .get("cookies")
        .and_then(Value::as_array)
        .ok_or("ChatGPT Web browser storage state is invalid")?;
    let origins = object
        .get("origins")
        .and_then(Value::as_array)
        .ok_or("ChatGPT Web browser storage state is invalid")?;

    let mut parsed: Vec<StorageCookie> = Vec::new();
    for cookie in cookies {
        let item = cookie
            .as_object()
            .ok_or("ChatGPT Web browser storage state contains an invalid cookie")?;
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let value = item.get("value").and_then(Value::as_str);
        let domain = item.get("domain").and_then(Value::as_str);
        let path = item.get("path").and_then(Value::as_str);
        let expires = item.get("expires").and_then(Value::as_f64);
        let http_only = item.get("httpOnly").and_then(Value::as_bool);
        let secure = item.get("secure").and_then(Value::as_bool);
        let same_site = item.get("sameSite").and_then(Value::as_str);
        let (
            Some(name),
            Some(value),
            Some(domain),
            Some(path),
            Some(expires),
            Some(http_only),
            Some(secure),
            Some(same_site),
        ) = (
            name, value, domain, path, expires, http_only, secure, same_site,
        )
        else {
            return Err("ChatGPT Web browser storage state contains an invalid cookie".into());
        };
        if !path.starts_with('/') || !matches!(same_site, "Strict" | "Lax" | "None") {
            return Err("ChatGPT Web browser storage state contains an invalid cookie".into());
        }
        if !is_first_party_host(domain) {
            return Err(
                "ChatGPT Web browser storage state contains a foreign cookie domain".into(),
            );
        }
        parsed.push(StorageCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: path.to_string(),
            expires,
            http_only,
            secure,
            same_site: same_site.to_string(),
        });
    }

    for origin in origins {
        let item = origin
            .as_object()
            .ok_or("ChatGPT Web browser storage state contains an invalid origin")?;
        let origin_text = item
            .get("origin")
            .and_then(Value::as_str)
            .ok_or("ChatGPT Web browser storage state contains an invalid origin")?;
        let storage = item
            .get("localStorage")
            .and_then(Value::as_array)
            .ok_or("ChatGPT Web browser storage state contains an invalid origin")?;
        let (scheme, rest) = origin_text
            .split_once("://")
            .ok_or("ChatGPT Web browser storage state contains a foreign origin")?;
        let host = rest.split(['/', ':']).next().unwrap_or("");
        if scheme != "https" || !is_first_party_host(host) {
            return Err("ChatGPT Web browser storage state contains a foreign origin".into());
        }
        for entry in storage {
            let entry = entry
                .as_object()
                .ok_or("ChatGPT Web browser storage state contains invalid local storage")?;
            if entry.get("name").and_then(Value::as_str).is_none()
                || entry.get("value").and_then(Value::as_str).is_none()
            {
                return Err(
                    "ChatGPT Web browser storage state contains invalid local storage".into(),
                );
            }
        }
    }

    // `__Host-` cookies must be host-only: no Domain attribute, Path=/, Secure.
    for cookie in parsed.iter_mut() {
        if cookie.name.starts_with("__Host-") {
            cookie.domain = cookie.domain.trim_start_matches('.').to_string();
            cookie.path = "/".into();
            cookie.secure = true;
        }
    }

    Ok(StorageState {
        cookies: parsed,
        origins: origins.clone(),
    })
}

/// `chatGptWebStorageStateFromCookieHeader(raw)`.
pub fn storage_state_from_cookie_header(raw: &str) -> Result<StorageState, String> {
    let trimmed = raw.trim();
    let header = trimmed
        .strip_prefix("Cookie:")
        .or_else(|| trimmed.strip_prefix("cookie:"))
        .unwrap_or(trimmed)
        .trim();
    if header.is_empty() {
        return Err("ChatGPT Web Cookie header is empty".into());
    }

    // Bare session-token value (JWE payload — no `name=` at all).
    if !header.contains('=') {
        return normalize_storage_state(&json!({
            "cookies": [{
                "name": "__Secure-next-auth.session-token",
                "value": header,
                "domain": ".chatgpt.com",
                "path": "/",
                "expires": -1,
                "httpOnly": true,
                "secure": true,
                "sameSite": "Lax",
            }],
            "origins": [],
        }));
    }

    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in header.split(';') {
        let part = part.trim_start();
        let Some(separator) = part.find('=') else {
            return Err("ChatGPT Web Cookie header contains an invalid cookie".into());
        };
        if separator == 0 {
            return Err("ChatGPT Web Cookie header contains an invalid cookie".into());
        }
        pairs.push((
            part[..separator].trim().to_string(),
            part[separator + 1..].to_string(),
        ));
    }

    // `/^__Secure-next-auth\.session-token(?:\.\d+)?$/` — the suffix has to be
    // *absent* or all digits, and a name without the prefix never matches.
    let has_session_token = pairs.iter().any(|(name, _)| {
        let Some(rest) = name.strip_prefix("__Secure-next-auth.session-token") else {
            return false;
        };
        rest.is_empty() || (rest.starts_with('.') && rest[1..].bytes().all(|b| b.is_ascii_digit()))
    });
    if !has_session_token {
        // The source guards this with `header.includes(";") || header.includes("=")`,
        // and a header reaching this point always contains `=`, so the fallback
        // below it is unreachable. The rejection is the contract.
        return Err("ChatGPT Web Cookie header is missing __Secure-next-auth.session-token".into());
    }

    let cookies: Vec<Value> = pairs
        .iter()
        .map(|(name, value)| {
            json!({
                "name": name,
                "value": value,
                "domain": ".chatgpt.com",
                "path": "/",
                "expires": -1,
                "httpOnly": name.starts_with("__Secure-") || name.starts_with("__Host-"),
                "secure": true,
                "sameSite": "Lax",
            })
        })
        .collect();
    normalize_storage_state(&json!({"cookies": cookies, "origins": []}))
}

/// `readStorageState(credentials)` — a JSON state, a cookie header, or a bare
/// token, in that order of detection.
pub fn read_storage_state(credentials: &Value) -> Result<StorageState, String> {
    let raw = credentials
        .pointer("/providerSpecificData/storageState")
        .or_else(|| credentials.get("apiKey"));
    match raw {
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.starts_with('{') {
                let parsed: Value = serde_json::from_str(trimmed)
                    .map_err(|_| "ChatGPT Web browser storage state JSON is invalid".to_string())?;
                return normalize_storage_state(&parsed)
                    .map_err(|_| "ChatGPT Web browser storage state JSON is invalid".to_string());
            }
            storage_state_from_cookie_header(trimmed)
        }
        Some(other) => normalize_storage_state(other),
        None => Err("ChatGPT Web clean-room adapter requires credentials".into()),
    }
}

/// `cookieHeader(storageState)` — the request `Cookie` header.
pub fn cookie_header(state: &StorageState) -> String {
    state
        .cookies
        .iter()
        .map(|cookie| format!("{}={}", cookie.name, cookie.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `testConnection(credentials)`.
pub fn test_connection(credentials: &Value) -> bool {
    let raw = credentials
        .pointer("/providerSpecificData/storageState")
        .or_else(|| credentials.get("apiKey"));
    let Some(Value::String(text)) = raw else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('{') {
        return serde_json::from_str::<Value>(trimmed).is_ok();
    }
    trimmed.contains("__Secure-next-auth.session-token") || is_jwe(trimmed)
}

/// `^[\w-]+\.[\w-]+\.[\w-]+$`.
fn is_jwe(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

// ── Model selection ────────────────────────────────────────────────────────

/// The model picker state (`adapter.resolveSelection`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// The Free tier toggle, no picker.
    Free { think_enabled: bool },
    /// A picker label plus the effort index.
    Picker {
        model_label: String,
        effort_index: u8,
    },
}

/// `normalizedModel(value)`.
fn normalized_model(value: &str) -> String {
    let trimmed = value.trim().to_lowercase();
    let stripped = trimmed
        .strip_prefix("chatgpt-web/")
        .or_else(|| trimmed.strip_prefix("cgpt-web/"))
        .unwrap_or(&trimmed);
    stripped.replace('.', "-")
}

/// `reasoningEffort(body)`.
fn reasoning_effort(body: &Value) -> Option<String> {
    if let Some(text) = body.get("reasoning_effort").and_then(Value::as_str) {
        return Some(text.to_lowercase());
    }
    body.pointer("/reasoning/effort")
        .and_then(Value::as_str)
        .map(str::to_lowercase)
}

/// `effortIndex(effort)`.
fn effort_index(effort: Option<&str>) -> Result<u8, String> {
    match effort {
        None | Some("medium") => Ok(1),
        Some("none") | Some("off") | Some("minimal") | Some("low") => Ok(0),
        Some("high") => Ok(2),
        Some("xhigh") | Some("max") => Ok(3),
        Some(other) => Err(format!(
            "ChatGPT Web clean-room adapter does not support reasoning effort {other}"
        )),
    }
}

/// `resolveSelection(model, body)`.
pub fn resolve_selection(model: &str, body: &Value) -> Result<Selection, String> {
    let normalized = normalized_model(model);
    let effort = reasoning_effort(body);
    let picker = |label: &str, index: u8| Selection::Picker {
        model_label: label.to_string(),
        effort_index: index,
    };
    match normalized.as_str() {
        "gpt-5-6-luna-free" => Ok(Selection::Free {
            think_enabled: false,
        }),
        "gpt-5-6-luna-free-thinking" => Ok(Selection::Free {
            think_enabled: true,
        }),
        "gpt-5-6-pro" => Ok(picker("GPT-5.6 Sol", 4)),
        "gpt-5-6-instant" | "gpt-5-6" => Ok(picker("GPT-5.6 Sol", 0)),
        "gpt-5-6-thinking" | "gpt-5-6-sol" => {
            Ok(picker("GPT-5.6 Sol", effort_index(effort.as_deref())?))
        }
        "gpt-5-5-pro" => Ok(picker("GPT-5.5", 4)),
        "gpt-5-5-instant" => Ok(picker("GPT-5.5", 0)),
        "gpt-5-5" | "gpt-5-5-thinking" => Ok(picker("GPT-5.5", effort_index(effort.as_deref())?)),
        _ => Err(format!(
            "ChatGPT Web clean-room adapter received an unsupported model: {model}"
        )),
    }
}

/// `resolveChatGptWebPluginHints(value)`.
pub fn plugin_hints(value: Option<&Value>) -> Vec<String> {
    let list: Vec<String> = match value {
        None | Some(Value::Null) => return Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(text)) => text.split([',', '\n']).map(str::to_string).collect(),
        Some(_) => return Vec::new(),
    };
    let mut seen: Vec<String> = Vec::new();
    let mut hints: Vec<String> = Vec::new();
    for raw in list {
        let hint = raw.trim().to_string();
        let valid = hint.strip_prefix("plugin:").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
        if !valid || seen.contains(&hint) {
            continue;
        }
        seen.push(hint.clone());
        hints.push(hint);
    }
    hints
}

// ── Response writers ───────────────────────────────────────────────────────

/// `statusForAdapterError(message)`.
pub fn status_for_adapter_error(message: &str) -> u16 {
    let lower = message.to_lowercase();
    if lower.contains("storage state")
        || lower.contains("credentials")
        || lower.contains("connection id")
    {
        return 401;
    }
    let rate_limited = [
        "http 429",
        "http_429",
        "http-429",
        "status 429",
        "ratelimit",
        "rate limit",
        "rate_limit",
        "rate-limited",
        "rate limited",
        "quota exhausted",
        "quota reached",
        "quota exceeded",
        "image limit reached",
        "image limit exceeded",
        "image upload limit reached",
        "upload limit reached",
        "upload limit exceeded",
        "usage limit reached",
        "usage limit exceeded",
        "reached your image limit",
        "reached your upload limit",
        "reached your usage limit",
    ];
    if rate_limited.iter().any(|needle| lower.contains(needle)) {
        return 429;
    }
    if [
        "request",
        "messages",
        "prompt",
        "model",
        "tools",
        "text content",
        "reasoning effort",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return 400;
    }
    502
}

/// `buildChatGptWebOpenAiResponse(model, {text}, stream=false)` — the JSON
/// completion.
pub fn openai_response(model: &str, text: &str, id: &str, created: i64) -> Value {
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
    })
}

/// The streaming form: role chunk, one content chunk, terminal chunk, `[DONE]`.
pub fn openai_stream_frames(model: &str, text: &str, id: &str, created: i64) -> Vec<String> {
    let chunk = |delta: Value, finish: Value| {
        format!(
            "data: {}\n\n",
            json!({
                "id": id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            })
        )
    };
    vec![
        chunk(json!({"role": "assistant"}), Value::Null),
        chunk(json!({"content": text}), Value::Null),
        chunk(json!({}), json!("stop")),
        "data: [DONE]\n\n".into(),
    ]
}

/// `MISSING_BROWSER` — the 503 body when the host has no Chrome.
pub const NO_BROWSER_MESSAGE: &str = "ChatGPT Web requires a Chrome/Chromium browser (headed). \
     Install Google Chrome on the host (or set CHATGPT_WEB_CHROME_PATH), and run \
     `npx playwright-core install chromium`.";

/// Strip a `data:` URI down to `(mime, base64)`; anything else is left alone.
pub fn split_data_uri(value: &str) -> Option<(String, String)> {
    let rest = value.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta.split(';').next().unwrap_or("image/png").to_string();
    Some((mime, payload.to_string()))
}

/// Sum of UTF-8 byte lengths — `new TextEncoder().encode(s).byteLength`.
pub fn utf8_len(value: &str) -> usize {
    value.len()
}

/// UTF-16 length, for anything the source measured in JS string units.
pub fn utf16_len(value: &str) -> usize {
    utf16::len(value)
}

/// Find the tag blocks the direct-conversation bridge uses.
pub fn direct_frames(text: &str) -> usize {
    find_tag_blocks(text, "<tool>", "</tool>").len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(picks: &[f64]) -> FingerprintInput {
        FingerprintInput {
            user_agent: "UA/1.0".into(),
            now_ms: 1_700_000_000_000,
            offset_minutes: 0,
            uuid: "11111111-2222-4333-8444-555555555555".into(),
            choice: FingerprintChoice {
                picks: picks.to_vec(),
            },
        }
    }

    #[test]
    fn the_sentinel_hash_matches_the_fnv_avalanche() {
        // Pinned against the JS implementation (FNV-1a + three avalanche rounds).
        assert_eq!(sentinel_hash(""), "ab3e7c0b");
        assert_eq!(sentinel_hash("abc"), "1cc93dbc");
        assert_eq!(sentinel_hash("gAAAAAB-test"), sentinel_hash("gAAAAAB-test"));
        assert_eq!(sentinel_hash("x").len(), 8);
    }

    #[test]
    fn the_fingerprint_has_the_source_s_slot_count_and_the_minus_sign() {
        let slots = build_fingerprint(&input(&[0.0, 0.0, 0.0, 0.0]));
        // The source's own comment says 24; its literal carries 25.
        assert_eq!(slots.len(), 25);
        assert_eq!(slots[0], json!(2080));
        assert_eq!(slots[16], json!(8));
        let joined = slots[10].as_str().unwrap();
        assert!(joined.contains('\u{2212}'), "U+2212, not a hyphen");
        assert_eq!(joined, "userAgent\u{2212}UA/1.0");
    }

    #[test]
    fn the_prepare_token_sets_the_counter_slots() {
        let token = build_prepare_token(&input(&[0.0, 0.0, 0.0, 0.0]));
        assert!(token.starts_with("gAAAAAC"));
        use base64::Engine as _;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&token[PREPARE_PREFIX.len()..])
            .expect("base64");
        let slots: Value = serde_json::from_slice(&decoded).expect("json");
        assert_eq!(slots[3], json!(1));
        assert_eq!(slots[9], json!(0));
    }

    #[test]
    fn proof_of_work_finds_a_counter_under_the_difficulty() {
        let mut elapsed = || 0.0;
        let token = solve_proof_of_work("seed", "0", &input(&[0.0, 0.0, 0.0, 0.0]), &mut elapsed)
            .expect("solved");
        assert!(token.starts_with("gAAAAAB"));
        assert!(token.ends_with("~S"));
    }

    #[test]
    fn proof_of_work_rejects_missing_inputs_and_gives_up_on_impossible_ones() {
        let mut elapsed = || 0.0;
        assert!(solve_proof_of_work("", "0", &input(&[]), &mut elapsed).is_none());
        assert!(solve_proof_of_work("seed", "", &input(&[]), &mut elapsed).is_none());
        // "00000000" is only reachable by a hash below it; no counter matches.
        let impossible = solve_proof_of_work("seed", "00000000", &input(&[]), &mut elapsed);
        assert!(impossible.is_none());
    }

    #[test]
    fn requirements_yield_tokens_and_turnstile_is_reported() {
        let requirements = json!({"token": "req-token", "proofofwork": {"required": false}});
        match sentinel_tokens_from_requirements(&requirements, &input(&[]), || 0.0) {
            SentinelOutcome::Tokens(tokens) => {
                assert_eq!(tokens.requirements.as_deref(), Some("req-token"));
                assert_eq!(tokens.proof, None);
            }
            other => panic!("unexpected: {other:?}"),
        }
        let turnstile = json!({"token": "t", "turnstile": {"required": true}});
        assert_eq!(
            sentinel_tokens_from_requirements(&turnstile, &input(&[]), || 0.0),
            SentinelOutcome::TurnstileRequired
        );
    }

    #[test]
    fn a_requirements_proof_challenge_is_solved() {
        let requirements = json!({
            "token": "t",
            "proofofwork": {"required": true, "seed": "s", "difficulty": "0"},
        });
        match sentinel_tokens_from_requirements(&requirements, &input(&[]), || 0.0) {
            SentinelOutcome::Tokens(tokens) => {
                assert!(tokens.proof.expect("proof").starts_with("gAAAAAB"))
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn an_encoded_item_splits_events_and_data() {
        let events = parse_encoded_item("event: delta\ndata: {\"p\":\"/a\"}\n\ndata: [DONE]\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event, "delta");
        assert_eq!(events[0].json.as_ref().unwrap()["p"], "/a");
        assert!(events[1].done);
        assert_eq!(events[1].event, "message");
    }

    #[test]
    fn the_delta_decoder_applies_adds_and_appends() {
        let mut decoder = DeltaDecoder::new();
        decoder
            .ingest("event: delta_encoding\ndata: \"v1\"\n\n")
            .expect("encoding");
        decoder
            .ingest("event: delta\ndata: {\"o\":\"add\",\"p\":\"\",\"v\":{\"message\":{\"text\":\"he\"}}}\n\n")
            .expect("root add");
        decoder
            .ingest(
                "event: delta\ndata: {\"o\":\"append\",\"p\":\"/message/text\",\"v\":\"llo\"}\n\n",
            )
            .expect("append");
        assert_eq!(decoder.snapshot()["message"]["text"], "hello");
    }

    #[test]
    fn a_delta_rejects_prototype_keys_and_bad_pointers() {
        let mut decoder = DeltaDecoder::new();
        decoder
            .ingest("event: delta_encoding\ndata: \"v1\"\n\n")
            .expect("encoding");
        assert!(decoder
            .ingest("event: delta\ndata: {\"o\":\"add\",\"p\":\"\",\"v\":{\"__proto__\":{\"x\":1}}}\n\n")
            .is_err());
        decoder
            .ingest("event: delta\ndata: {\"o\":\"add\",\"p\":\"\",\"v\":{}}\n\n")
            .expect("root");
        assert!(decoder
            .ingest("event: delta\ndata: {\"o\":\"add\",\"p\":\"/a/b\",\"v\":1}\n\n")
            .is_err());
    }

    #[test]
    fn a_finished_direct_conversation_yields_its_text() {
        let document = json!({
            "message": {
                "author": {"role": "assistant"},
                "content": {"content_type": "text", "parts": ["hello ", "world"]},
                "status": "finished_successfully",
                "end_turn": true,
            },
        });
        // The ids ride the payload's own top level, not the document the delta
        // installs — that is where the source reads them from.
        let sse = format!(
            "event: delta_encoding\ndata: \"v1\"\n\nevent: delta\ndata: {}\n\ndata: [DONE]\n\n",
            json!({
                "o": "add",
                "p": "",
                "v": document,
                "conversation_id": "0f0e0d0c-0b0a-4908-8706-050403020100",
                "turn_exchange_id": "turn-1",
            })
        );
        let turn = parse_direct_conversation(&sse).expect("turn");
        assert_eq!(turn.text, "hello world");
        assert_eq!(turn.conversation_id, "0f0e0d0c-0b0a-4908-8706-050403020100");
        assert_eq!(turn.turn_exchange_id, "turn-1");
    }

    #[test]
    fn an_unfinished_document_reports_what_was_missing() {
        let document = json!({"message": {"author": {"role": "user"}, "content": {"content_type": "text", "parts": ["x"]}}});
        let sse = format!(
            "event: delta_encoding\ndata: \"v1\"\n\nevent: delta\ndata: {}\n\n",
            json!({"o": "add", "p": "", "v": document})
        );
        let error = parse_direct_conversation(&sse).unwrap_err();
        assert!(error.starts_with("ChatGPT Web assistant document is incomplete"));
        assert!(error.contains("\"role\":\"user\""));
    }

    #[test]
    fn an_empty_direct_stream_is_an_error() {
        assert_eq!(
            parse_direct_conversation("   ").unwrap_err(),
            "ChatGPT Web direct conversation returned an empty stream"
        );
    }

    #[test]
    fn the_http_prompt_leads_and_trails_the_tool_order() {
        let body = json!({
            "messages": [{"role": "user", "content": "list files"}],
            "tools": [{"type": "function", "function": {"name": "bash"}}],
        });
        let prompt = build_http_prompt(&body, "nonce1234").expect("prompt");
        assert!(prompt.has_tools);
        assert!(prompt.prompt.starts_with(TOOL_LEAD));
        assert!(prompt.prompt.ends_with(TOOL_ORDER));
        assert!(prompt.prompt.contains("list files"));
    }

    #[test]
    fn tool_results_suppress_the_forced_order() {
        let body = json!({
            "messages": [
                {"role": "user", "content": "list"},
                {"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]},
                {"role": "tool", "tool_call_id": "c1", "content": "a.txt"},
            ],
            "tools": [{"type": "function", "function": {"name": "bash"}}],
        });
        let prompt = build_http_prompt(&body, "n").expect("prompt");
        assert!(!prompt.prompt.starts_with(TOOL_LEAD));
        assert!(prompt.prompt.contains("Tool result (c1): a.txt"));
        assert!(prompt.prompt.contains("<tool>{\"name\":\"bash\""));
    }

    #[test]
    fn a_plain_single_turn_is_left_verbatim() {
        let body = json!({"messages": [{"role": "user", "content": "hello there"}]});
        let prompt = build_http_prompt(&body, "").expect("prompt");
        assert!(!prompt.has_tools);
        assert_eq!(prompt.prompt, "hello there");
    }

    #[test]
    fn empty_messages_and_empty_text_are_rejected() {
        assert_eq!(
            build_http_prompt(&json!({"messages": []}), "").unwrap_err(),
            "ChatGPT Web requires messages"
        );
        assert_eq!(
            build_http_prompt(
                &json!({"messages": [{"role": "user", "content": "  "}]}),
                ""
            )
            .unwrap_err(),
            "ChatGPT Web requires non-empty text"
        );
    }

    #[test]
    fn the_prepare_and_conversation_bodies_carry_the_expected_fields() {
        let prepare = prepare_body("parent", "query", "hi");
        assert_eq!(prepare["action"], "next");
        assert_eq!(prepare["partial_query"]["content"]["parts"][0], "hi");
        assert_eq!(prepare["client_prepare_state"], "success");

        let conversation = conversation_body("msg", "parent", "hi", 1_700_000_000_500);
        assert_eq!(conversation["client_prepare_state"], "sent");
        assert_eq!(
            conversation["messages"][0]["create_time"],
            json!(1_700_000_000.5)
        );
        assert_eq!(conversation["force_parallel_switch"], "auto");
    }

    #[test]
    fn the_image_body_appends_the_aspect_hint() {
        let body = image_conversation_body("m", "p", "a cat", Some("16:9"), 0);
        assert_eq!(
            body["messages"][0]["content"]["parts"][0],
            "a cat (aspect ratio 16:9)"
        );
        assert_eq!(body["system_hints"][0], "picture_v2");
        let no_hint = image_conversation_body("m", "p", "a cat", None, 0);
        assert_eq!(no_hint["messages"][0]["content"]["parts"][0], "a cat");
    }

    #[test]
    fn an_incomplete_turn_is_still_polling_and_a_complete_one_is_not() {
        let document = json!({
            "mapping": {
                "a": {"message": {"author": {"role": "assistant"}, "content": {"content_type": "text", "parts": ["hi"]}, "metadata": {"is_complete": false}}},
            },
        });
        assert_eq!(finished_assistant_text(&document), None);

        let complete = json!({
            "mapping": {
                "a": {"message": {"author": {"role": "assistant"}, "content": {"content_type": "text", "parts": ["hi"]}, "metadata": {"is_complete": true}}},
            },
        });
        let turn = finished_assistant_text(&complete).expect("finished");
        assert_eq!(turn.text, "hi");
        assert_eq!(turn.error_text, "");
    }

    #[test]
    fn an_errored_turn_surfaces_its_text_separately() {
        let document = json!({
            "mapping": {
                "a": {"message": {"author": {"role": "assistant"}, "content": {"content_type": "text", "parts": ["refused"]}, "metadata": {"is_complete": true, "is_error": true}}},
            },
        });
        let turn = finished_assistant_text(&document).expect("finished");
        assert_eq!(turn.text, "refused");
        assert_eq!(turn.error_text, "refused");
    }

    #[test]
    fn the_conversation_id_is_read_out_of_the_sse_body() {
        let text = "data: {\"conversation_id\": \"0f0e0d0c-0b0a-4908-8706-050403020100\"}\n\n";
        assert_eq!(
            conversation_id_from_sse(text).as_deref(),
            Some("0f0e0d0c-0b0a-4908-8706-050403020100")
        );
        assert_eq!(conversation_id_from_sse("no id here"), None);
        // A malformed id must not be accepted.
        assert_eq!(
            conversation_id_from_sse("\"conversation_id\":\"short\""),
            None
        );
    }

    #[test]
    fn image_ids_are_collected_in_order_and_deduplicated() {
        let text = "a file-service://abc-1 b file-service://abc-1 c sediment://sed-1 \
                    file_00000000a1b2c3d4e5f60718293a4b5c";
        let (files, sediments, _) = collect_image_ids(text);
        assert_eq!(
            files,
            vec!["abc-1", "file_00000000a1b2c3d4e5f60718293a4b5c"]
        );
        assert_eq!(sediments, vec!["sed-1"]);
    }

    #[test]
    fn the_image_sniffer_reads_png_gif_webp_and_jpeg() {
        let mut png = vec![0u8; 24];
        png[..8].copy_from_slice(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
        png[16..20].copy_from_slice(&640u32.to_be_bytes());
        png[20..24].copy_from_slice(&480u32.to_be_bytes());
        assert_eq!(sniff_image_format(&png), Some("png"));
        assert_eq!(sniff_image_dimensions(&png), Some((640, 480)));

        let mut gif = vec![0u8; 10];
        gif[0..3].copy_from_slice(b"GIF");
        gif[6..8].copy_from_slice(&32u16.to_le_bytes());
        gif[8..10].copy_from_slice(&16u16.to_le_bytes());
        assert_eq!(sniff_image_format(&gif), Some("gif"));
        assert_eq!(sniff_image_dimensions(&gif), Some((32, 16)));

        let mut webp = vec![0u8; 30];
        webp[0..4].copy_from_slice(b"RIFF");
        webp[8..12].copy_from_slice(b"WEBP");
        webp[12..16].copy_from_slice(b"VP8X");
        webp[24] = 99; // width - 1 == 99 -> 100
        webp[27] = 49; // height - 1 == 49 -> 50
        assert_eq!(sniff_image_format(&webp), Some("webp"));
        assert_eq!(sniff_image_dimensions(&webp), Some((100, 50)));

        // SOI, an APP0 with a minimal 2-byte length, then SOF0 carrying height
        // and width at length+3 / length+5. Verified against `imageSniff.js`
        // returning `{width: 640, height: 480}` for this exact byte string.
        let jpeg = vec![
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 17, 8, 1, 0xe0, 2, 0x80, 0, 0, 0,
        ];
        assert_eq!(sniff_image_format(&jpeg), Some("jpeg"));
        assert_eq!(sniff_image_dimensions(&jpeg), Some((640, 480)));

        assert_eq!(sniff_image_format(b"not an image"), None);
    }

    #[test]
    fn a_cookie_header_becomes_a_storage_state() {
        let state = storage_state_from_cookie_header(
            "Cookie: __Secure-next-auth.session-token=abc; _puid=user-1",
        )
        .expect("state");
        assert_eq!(state.cookies.len(), 2);
        assert_eq!(state.cookies[0].name, "__Secure-next-auth.session-token");
        assert!(state.cookies[0].http_only);
        assert!(!state.cookies[1].http_only);
        assert_eq!(
            cookie_header(&state),
            "__Secure-next-auth.session-token=abc; _puid=user-1"
        );
    }

    #[test]
    fn a_bare_token_becomes_the_session_cookie() {
        let state = storage_state_from_cookie_header("a.b.c").expect("state");
        assert_eq!(state.cookies.len(), 1);
        assert_eq!(state.cookies[0].name, "__Secure-next-auth.session-token");
        assert_eq!(state.cookies[0].value, "a.b.c");
    }

    #[test]
    fn a_cookie_header_without_the_session_token_is_rejected() {
        let error = storage_state_from_cookie_header("_puid=only-this").unwrap_err();
        assert!(error.contains("missing __Secure-next-auth.session-token"));
        assert_eq!(
            storage_state_from_cookie_header("   ").unwrap_err(),
            "ChatGPT Web Cookie header is empty"
        );
    }

    #[test]
    fn a_foreign_cookie_domain_is_rejected() {
        let value = json!({
            "cookies": [{
                "name": "x", "value": "y", "domain": ".evil.example", "path": "/",
                "expires": -1, "httpOnly": false, "secure": true, "sameSite": "Lax",
            }],
            "origins": [],
        });
        assert_eq!(
            normalize_storage_state(&value).unwrap_err(),
            "ChatGPT Web browser storage state contains a foreign cookie domain"
        );
    }

    #[test]
    fn host_prefixed_cookies_lose_their_domain() {
        let value = json!({
            "cookies": [{
                "name": "__Host-next-auth.csrf-token", "value": "y", "domain": ".chatgpt.com",
                "path": "/nope", "expires": -1, "httpOnly": false, "secure": false,
                "sameSite": "Strict",
            }],
            "origins": [],
        });
        let state = normalize_storage_state(&value).expect("state");
        assert_eq!(state.cookies[0].domain, "chatgpt.com");
        assert_eq!(state.cookies[0].path, "/");
        assert!(state.cookies[0].secure);
    }

    #[test]
    fn a_foreign_origin_is_rejected() {
        let value = json!({
            "cookies": [],
            "origins": [{"origin": "https://evil.example", "localStorage": []}],
        });
        assert_eq!(
            normalize_storage_state(&value).unwrap_err(),
            "ChatGPT Web browser storage state contains a foreign origin"
        );
    }

    #[test]
    fn test_connection_accepts_the_three_input_shapes() {
        assert!(test_connection(
            &json!({"apiKey": "{\"cookies\":[],\"origins\":[]}"})
        ));
        assert!(test_connection(
            &json!({"apiKey": "__Secure-next-auth.session-token=abc"})
        ));
        assert!(test_connection(&json!({"apiKey": "a.b.c"})));
        assert!(!test_connection(&json!({"apiKey": "nope"})));
        assert!(!test_connection(&json!({})));
    }

    #[test]
    fn the_model_map_resolves_every_advertised_id() {
        let body = json!({});
        assert_eq!(
            resolve_selection("gpt-5.6-instant", &body).unwrap(),
            Selection::Picker {
                model_label: "GPT-5.6 Sol".into(),
                effort_index: 0
            }
        );
        assert_eq!(
            resolve_selection("chatgpt-web/gpt-5-6-luna-free", &body).unwrap(),
            Selection::Free {
                think_enabled: false
            }
        );
        assert_eq!(
            resolve_selection("gpt-5-5-thinking", &json!({"reasoning_effort": "high"})).unwrap(),
            Selection::Picker {
                model_label: "GPT-5.5".into(),
                effort_index: 2
            }
        );
        assert!(resolve_selection("gpt-3.5", &body).is_err());
    }

    #[test]
    fn an_unsupported_effort_fails_closed() {
        let error = resolve_selection("gpt-5-6-thinking", &json!({"reasoning_effort": "insane"}))
            .unwrap_err();
        assert!(error.contains("does not support reasoning effort insane"));
    }

    #[test]
    fn plugin_hints_are_validated_and_deduplicated() {
        let hints = plugin_hints(Some(&json!(
            "plugin:a, plugin:b\nplugin:a, bad, plugin:c d"
        )));
        assert_eq!(hints, vec!["plugin:a", "plugin:b"]);
        assert!(plugin_hints(None).is_empty());
        assert!(plugin_hints(Some(&json!([1, 2]))).is_empty());
    }

    #[test]
    fn adapter_errors_map_to_the_source_statuses() {
        assert_eq!(status_for_adapter_error("storage state is bad"), 401);
        assert_eq!(status_for_adapter_error("HTTP 429 from upstream"), 429);
        assert_eq!(status_for_adapter_error("rate limit exceeded"), 429);
        assert_eq!(status_for_adapter_error("quota exhausted"), 429);
        assert_eq!(status_for_adapter_error("bad prompt"), 400);
        assert_eq!(status_for_adapter_error("something else"), 502);
    }

    #[test]
    fn the_json_and_stream_writers_match_the_openai_shape() {
        let response = openai_response("gpt-5.6", "hi", "chatcmpl-1", 10);
        assert_eq!(response["choices"][0]["message"]["content"], "hi");
        assert_eq!(response["object"], "chat.completion");

        let frames = openai_stream_frames("gpt-5.6", "hi", "chatcmpl-1", 10);
        assert_eq!(frames.len(), 4);
        assert!(frames[0].contains("\"role\":\"assistant\""));
        assert!(frames[1].contains("\"content\":\"hi\""));
        assert!(frames[2].contains("\"finish_reason\":\"stop\""));
        assert_eq!(frames[3], "data: [DONE]\n\n");
    }

    #[test]
    fn a_data_uri_splits_into_mime_and_payload() {
        let (mime, payload) = split_data_uri("data:image/jpeg;base64,AAAA").expect("uri");
        assert_eq!(mime, "image/jpeg");
        assert_eq!(payload, "AAAA");
        assert!(split_data_uri("https://example.com/a.png").is_none());
    }

    #[test]
    fn the_date_rendering_is_the_v8_shape() {
        // 2023-11-14T22:13:20Z is a Tuesday.
        let text = date_to_string(1_700_000_000_000, 0);
        assert_eq!(
            text,
            "Tue Nov 14 2023 22:13:20 GMT+0000 (Coordinated Universal Time)"
        );
        assert_eq!(utf16_len("héllo"), 5);
        assert_eq!(utf8_len("héllo"), 6);
    }
}
