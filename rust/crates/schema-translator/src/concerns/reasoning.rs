//! Port of `open-sse/translator/concerns/reasoning.js`.
//!
//! Three pure functions over streamed OpenAI-compatible deltas. No imports in
//! the source beyond `ROLE.ASSISTANT` and `extractTextContent`; no I/O, no
//! clock, no state.
//!
//! # `reasoning_details` is not "a string or its `text` field"
//!
//! The source is `details.map(...).join("")`, and `Array#join` stringifies every
//! element it is given. Measured against the live module:
//!
//! ```text
//! [{text: 5}]              -> "5"
//! [{text: {}}]             -> "[object Object]"
//! [{text: [1, [2, 3]]}]    -> "1,2,3"
//! [{text: false, content: "c"}] -> "c"      (|| sees falsy, so it falls through)
//! [null]                   -> ""            (String(null) is "" in join)
//! ```
//!
//! So the inner callback's result is fed through [`js_stringify`], not taken as
//! a `&str`. Getting this wrong only shows up on malformed upstream data, which
//! is exactly the case that has no other test.
//!
//! # Mistral branch
//!
//! `content` parts of type `"thinking"` are mapped through `extractTextContent`,
//! ported here as [`extract_text_content`] from `formats/gemini.js`. Only that
//! one function is borrowed from that module — it needs nothing but
//! `OPENAI_BLOCK.TEXT`, and the rest of `gemini.js` drags in `capabilities.js`.
//!
//! The part name `"thinking"` is the **Mistral chat content part type**, not a
//! Claude block; they happen to share a spelling. It stays its own constant.

use crate::OPENAI_BLOCK_TEXT;
use crate::ROLE_ASSISTANT;
use serde_json::{Map, Value};

use super::js_truthy;

/// Mistral chat content part type carrying reasoning (OpenAI-side, not a Claude
/// block). Deliberately not `CLAUDE_BLOCK_THINKING` even though the values match.
pub const MISTRAL_THINKING_PART: &str = "thinking";

/// `reasoningDelta(text, withRole = false)`.
///
/// `withRole` is a JS default parameter: `undefined` takes the default `false`,
/// so only the `Some(true)` case carries the leading `role`. Key order is
/// `role` then `reasoning_content`, matching the object literal.
pub fn reasoning_delta(text: &str, with_role: Option<bool>) -> Value {
    if with_role == Some(true) {
        let mut m = Map::new();
        m.insert("role".into(), Value::String(ROLE_ASSISTANT.into()));
        m.insert("reasoning_content".into(), Value::String(text.into()));
        Value::Object(m)
    } else {
        let mut m = Map::new();
        m.insert("reasoning_content".into(), Value::String(text.into()));
        Value::Object(m)
    }
}

/// `extractTextContent(content, separator = "")` from `formats/gemini.js`.
///
/// * a string is returned as-is (the separator is unused);
/// * an array keeps the parts whose `type` is `"text"` and joins their `text`
///   through [`js_stringify`] — `Array#join` stringifies, so a non-string `text`
///   is not dropped;
/// * anything else is `""`.
pub fn extract_text_content(content: &Value, separator: &str) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter(|p| matches!(p.get("type"), Some(Value::String(t)) if t == OPENAI_BLOCK_TEXT))
            .map(|p| js_stringify(p.get("text")))
            .collect::<Vec<_>>()
            .join(separator),
        _ => String::new(),
    }
}

/// `extractReasoningText(delta)` — concatenated reasoning text, or `""`.
///
/// Order of the branches is the contract: `reasoning_content` first, then
/// `reasoning`, then `reasoning_details`, then the Mistral `content` array. Each
/// string branch is `typeof x === "string" && x`, so an empty string falls
/// through to the next one.
pub fn extract_reasoning_text(delta: &Value) -> String {
    let Some(obj) = delta.as_object() else {
        return String::new();
    };

    if let Some(Value::String(s)) = obj.get("reasoning_content") {
        if !s.is_empty() {
            return s.clone();
        }
    }
    if let Some(Value::String(s)) = obj.get("reasoning") {
        if !s.is_empty() {
            return s.clone();
        }
    }
    if let Some(Value::Array(details)) = obj.get("reasoning_details") {
        return details
            .iter()
            .map(detail_reasoning_part)
            .collect::<Vec<_>>()
            .join("");
    }
    // Mistral streams thinking chunks inside content, separately from visible text.
    if let Some(Value::Array(parts)) = obj.get("content") {
        return parts
            .iter()
            .filter(
                |p| matches!(p.get("type"), Some(Value::String(t)) if t == MISTRAL_THINKING_PART),
            )
            .map(|p| extract_text_content(p.get("thinking").unwrap_or(&Value::Null), ""))
            .collect::<Vec<_>>()
            .join("");
    }
    String::new()
}

/// One element of `reasoning_details`: `typeof d === "string" ? d : d?.text || d?.content || ""`.
///
/// `||` (not `??`) is what makes `{text: false, content: "c"}` yield `"c"`; the
/// result then goes through `join`, which stringifies.
fn detail_reasoning_part(d: &Value) -> String {
    match d {
        Value::String(s) => s.clone(),
        Value::Object(m) => js_stringify(
            m.get("text")
                .filter(|v| js_truthy(v))
                .or_else(|| m.get("content")),
        ),
        _ => String::new(),
    }
}

/// `String(value)` as `Array#join` applies it. A missing value is `undefined`,
/// which joins as `""`; `null` also joins as `""`.
fn js_stringify(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(other) => js_to_string_value(other),
    }
}

fn js_to_string_value(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_to_string_value(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// ECMAScript `Number::toString(x, 10)`.
///
/// `Value::to_string()` is not equivalent: it keeps `u64` precision JS does not
/// have (`123456789012345678` stays exact in Rust, JS prints
/// `123456789012345680` because every JSON number is an f64), writes `-0.0` for
/// negative zero, and never uses the `e+N` form (`1e21` → `1000000000000000000000`).
///
/// This is the same implementation as `db-version-core`'s (ADR-014), kept local
/// the way every other crate that needs `String()` keeps its own — copying a
/// dependency edge from the translator layer into a db crate would be worse.
/// The thresholds are the spec's: plain notation for `1e-6 <= |x| < 1e21`,
/// exponential outside.
fn js_number_to_string(n: &serde_json::Number) -> String {
    // Reinterpret through f64 so an integer that cannot survive JS precision is
    // rounded the way `JSON.parse` rounds it.
    let Some(x) = n.as_f64() else {
        return n.to_string();
    };
    if x == 0.0 {
        return "0".to_string(); // covers -0
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let a = x.abs();
    let (digits, exp10) = shortest_digits(a);
    if (1e-6..1e21).contains(&a) {
        let k = digits.len() as i32;
        let point = exp10 + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point >= k {
            format!("{}{}", digits, "0".repeat((point - k) as usize))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        return format!("{sign}{body}");
    }
    let mantissa = if digits.len() == 1 {
        digits
    } else {
        format!("{}.{}", &digits[..1], &digits[1..])
    };
    let exp_sign = if exp10 < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exp_sign}{}", exp10.abs())
}

/// Shortest round-trip digits, plus the exponent `e` such that the value is
/// `0.d1d2… × 10^(e+1)`. Rust's `{:e}` already yields shortest round-tripping
/// digits, so Grisu/Ryu is not reimplemented.
fn shortest_digits(a: f64) -> (String, i32) {
    let sci = format!("{a:e}");
    let (mantissa, exp) = sci.split_once('e').expect("`{:e}` always has an exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    (digits.to_string(), exp)
}

/// `liftReasoningAliases(delta)`.
///
/// Returns `None` when the delta must be left **untouched** — that is the whole
/// point of the `Option`: `stream.js:236` tests `lifted !== choice.delta` to set
/// `fieldsInjected`, so a caller that cannot tell "unchanged" from "a new object
/// with the same content" would change the emitted event stream.
///
/// Unchanged cases, all of which must stay `None`:
/// 1. a non-object (`null`, `undefined`, a string, a number, an array) — returned
///    as-is by the source, which `None` expresses because the caller keeps its
///    own value;
/// 2. an object already carrying a non-empty `reasoning_content`;
/// 3. an object from which no reasoning text can be extracted.
///
/// `Some` carries the new object only in case 4: text was extracted, and
/// `{...delta, reasoning_content: text}` puts the new key **last**, after every
/// existing key. `preserve_order` is what keeps that true.
pub fn lift_reasoning_aliases(delta: &Value) -> Option<Value> {
    if !delta.is_object() {
        return None;
    }
    if let Some(Value::String(s)) = delta.get("reasoning_content") {
        if !s.is_empty() {
            return None;
        }
    }
    let text = extract_reasoning_text(delta);
    if text.is_empty() {
        return None;
    }
    let mut m = delta.as_object().expect("checked is_object").clone();
    m.insert("reasoning_content".into(), Value::String(text));
    Some(Value::Object(m))
}

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values come from the live module, not from memory. E.g.
    //   node --input-type=module -e 'const m = await import("./open-sse/translator/concerns/reasoning.js");
    //     console.log(JSON.stringify(m.reasoningDelta("x")))'

    #[test]
    fn reasoning_delta_without_role() {
        assert_eq!(
            serde_json::to_string(&reasoning_delta("x", None)).unwrap(),
            r#"{"reasoning_content":"x"}"#
        );
        assert_eq!(
            serde_json::to_string(&reasoning_delta("x", Some(false))).unwrap(),
            r#"{"reasoning_content":"x"}"#
        );
    }

    #[test]
    fn reasoning_delta_with_role_keeps_key_order() {
        assert_eq!(
            serde_json::to_string(&reasoning_delta("x", Some(true))).unwrap(),
            r#"{"role":"assistant","reasoning_content":"x"}"#
        );
    }

    #[test]
    fn reasoning_delta_empty_and_unicode() {
        assert_eq!(
            serde_json::to_string(&reasoning_delta("", None)).unwrap(),
            r#"{"reasoning_content":""}"#
        );
        assert_eq!(
            serde_json::to_string(&reasoning_delta("héllo 😀", None)).unwrap(),
            "{\"reasoning_content\":\"héllo 😀\"}"
        );
    }

    #[test]
    fn extract_prefers_reasoning_content_then_reasoning() {
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_content": "abc"})),
            "abc"
        );
        assert_eq!(extract_reasoning_text(&json!({"reasoning": "xyz"})), "xyz");
        // Empty string falls through: `typeof x === "string" && x`.
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_content": "", "reasoning": "y"})),
            "y"
        );
        assert_eq!(extract_reasoning_text(&json!({"content": "hello"})), "");
    }

    #[test]
    fn extract_reasoning_details_heterogeneous() {
        assert_eq!(
            extract_reasoning_text(
                &json!({"reasoning_details": [{"text": "a"}, {"content": "b"}, "c"]})
            ),
            "abc"
        );
        // || (not ??) — falsy text falls through to content.
        assert_eq!(
            extract_reasoning_text(
                &json!({"reasoning_details": [{"text": false, "content": "c"}]})
            ),
            "c"
        );
        // Non-string values are stringified by Array#join.
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_details": [{"text": 5}]})),
            "5"
        );
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_details": [{"text": {}}]})),
            "[object Object]"
        );
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_details": [null, 7]})),
            ""
        );
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_details": []})),
            ""
        );
    }

    #[test]
    fn extract_mistral_content_array() {
        assert_eq!(
            extract_reasoning_text(&json!({"content": [
                {"type": "thinking", "thinking": "a"},
                {"type": "text", "text": "b"},
                {"type": "thinking", "thinking": [{"type": "text", "text": "c"}, {"type": "x", "text": "z"}]}
            ]})),
            "ac"
        );
        // A null part has no `.type`, so it is filtered out rather than throwing.
        assert_eq!(
            extract_reasoning_text(
                &json!({"content": [null, {"type": "thinking", "thinking": "x"}]})
            ),
            "x"
        );
    }

    #[test]
    fn extract_non_object_is_empty() {
        for v in [json!(null), json!("s"), json!(5), json!([1])] {
            assert_eq!(extract_reasoning_text(&v), "");
        }
    }

    #[test]
    fn extract_text_content_shapes() {
        assert_eq!(extract_text_content(&json!("plain"), ""), "plain");
        assert_eq!(
            extract_text_content(
                &json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]),
                "-"
            ),
            "a-b"
        );
        assert_eq!(
            extract_text_content(&json!([{"type": "text", "text": 5}]), ""),
            "5"
        );
        assert_eq!(extract_text_content(&json!(null), ""), "");
    }

    #[test]
    fn lift_is_none_when_unchanged() {
        assert!(lift_reasoning_aliases(&json!(null)).is_none());
        assert!(lift_reasoning_aliases(&json!("s")).is_none());
        assert!(lift_reasoning_aliases(&json!({"reasoning_content": "x"})).is_none());
        assert!(lift_reasoning_aliases(&json!({"content": "hi"})).is_none());
    }

    #[test]
    fn lift_adds_key_last() {
        let out = lift_reasoning_aliases(&json!({"a": 1, "reasoning": "y"})).unwrap();
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"a":1,"reasoning":"y","reasoning_content":"y"}"#
        );
    }

    #[test]
    fn numbers_stringify_like_js() {
        // Expected values from Node:
        //   String(123456789012345678) === "123456789012345680"
        //   String(1e21) === "1e+21"      String(1e-7) === "1e-7"
        //   String(-0) === "0"
        for (input, want) in [
            (json!(5), "5"),
            (json!(5.5), "5.5"),
            (json!(1e21), "1e+21"),
            (json!(1e-7), "1e-7"),
            (json!(123456789012345678u64), "123456789012345680"),
        ] {
            assert_eq!(
                extract_reasoning_text(&json!({"reasoning_details": [{"text": input}]})),
                want
            );
        }
        // `-0` is falsy, so `text || content` skips the formatter entirely:
        // measured `extractReasoningText({reasoning_details:[{text:-0}]})` → "".
        assert_eq!(
            extract_reasoning_text(&json!({"reasoning_details": [{"text": -0.0}]})),
            ""
        );
        // The Mistral path maps `text` straight to `join` with no `||` in front,
        // so that is where `-0` reaches `String()`.
        assert_eq!(
            extract_reasoning_text(
                &json!({"content": [{"type": "thinking", "thinking": [{"type": "text", "text": -0.0}]}]})
            ),
            "0"
        );
    }

    #[test]
    fn lift_replaces_empty_reasoning_content_in_place() {
        // The key already exists, so `{...delta, reasoning_content: text}` keeps
        // its original position and only changes the value.
        let out =
            lift_reasoning_aliases(&json!({"reasoning_content": "", "reasoning": "x"})).unwrap();
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"reasoning_content":"x","reasoning":"x"}"#
        );
    }
}
