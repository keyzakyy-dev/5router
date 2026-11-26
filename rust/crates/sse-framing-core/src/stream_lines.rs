//! Port of the stateful half of `open-sse/utils/streamHelpers.js` (ADR-057).
//!
//! | JS | Rust |
//! |---|---|
//! | `parseSSELine(line, format)` | [`parse_sse_line`] |
//! | `hasValuableContent(chunk, format)` | [`has_valuable_content`] |
//! | `ensureStreamToolCallIds(chunk, seenIds)` | [`ensure_stream_tool_call_ids`] |
//! | `fixInvalidId(parsed)` | [`fix_invalid_id`] |
//! | `buildStreamErrorBytes(status, message, clientFormat)` | [`build_stream_error_text`] |
//!
//! `buildStreamErrorBytes` returns a `Uint8Array`; here the caller owns the byte
//! buffer and gets the string (same split as `formatSSE`/ADR-046).
//!
//! The `[WARN]` console line for a short unparseable SSE line is not ported: it
//! writes to stdout, not to the stream, so it is not an observable contract.

use crate::{format_sse, SSE_DONE};
use error_core::build_error_body;
use formats_core::{CLAUDE, OLLAMA, OPENAI};
use js_number_core::js_string;
use serde_json::{json, Map, Value};
use tool_call_core::fallback_tool_call_id;

/// JS `String.prototype.trim`: `U+FEFF` is whitespace, `U+0085` is not. Same
/// local copy as `model-helpers-core` (ADR-008 rule 1: no crate for one helper).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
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
    })
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `s.slice(start)` in UTF-16 code units.
///
/// JS can split a surrogate pair here; Rust strings cannot, so an offset that
/// lands mid-pair rounds down. `parseSSELine` only ever cuts after the ASCII
/// `"data:"`, where the two agree.
fn slice_units(s: &str, start: usize) -> &str {
    let mut units = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if units >= start {
            return &s[byte_idx..];
        }
        units += ch.len_utf16();
    }
    ""
}

/// `parseSSELine(line, format = null)`.
///
/// Two doors: Ollama NDJSON (a trimmed line starting with `{`) and the standard
/// `data:` framing. Anything else is `None` — the JS `null`.
///
/// `null` is `None` on both sides of a `JSON.parse`: the source returns `null`
/// for a failed parse *and* for a literal `data: null`, so both map here to
/// `None`. `serde_json` rejects trailing garbage like `JSON.parse`; it also
/// rejects a lone-surrogate `\uD800` escape and out-of-range exponents, which JS
/// would accept — no upstream in production emits those.
pub fn parse_sse_line(line: Option<&str>, format: Option<&str>) -> Option<Value> {
    let line = line.filter(|l| !l.is_empty())?;

    if format == Some(OLLAMA) {
        let trimmed = js_trim(line);
        if trimmed.starts_with('{') {
            return serde_json::from_str::<Value>(trimmed)
                .ok()
                .filter(|v| !v.is_null());
        }
        return None;
    }

    // `line.charCodeAt(0) !== 100` — `'d'`.
    if !line.starts_with('d') {
        return None;
    }

    let data = js_trim(slice_units(line, 5));
    if data == "[DONE]" {
        return Some(json!({ "done": true }));
    }

    serde_json::from_str::<Value>(data)
        .ok()
        .filter(|v| !v.is_null())
}

/// `hasValuableContent(chunk, format)`.
///
/// OpenAI: a chunk with a truthy `choices[0].delta` counts only when that delta
/// (or the choice) carries content, reasoning, a non-empty `tool_calls`, a
/// `finish_reason`, or a `role`. Claude: a `content_block_delta` needs one of
/// `text`/`thinking`/`partial_json`. Every other shape and format is kept.
pub fn has_valuable_content(chunk: &Value, format: &str) -> bool {
    if format == OPENAI {
        let Some(choice) = chunk.get("choices").and_then(|c| c.get(0)) else {
            return has_valuable_content_other(chunk, format);
        };
        let Some(delta) = choice.get("delta").filter(|d| is_truthy(d)) else {
            return has_valuable_content_other(chunk, format);
        };
        let non_empty_string = |v: Option<&Value>| match v {
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            _ => false, // `undefined.length > 0` is false; an object has no length
        };
        return is_truthy(delta.get("content").unwrap_or(&Value::Null))
            || is_truthy(delta.get("reasoning_content").unwrap_or(&Value::Null))
            || non_empty_string(delta.get("tool_calls"))
            || choice.get("finish_reason").is_some_and(is_truthy)
            || delta.get("role").is_some_and(is_truthy);
    }

    has_valuable_content_other(chunk, format)
}

/// The Claude branch, then the "keep everything" tail.
fn has_valuable_content_other(chunk: &Value, format: &str) -> bool {
    if format == CLAUDE {
        let is_delta = chunk.get("type").and_then(Value::as_str) == Some("content_block_delta");
        let delta = chunk.get("delta");
        let non_empty = |key: &str| delta.and_then(|d| d.get(key)).is_some_and(is_truthy);
        if is_delta && !non_empty("text") && !non_empty("thinking") && !non_empty("partial_json") {
            return false;
        }
    }
    true
}

/// The state carried across chunks by `ensureStreamToolCallIds`.
///
/// A JS `Map` keyed by `tc.index` (SameValueZero). JSON only carries scalars
/// here, so linear lookup on the value is exact.
#[derive(Debug, Default, Clone)]
pub struct StreamToolCallIds {
    entries: Vec<(Value, String)>,
}

impl StreamToolCallIds {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, index: &Value) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == index)
            .map(|(_, v)| v.as_str())
    }

    fn set(&mut self, index: Value, id: String) {
        match self.entries.iter_mut().find(|(k, _)| *k == index) {
            Some(slot) => slot.1 = id,
            None => self.entries.push((index, id)),
        }
    }
}

/// `ensureStreamToolCallIds(chunk, seenIds)` — returns whether `chunk` changed.
///
/// Some providers open a new tool-call `index` in a later fragment without an
/// `id`; strict OpenAI-compatible clients abort on that. A fragment with an id
/// records it; a fragment without one reuses the id for its index or mints
/// `call_{index}_{now}`.
///
/// `now_ms` is `Date.now()`, injected per ADR-008 rule 5. It is only read when a
/// fragment actually needs a minted id.
///
/// Deviation: an array element inside `tool_calls` is skipped (JS would attach
/// an `id` property to the array, which `JSON.stringify` never shows, and would
/// still report `changed = true`).
pub fn ensure_stream_tool_call_ids(
    chunk: &mut Value,
    seen: &mut StreamToolCallIds,
    now_ms: i64,
) -> bool {
    let Some(choices) = chunk.get_mut("choices").and_then(Value::as_array_mut) else {
        return false;
    };
    let mut changed = false;

    for choice in choices.iter_mut() {
        let Some(calls) = choice
            .get_mut("delta")
            .and_then(|d| d.get_mut("tool_calls"))
            .and_then(Value::as_array_mut)
        else {
            continue;
        };

        for tc in calls.iter_mut() {
            let Some(tc) = tc.as_object_mut() else {
                continue; // `!tc || typeof tc !== "object"`
            };

            // Copied out: `seen.set` below needs `&mut seen`, not a borrow of `tc`.
            let existing_id = match tc.get("id") {
                Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
                _ => None,
            };
            let index = tc.get("index").cloned();
            if let Some(id) = existing_id {
                if let Some(index) = index {
                    seen.set(index, id);
                }
                continue;
            }

            let known = index.as_ref().and_then(|i| seen.get(i)).map(str::to_string);
            let id = known.unwrap_or_else(|| fallback_tool_call_id(index.as_ref(), now_ms));
            tc.insert("id".into(), Value::String(id.clone()));
            if let Some(index) = index {
                seen.set(index, id);
            }
            changed = true;
        }
    }

    changed
}

/// `fixInvalidId(parsed)` — rewrites a generic or too-short `id`, returns
/// whether it did.
///
/// `parsed.id = chatcmpl-{extend_fields.requestId || extend_fields.traceId || Date.now().toString(36)}`.
/// Only a string id can be "generic or too short"; a numeric id has no `.length`
/// and is left alone, exactly like the source.
///
/// A non-object `parsed` is a no-op. In JS it would throw on `parsed.id`; every
/// caller passes a parsed chunk object.
pub fn fix_invalid_id(parsed: &mut Value, now_ms: i64) -> bool {
    let Some(obj) = parsed.as_object_mut() else {
        return false;
    };

    let invalid = match obj.get("id") {
        // `parsed.id && (...)` — an empty id is falsy and is left alone.
        Some(Value::String(s)) if !s.is_empty() => {
            s == "chat" || s == "completion" || s.encode_utf16().count() < 8
        }
        _ => return false,
    };
    if !invalid {
        return false;
    }

    let fallback = ["requestId", "traceId"]
        .iter()
        .find_map(|key| {
            obj.get("extend_fields")
                .and_then(|f| f.get(*key))
                .filter(|v| is_truthy(v))
                .map(js_string)
        })
        .unwrap_or_else(|| base36(now_ms));

    obj.insert("id".into(), Value::String(format!("chatcmpl-{fallback}")));
    true
}

/// `Number.prototype.toString(36)` for the integer `Date.now()` returns.
fn base36(n: i64) -> String {
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let negative = n < 0;
    let mut n = n.unsigned_abs();
    let mut out = Vec::new();
    while n > 0 {
        out.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    if negative {
        out.push(b'-');
    }
    out.reverse();
    String::from_utf8(out).expect("ascii digits")
}

/// The string half of `buildStreamErrorBytes(statusCode, message, clientFormat)`.
///
/// After HTTP 200 has been sent the status can no longer change, so an aborted
/// stream ends in an error frame: Anthropic clients need `event: error`, and
/// OpenAI-compatible ones need the `error` payload **before** `[DONE]`.
pub fn build_stream_error_text(
    status_code: u16,
    message: Option<&str>,
    client_format: &str,
) -> String {
    let error = build_error_body(status_code, message);
    let error = error.get("error").cloned().unwrap_or(Value::Null);

    if client_format == CLAUDE {
        let mut frame = Map::new();
        frame.insert("type".into(), json!("error"));
        frame.insert("error".into(), error);
        format_sse(Some(&Value::Object(frame)), CLAUDE)
    } else {
        let mut frame = Map::new();
        frame.insert("error".into(), error);
        format!(
            "{}{}",
            format_sse(Some(&Value::Object(frame)), client_format),
            SSE_DONE
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_and_standard_lines() {
        assert_eq!(
            parse_sse_line(Some(r#"{"a":1}"#), Some(OLLAMA)),
            Some(json!({"a": 1}))
        );
        assert_eq!(parse_sse_line(Some("5"), Some(OLLAMA)), None);
        assert_eq!(
            parse_sse_line(Some("data: {\"a\":1}"), None),
            Some(json!({"a": 1}))
        );
        assert_eq!(
            parse_sse_line(Some("data: [DONE]"), None),
            Some(json!({"done": true}))
        );
        // Not a `data:` line; empty and null.
        assert_eq!(parse_sse_line(Some("event: x"), None), None);
        assert_eq!(parse_sse_line(Some(""), None), None);
        assert_eq!(parse_sse_line(None, None), None);
        // A literal JSON null is JS `null` both as success and as failure.
        assert_eq!(parse_sse_line(Some("data: null"), None), None);
        // Truncated payload.
        assert_eq!(parse_sse_line(Some("data: {\"a\":"), None), None);
    }

    #[test]
    fn valuable_content_openai_and_claude() {
        assert!(has_valuable_content(
            &json!({"choices": [{"delta": {"content": "x"}}]}),
            OPENAI
        ));
        assert!(!has_valuable_content(
            &json!({"choices": [{"delta": {"content": ""}}]}),
            OPENAI
        ));
        assert!(has_valuable_content(
            &json!({"choices": [{"delta": {"tool_calls": [{}]}}]}),
            OPENAI
        ));
        assert!(!has_valuable_content(
            &json!({"choices": [{"delta": {"tool_calls": []}}]}),
            OPENAI
        ));
        assert!(has_valuable_content(
            &json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
            OPENAI
        ));
        assert!(!has_valuable_content(
            &json!({"choices": [{"delta": {"role": ""}}]}),
            OPENAI
        ));
        // No choices at all → the Claude branch is not taken → keep.
        assert!(has_valuable_content(&json!({}), OPENAI));

        assert!(!has_valuable_content(
            &json!({"type": "content_block_delta", "delta": {"text": ""}}),
            CLAUDE
        ));
        assert!(has_valuable_content(
            &json!({"type": "content_block_delta", "delta": {"partial_json": "{"}}),
            CLAUDE
        ));
        assert!(has_valuable_content(
            &json!({"type": "message_start"}),
            CLAUDE
        ));
    }

    #[test]
    fn stream_tool_call_ids_reuse_and_mint() {
        let mut seen = StreamToolCallIds::new();
        let mut first = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_a", "function": {"name": "f"}}]}}]});
        assert!(!ensure_stream_tool_call_ids(
            &mut first,
            &mut seen,
            1_700_000_000_000
        ));

        let mut second = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{}"}}]}}]});
        assert!(ensure_stream_tool_call_ids(
            &mut second,
            &mut seen,
            1_700_000_000_000
        ));
        assert_eq!(
            second["choices"][0]["delta"]["tool_calls"][0]["id"],
            json!("call_a")
        );

        // A fresh index with no id is minted from the clock.
        let mut third = json!({"choices": [{"delta": {"tool_calls": [{"index": 2}]}}]});
        assert!(ensure_stream_tool_call_ids(
            &mut third,
            &mut seen,
            1_700_000_000_000
        ));
        assert_eq!(
            third["choices"][0]["delta"]["tool_calls"][0]["id"],
            json!("call_2_1700000000000")
        );
        assert_eq!(seen.get(&json!(2)), Some("call_2_1700000000000"));

        // No choices → untouched.
        let mut empty = json!({});
        assert!(!ensure_stream_tool_call_ids(&mut empty, &mut seen, 0));
        assert_eq!(empty, json!({}));
    }

    #[test]
    fn invalid_ids_are_rewritten() {
        let mut parsed = json!({"id": "chat", "extend_fields": {"traceId": "t1"}});
        assert!(fix_invalid_id(&mut parsed, 1));
        assert_eq!(parsed["id"], json!("chatcmpl-t1"));

        let mut parsed = json!({"id": "completion"});
        assert!(fix_invalid_id(&mut parsed, 1_700_000_000_000));
        assert_eq!(parsed["id"], json!("chatcmpl-loyw3v28"));

        // Long enough, non-string, and absent ids are left alone.
        for mut parsed in [
            json!({"id": "chatcmpl-abcdefgh"}),
            json!({"id": 5}),
            json!({}),
        ] {
            assert!(!fix_invalid_id(&mut parsed, 1));
        }
    }

    #[test]
    fn stream_error_frames() {
        assert_eq!(
            build_stream_error_text(504, Some("upstream timed out"), CLAUDE),
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"upstream timed out\",\"type\":\"server_error\",\"code\":\"gateway_timeout\"}}\n\n"
        );
        assert_eq!(
            build_stream_error_text(504, Some("upstream timed out"), OPENAI),
            "data: {\"error\":{\"message\":\"upstream timed out\",\"type\":\"server_error\",\"code\":\"gateway_timeout\"}}\n\ndata: [DONE]\n\n"
        );
    }
}
