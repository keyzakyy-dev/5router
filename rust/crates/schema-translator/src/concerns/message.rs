//! Port of `open-sse/translator/concerns/message.js`.
//!
//! Two pure functions. No I/O, no clock, no state.
//!
//! # The billing-header regex is ASCII, case-insensitive, start-anchored
//!
//! Source: `/^x-anthropic-billing-header:[^\n]*(?:\r?\n)?/i`.
//!
//! * `i` folds the **literal** letters `x`, `anthropic`, `billing`, `header`.
//!   `\w`-style folding is irrelevant: there is none in the pattern.
//! * no `m`, so `^` anchors at the **start of the string**, not at a line start.
//!   A header that appears after other text is left alone.
//! * `[^\n]*` is greedy but cannot cross `\n`. It *can* swallow `\r`, so a lone
//!   `\r` without a following `\n` is consumed as part of the value, not kept.
//! * the trailing group `(?:\r?\n)?` is optional, so `\r\n` is removed as a
//!   unit and a bare `\n` is removed too.
//! * `String#replace` with a non-global regex replaces **one** match, at the
//!   start only.
//!
//! Measured against the live module (all vectors in the crosscheck):
//!
//! ```text
//! "x-anthropic-billing-header: a\rRest"  -> ""      (\r eaten by [^\n])
//! "prefix x-anthropic-billing...: a\n"   -> unchanged (not at start)
//! "x-...: a\nx-...: b\nrest"             -> "x-...: b\nrest" (one match only)
//! ```
//!
//! # `collapseTextParts` returns either a part or the array itself
//!
//! `parts.length === 1 && parts[0].type === "text" && !(...)` selects
//! `parts[0].text`; otherwise the **same array** is returned. Callers store the
//! result straight into `message.content` and never compare references, but the
//! contract is kept as [`CollapsedParts`] so "unchanged" cannot be confused with
//! "a new array that happens to be equal" — the same reason
//! [`lift_reasoning_aliases`](super::reasoning::lift_reasoning_aliases) returns
//! `Option`.
//!
//! Non-array inputs are **not** rejected by the source: `"abc"` has a `length`
//! of 3 and misses the first condition, so the string itself comes back. Only a
//! `null`/`undefined` argument or a `null` first element throws. The typed Rust
//! signature takes `&Value` and returns `None` for those cases instead of
//! panicking; callers in the source never pass them (every call site builds the
//! array itself and only calls when `parts.length > 0`), so the divergence is
//! unreachable here and recorded in ADR-029.

use serde_json::Value;

use super::js_truthy;
use crate::OPENAI_BLOCK_TEXT;

const BILLING_HEADER_PREFIX: &str = "x-anthropic-billing-header:";

/// `stripAnthropicBillingHeader(text)`.
///
/// A non-string argument yields `""` (the source's `typeof text !== "string"`
/// guard), which the typed signature expresses by taking `&str`: a caller with a
/// `Value` uses [`strip_anthropic_billing_header_value`].
pub fn strip_anthropic_billing_header(text: &str) -> String {
    match billing_header_end(text) {
        Some(end) => text[end..].to_string(),
        None => text.to_string(),
    }
}

/// `stripAnthropicBillingHeader(value)` for a JSON value, keeping the source's
/// non-string branch (`""`).
pub fn strip_anthropic_billing_header_value(value: &Value) -> String {
    match value {
        Value::String(s) => strip_anthropic_billing_header(s),
        _ => String::new(),
    }
}

/// Byte offset just past the match at the start of `text`, or `None`.
///
/// Byte-wise rather than `char`-wise: every character the pattern can match is
/// ASCII, and the input is UTF-8, so an ASCII-only scan can never split a
/// multi-byte sequence at the accept boundary (accept only happens on `:` and
/// the optional `\r`/`\n`, all ASCII).
fn billing_header_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.len() < BILLING_HEADER_PREFIX.len() {
        return None;
    }
    if !bytes[..BILLING_HEADER_PREFIX.len()].eq_ignore_ascii_case(BILLING_HEADER_PREFIX.as_bytes())
    {
        return None;
    }
    // `[^\n]*`: up to (not including) the first `\n`, or the end of the string.
    let mut i = BILLING_HEADER_PREFIX.len();
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    if i < bytes.len() {
        // `(?:\r?\n)?` — a `\n` is always consumed, with the `\r` before it.
        i += 1;
        // The `\r` was already inside `[^\n]*`, so `i` is past the `\n`.
    }
    Some(i)
}

/// Result of `collapseTextParts`: either the lone part's `text` field, or the
/// array unchanged.
#[derive(Debug, Clone, PartialEq)]
pub enum CollapsedParts {
    /// The source returned `parts[0].text`. `None` is JS `undefined`: the part
    /// carried no `text` key at all, which is not the same as `text: null`.
    Text(Option<Value>),
    /// The source returned the array itself.
    Unchanged,
}

/// `collapseTextParts(parts, opts = {})`.
///
/// `preserve_cache_control` is the caller's `opts.preserveCacheControl`:
/// `None` is a missing option (the JS default `{}`), and the condition is
/// `preserveCacheControl && parts[0].cache_control` — **truthiness**, so
/// `cache_control: {}` or `[]` prevents collapsing while `null`, `false`, `0`
/// and `""` do not.
///
/// Returns [`CollapsedParts::Unchanged`] when the array must be passed on as-is.
pub fn collapse_text_parts(
    parts: &Value,
    preserve_cache_control: Option<&Value>,
) -> CollapsedParts {
    let Value::Array(items) = parts else {
        return CollapsedParts::Unchanged;
    };
    if items.len() != 1 {
        return CollapsedParts::Unchanged;
    }
    let Some(part) = items[0].as_object() else {
        return CollapsedParts::Unchanged;
    };
    let is_text = matches!(part.get("type"), Some(Value::String(t)) if t == OPENAI_BLOCK_TEXT);
    if !is_text {
        return CollapsedParts::Unchanged;
    }
    let preserve = preserve_cache_control.is_some_and(js_truthy);
    let carries_cache = part.get("cache_control").is_some_and(js_truthy);
    if preserve && carries_cache {
        return CollapsedParts::Unchanged;
    }
    // `parts[0].text` — a missing key is `undefined`, not `null`.
    CollapsedParts::Text(part.get("text").cloned())
}

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values come from the live module:
    //   node --input-type=module -e 'const m = await import("./open-sse/translator/concerns/message.js");
    //     console.log(JSON.stringify(m.stripAnthropicBillingHeader("...")))'

    #[test]
    fn strip_is_start_anchored() {
        assert_eq!(strip_anthropic_billing_header("hello"), "hello");
        assert_eq!(
            strip_anthropic_billing_header("prefix x-anthropic-billing-header: a\n"),
            "prefix x-anthropic-billing-header: a\n"
        );
        assert_eq!(strip_anthropic_billing_header(""), "");
        assert_eq!(strip_anthropic_billing_header("\n"), "\n");
    }

    #[test]
    fn strip_removes_one_header_with_its_newline() {
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: abc"),
            ""
        );
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: abc\nRest of system"),
            "Rest of system"
        );
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: abc\r\nRest"),
            "Rest"
        );
        // Only the first match: String#replace with a non-global regex.
        assert_eq!(
            strip_anthropic_billing_header(
                "x-anthropic-billing-header: a\nx-anthropic-billing-header: b\nrest"
            ),
            "x-anthropic-billing-header: b\nrest"
        );
    }

    #[test]
    fn strip_eats_a_lone_cr_as_part_of_the_value() {
        // `[^\n]*` matches `\r`, and the optional group then finds no `\n`.
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: abc\rRest"),
            ""
        );
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: a\rb\r\nrest"),
            "rest"
        );
    }

    #[test]
    fn strip_folds_case_on_the_literal_letters() {
        assert_eq!(
            strip_anthropic_billing_header("X-ANTHROPIC-BILLING-HEADER: abc\nREST"),
            "REST"
        );
        assert_eq!(
            strip_anthropic_billing_header("x-Anthropic-Billing-Header: abc\nrest"),
            "rest"
        );
        // A prefix that merely starts similarly is not a match.
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing: a\nrest"),
            "x-anthropic-billing: a\nrest"
        );
    }

    #[test]
    fn strip_unicode_and_odd_values() {
        assert_eq!(
            strip_anthropic_billing_header("x-anthropic-billing-header: héllo😀\nrest"),
            "rest"
        );
        assert_eq!(strip_anthropic_billing_header_value(&json!(null)), "");
        assert_eq!(strip_anthropic_billing_header_value(&json!(5)), "");
        assert_eq!(strip_anthropic_billing_header_value(&json!("x")), "x");
    }

    #[test]
    fn collapse_single_text_part() {
        assert_eq!(
            collapse_text_parts(&json!([{"type": "text", "text": "hi"}]), None),
            CollapsedParts::Text(Some(json!("hi")))
        );
        // `text` missing is `undefined`, which is not `null`.
        assert_eq!(
            collapse_text_parts(&json!([{"type": "text"}]), None),
            CollapsedParts::Text(None)
        );
        assert_eq!(
            collapse_text_parts(&json!([{"type": "text", "text": null}]), None),
            CollapsedParts::Text(Some(Value::Null))
        );
        assert_eq!(
            collapse_text_parts(&json!([{"type": "text", "text": 0}]), None),
            CollapsedParts::Text(Some(json!(0)))
        );
    }

    #[test]
    fn collapse_is_unchanged_otherwise() {
        for parts in [
            json!([]),
            json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]),
            json!([{"type": "image_url"}]),
            json!("abc"),
            json!(5),
            json!(null),
        ] {
            assert_eq!(
                collapse_text_parts(&parts, None),
                CollapsedParts::Unchanged,
                "{parts}"
            );
        }
    }

    #[test]
    fn preserve_cache_control_uses_truthiness() {
        // Truthy cache_control keeps the array when the option is on.
        for payload in [json!({}), json!([]), json!("x"), json!(1)] {
            assert_eq!(
                collapse_text_parts(
                    &json!([{"type": "text", "text": "hi", "cache_control": payload}]),
                    Some(&json!(true))
                ),
                CollapsedParts::Unchanged,
                "{payload}"
            );
        }
        // Falsy cache_control collapses anyway.
        for payload in [json!(null), json!(false), json!(0), json!("")] {
            assert_eq!(
                collapse_text_parts(
                    &json!([{"type": "text", "text": "hi", "cache_control": payload}]),
                    Some(&json!(true))
                ),
                CollapsedParts::Text(Some(json!("hi"))),
                "{payload}"
            );
        }
        // A truthy option value works the same as `true`; falsy option values
        // disable preservation.
        assert_eq!(
            collapse_text_parts(
                &json!([{"type": "text", "text": "hi", "cache_control": {}}]),
                Some(&json!("yes"))
            ),
            CollapsedParts::Unchanged
        );
        for opt in [json!(false), json!(0), json!(""), json!(null)] {
            assert_eq!(
                collapse_text_parts(
                    &json!([{"type": "text", "text": "hi", "cache_control": {}}]),
                    Some(&opt)
                ),
                CollapsedParts::Text(Some(json!("hi"))),
                "{opt}"
            );
        }
    }
}
