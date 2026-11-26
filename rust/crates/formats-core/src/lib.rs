//! Port of `open-sse/translator/formats.js` (ADR-042).
//!
//! Thirteen format identifiers and `detectFormatByEndpoint`. No I/O, no state,
//! no clock; the whole module is two pure functions over its arguments and the
//! pathname string.

pub mod provider_helpers;

pub const OPENAI: &str = "openai";
pub const OPENAI_RESPONSES: &str = "openai-responses";
pub const OPENAI_RESPONSE: &str = "openai-response";
pub const CLAUDE: &str = "claude";
pub const GEMINI: &str = "gemini";
pub const GEMINI_CLI: &str = "gemini-cli";
pub const VERTEX: &str = "vertex";
pub const CODEX: &str = "codex";
pub const ANTIGRAVITY: &str = "antigravity";
pub const KIRO: &str = "kiro";
pub const CURSOR: &str = "cursor";
pub const OLLAMA: &str = "ollama";
pub const COMMANDCODE: &str = "commandcode";

/// `FORMATS` in source order: `(key, value)` pairs as the JS object spells them.
///
/// The order is kept because the crosscheck compares the key list, and a caller
/// that wants to iterate the table sees the same order it would in JS.
pub const FORMATS: [(&str, &str); 13] = [
    ("OPENAI", OPENAI),
    ("OPENAI_RESPONSES", OPENAI_RESPONSES),
    ("OPENAI_RESPONSE", OPENAI_RESPONSE),
    ("CLAUDE", CLAUDE),
    ("GEMINI", GEMINI),
    ("GEMINI_CLI", GEMINI_CLI),
    ("VERTEX", VERTEX),
    ("CODEX", CODEX),
    ("ANTIGRAVITY", ANTIGRAVITY),
    ("KIRO", KIRO),
    ("CURSOR", CURSOR),
    ("OLLAMA", OLLAMA),
    ("COMMANDCODE", COMMANDCODE),
];

/// `detectFormatByEndpoint(pathname, body)` — the format implied by the URL, or
/// `None` to fall back to body-based detection.
///
/// Three checks in the source's order. Two details are easy to get wrong:
///
/// 1. **`/v1/responses` is tested before `/v1/messages`.** A pathname carrying
///    both (`"/v1/messages/v1/responses"`) resolves to `openai-responses`, not
///    `claude`, because the first `return` wins — measured.
/// 2. **The substring test is case-sensitive and untrimmed.** `"/V1/RESPONSES"`
///    misses; `"/v1/responses "` still hits because the trailing space is not
///    part of the needle. Both follow from `String.prototype.includes`.
///
/// `body` is only read for the third branch, and only as
/// `Array.isArray(body?.input)`. `None` for `body` and `null` for the JSON value
/// both mean "no `input` array", so a JSON `null` body and an absent body are the
/// same input here.
/// `detectFormat(body)` — the request format implied by the body's shape.
///
/// Faithful to the source's cascade, including two details that are easy to
/// "fix" wrongly:
///
/// 1. **The OpenAI-indicator test runs before the Claude test**, and reads
///    presence, not truthiness, for every field except the two objects. So
///    `{n: 0}` and `{logprobs: null}` both select `openai`.
/// 2. **Claude is only reached for a first message whose content is an array
///    and whose first block is `type: "text"`** with no `/` in `body.model`.
///    Every other shape falls through to the default `openai`.
///
/// `body` is a JSON object; a non-object (or `null`) yields `openai`.
pub fn detect_format(body: &serde_json::Value) -> &'static str {
    use serde_json::Value;

    // Responses API: `input` as an array or a string, and no `messages`.
    let has_input = body
        .get("input")
        .is_some_and(|input| input.is_array() || input.is_string());
    if has_input && body.get("messages").is_none() {
        return OPENAI_RESPONSES;
    }

    // Antigravity: Gemini wrapped in `body.request`, flagged by `userAgent`.
    if body
        .get("request")
        .and_then(|request| request.get("contents"))
        .is_some_and(js_truthy)
        && body.get("userAgent").and_then(Value::as_str) == Some("antigravity")
    {
        return ANTIGRAVITY;
    }

    // Gemini: a `contents` array.
    if body.get("contents").is_some_and(Value::is_array) {
        return GEMINI;
    }

    // OpenAI-specific indicators, checked before Claude. `!!` on the two object
    // fields, `!== undefined` on the rest — `null` counts as present.
    let present = |key: &str| body.get(key).is_some_and(|value| !value.is_null());
    if body.get("stream_options").is_some_and(js_truthy)
        || body.get("response_format").is_some_and(js_truthy)
        || present("logprobs")
        || present("top_logprobs")
        || present("n")
        || present("presence_penalty")
        || present("frequency_penalty")
        || body.get("logit_bias").is_some_and(js_truthy)
        || body.get("user").is_some_and(js_truthy)
    {
        return OPENAI;
    }

    // Claude: array content whose first block is text and whose model has no `/`.
    if let Some(Value::Array(messages)) = body.get("messages") {
        let first = messages.first();
        let model_has_slash = body
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| model.contains('/'));
        if let Some(Value::Array(content)) = first.and_then(|m| m.get("content")) {
            let first_content = content.first();
            let is_text_block = first_content
                .and_then(|block| block.get("type"))
                .and_then(Value::as_str)
                == Some("text");
            if is_text_block && !model_has_slash {
                let has_system = body.get("system").is_some();
                let has_anthropic_version = body.get("anthropic_version").is_some_and(js_truthy);
                if has_system || has_anthropic_version {
                    return CLAUDE;
                }
                let has_claude_image = content.iter().any(|c| {
                    c.get("type").and_then(Value::as_str) == Some("image")
                        && c.get("source")
                            .and_then(|s| s.get("type"))
                            .and_then(Value::as_str)
                            == Some("base64")
                });
                if has_claude_image {
                    return CLAUDE;
                }
                let has_openai_image = content.iter().any(|c| {
                    c.get("type").and_then(Value::as_str) == Some("image_url")
                        && c.get("image_url")
                            .and_then(|i| i.get("url"))
                            .is_some_and(js_truthy)
                });
                if has_openai_image {
                    return OPENAI;
                }
                let has_claude_tool = content.iter().any(|c| {
                    matches!(
                        c.get("type").and_then(Value::as_str),
                        Some("tool_use") | Some("tool_result")
                    )
                });
                if has_claude_tool {
                    return CLAUDE;
                }
            }
        }
        // `body.system !== undefined` — a JSON null still counts as present.
        if body.get("system").is_some() || body.get("anthropic_version").is_some_and(js_truthy) {
            return CLAUDE;
        }
    }

    OPENAI
}

fn js_truthy(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub fn detect_format_by_endpoint(
    pathname: &str,
    body: Option<&serde_json::Value>,
) -> Option<&'static str> {
    if pathname.contains("/v1/responses") {
        return Some(OPENAI_RESPONSES);
    }
    if pathname.contains("/v1/messages") {
        return Some(CLAUDE);
    }
    if pathname.contains("/v1/chat/completions") && body.is_some_and(is_input_array) {
        return Some(OPENAI);
    }
    None
}

/// `Array.isArray(body?.input)` — a JSON array, irrespective of its contents.
fn is_input_array(body: &serde_json::Value) -> bool {
    body.get("input").is_some_and(serde_json::Value::is_array)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn detect(path: &str, body: Option<serde_json::Value>) -> Option<&'static str> {
        detect_format_by_endpoint(path, body.as_ref())
    }

    #[test]
    fn responses_is_tested_before_messages() {
        // Both needles are present; the first branch returns.
        assert_eq!(
            detect("/v1/messages/v1/responses", None),
            Some(OPENAI_RESPONSES)
        );
        assert_eq!(
            detect("/v1/responses/v1/messages", None),
            Some(OPENAI_RESPONSES)
        );
        // Only messages present.
        assert_eq!(detect("/v1/messages", None), Some(CLAUDE));
        assert_eq!(detect("/v1/messages/x", None), Some(CLAUDE));
    }

    #[test]
    fn chat_completions_needs_an_input_array() {
        assert_eq!(
            detect("/v1/chat/completions", Some(json!({"input": []}))),
            Some(OPENAI)
        );
        assert_eq!(
            detect("/v1/chat/completions", Some(json!({"input": "x"}))),
            None
        );
        assert_eq!(
            detect("/v1/chat/completions", Some(json!({"input": null}))),
            None
        );
        assert_eq!(
            detect("/v1/chat/completions", Some(json!({"messages": []}))),
            None
        );
        assert_eq!(detect("/v1/chat/completions", None), None);
    }

    #[test]
    fn substring_match_is_case_sensitive_and_untrimmed() {
        assert_eq!(detect("/V1/RESPONSES", None), None);
        assert_eq!(detect("/v1/responses ", None), Some(OPENAI_RESPONSES));
        assert_eq!(detect("/api/v1/responses", None), Some(OPENAI_RESPONSES));
        assert_eq!(detect("", None), None);
        assert_eq!(detect("/other", None), None);
    }

    #[test]
    fn table_matches_source_order() {
        let keys: Vec<&str> = FORMATS.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            keys,
            vec![
                "OPENAI",
                "OPENAI_RESPONSES",
                "OPENAI_RESPONSE",
                "CLAUDE",
                "GEMINI",
                "GEMINI_CLI",
                "VERTEX",
                "CODEX",
                "ANTIGRAVITY",
                "KIRO",
                "CURSOR",
                "OLLAMA",
                "COMMANDCODE",
            ]
        );
        let values: Vec<&str> = FORMATS.iter().map(|(_, v)| *v).collect();
        assert_eq!(values[1], "openai-responses");
        assert_eq!(values[2], "openai-response");
        assert_eq!(values[12], "commandcode");
    }
}
