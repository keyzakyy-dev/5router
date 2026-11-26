//! Port of `open-sse/translator/concerns/modality.js`.
//!
//! Removes media blocks a model cannot read, **in place** on the source-format
//! body, before translation. The capability object is a parameter, so nothing
//! here depends on `providers/capabilities.js`.
//!
//! # Parity notes
//!
//! 1. **`caps[cap] === false`, strictly.** A missing key (`undefined`) keeps the
//!    block; only an explicit `false` removes it. `"false"` (string) keeps it too.
//! 2. **Placeholders are appended after the surviving blocks**, one per modality
//!    in first-seen order (the JS `Set`), not inserted where the block was.
//! 3. **`ph(cap, isLast)`**: the current turn gets the explanatory text, earlier
//!    turns the neutral one. `isLast` is the index of the item in the *original*
//!    array, so an emptied turn still counts as the current one.
//! 4. **Return value is "anything was eligible"**, not "anything changed": the
//!    fast exit is `caps.vision !== false && caps.audioInput !== false &&
//!    caps.pdf !== false`, and every non-fast path returns `true` even when no
//!    block matched.
//! 5. **The source mutates.** This port takes `&mut Value` and returns the same
//!    boolean; the body is modified exactly where the source modifies it.

use serde_json::{json, Map, Value};

pub use formats_core::{
    ANTIGRAVITY, CLAUDE, CODEX, COMMANDCODE, CURSOR, GEMINI, GEMINI_CLI, KIRO, OLLAMA, OPENAI,
    OPENAI_RESPONSE, OPENAI_RESPONSES, VERTEX,
};

/// `PLACEHOLDER_CURRENT` — the model cannot read what the user just sent.
pub const PLACEHOLDER_CURRENT_VISION: &str = "[image omitted: model has no vision support]";
pub const PLACEHOLDER_CURRENT_AUDIO: &str = "[audio omitted: model has no audio support]";
pub const PLACEHOLDER_CURRENT_PDF: &str = "[file omitted: model has no document support]";

/// `PLACEHOLDER_PREV` — neutral, because a combo may route elsewhere next turn.
pub const PLACEHOLDER_PREV_VISION: &str = "[Previous image omitted from context.]";
pub const PLACEHOLDER_PREV_AUDIO: &str = "[Previous audio omitted from context.]";
pub const PLACEHOLDER_PREV_PDF: &str = "[Previous file omitted from context.]";

/// The three modalities the stripper knows about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modality {
    Vision,
    AudioInput,
    Pdf,
}

/// `ph(cap, isLast)`.
pub fn placeholder(cap: Modality, is_last: bool) -> &'static str {
    match (cap, is_last) {
        (Modality::Vision, true) => PLACEHOLDER_CURRENT_VISION,
        (Modality::Vision, false) => PLACEHOLDER_PREV_VISION,
        (Modality::AudioInput, true) => PLACEHOLDER_CURRENT_AUDIO,
        (Modality::AudioInput, false) => PLACEHOLDER_PREV_AUDIO,
        (Modality::Pdf, true) => PLACEHOLDER_CURRENT_PDF,
        (Modality::Pdf, false) => PLACEHOLDER_PREV_PDF,
    }
}

/// `caps[cap] === false` — an absent key or any non-`false` value keeps the block.
fn is_unsupported(caps: &Value, cap: Modality) -> bool {
    let key = match cap {
        Modality::Vision => "vision",
        Modality::AudioInput => "audioInput",
        Modality::Pdf => "pdf",
    };
    caps.get(key)
        .is_some_and(|value| value == &Value::Bool(false))
}

/// `capForMime(mime)` — Gemini inlineData/fileData prefix.
fn cap_for_mime(mime: Option<&Value>) -> Option<Modality> {
    let mime = mime?.as_str()?;
    if mime.starts_with("image/") {
        return Some(Modality::Vision);
    }
    if mime.starts_with("audio/") {
        return Some(Modality::AudioInput);
    }
    if mime == "application/pdf" {
        return Some(Modality::Pdf);
    }
    None
}

/// `capForOpenAIBlock(block)`.
fn cap_for_openai_block(block: &Value) -> Option<Modality> {
    match block.get("type").and_then(Value::as_str) {
        Some("image_url") | Some("image") => Some(Modality::Vision),
        Some("input_audio") | Some("audio_url") => Some(Modality::AudioInput),
        Some("file") => Some(Modality::Pdf),
        _ => None,
    }
}

/// `capForClaudeBlock(block)`.
fn cap_for_claude_block(block: &Value) -> Option<Modality> {
    match block.get("type").and_then(Value::as_str) {
        Some("image") => Some(Modality::Vision),
        Some("document") => Some(Modality::Pdf),
        _ => None,
    }
}

/// `filterBlocks(blocks, capOf, caps, removed, isLast)`.
///
/// `removed` is shared with the caller across messages, so a placeholder for a
/// modality stripped in an earlier message is not repeated.
fn filter_blocks(
    blocks: &[Value],
    cap_of: fn(&Value) -> Option<Modality>,
    caps: &Value,
    removed: &mut Vec<Modality>,
    is_last: bool,
) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let Some(cap) = cap_of(block) {
            if is_unsupported(caps, cap) {
                if !removed.contains(&cap) {
                    removed.push(cap);
                }
                continue;
            }
        }
        out.push(block.clone());
    }
    for cap in removed.iter() {
        out.push(json!({"type": "text", "text": placeholder(*cap, is_last)}));
    }
    out
}

/// `a?.contentType?.startsWith("image/") || (typeof a?.url === "string" &&
/// a.url.startsWith("data:image/"))`.
fn is_image_attachment(attachment: &Value) -> bool {
    let by_content_type = attachment
        .get("contentType")
        .and_then(Value::as_str)
        .is_some_and(|value| value.starts_with("image/"));
    let by_url = attachment
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(|value| value.starts_with("data:image/"));
    by_content_type || by_url
}

/// `stripOpenAI(body, caps)`.
fn strip_openai(body: &mut Value, caps: &Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    // `body.messages.length - 1`; an empty array makes `last` -1, so `i === last`
    // is never true and every turn is treated as a previous turn.
    let last = messages.len() as i64 - 1;

    for (index, msg) in messages.iter_mut().enumerate() {
        let is_last = index as i64 == last;
        if is_unsupported(caps, Modality::Vision) {
            if let Some(map) = msg.as_object_mut() {
                // `if (Array.isArray(msg.images)) delete msg.images`
                if map.get("images").is_some_and(Value::is_array) {
                    map.shift_remove("images");
                }
                for key in ["experimental_attachments", "attachments"] {
                    let filtered = map
                        .get(key)
                        .filter(|value| value.is_array())
                        .and_then(Value::as_array)
                        .cloned()
                        .map(|items| {
                            items
                                .into_iter()
                                .filter(|item| !is_image_attachment(item))
                                .collect::<Vec<_>>()
                        });
                    if let Some(filtered) = filtered {
                        map.insert(key.into(), Value::Array(filtered));
                    }
                }
            }
        }

        let content = match msg.get_mut("content").filter(|value| value.is_array()) {
            Some(content) => content,
            None => continue,
        };
        // A fresh `removed` set per message, matching the source.
        let mut removed: Vec<Modality> = Vec::new();
        let blocks = content.as_array().cloned().unwrap_or_default();
        let filtered = filter_blocks(&blocks, cap_for_openai_block, caps, &mut removed, is_last);
        *content = Value::Array(filtered);
    }
}

/// `stripClaude(body, caps)`.
fn strip_claude(body: &mut Value, caps: &Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let last = messages.len() as i64 - 1;
    for (index, msg) in messages.iter_mut().enumerate() {
        let is_last = index as i64 == last;
        let content = match msg.get_mut("content").filter(|value| value.is_array()) {
            Some(content) => content,
            None => continue,
        };
        let mut removed: Vec<Modality> = Vec::new();
        let blocks = content.as_array().cloned().unwrap_or_default();
        let filtered = filter_blocks(&blocks, cap_for_claude_block, caps, &mut removed, is_last);
        *content = Value::Array(filtered);
    }
}

/// `stripResponses(body, caps)` — OpenAI Responses `input[].content[]`.
fn strip_responses(body: &mut Value, caps: &Value) {
    let Some(input) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    let last = input.len() as i64 - 1;
    for (index, item) in input.iter_mut().enumerate() {
        let is_last = index as i64 == last;
        let content = match item.get_mut("content").filter(|value| value.is_array()) {
            Some(content) => content,
            None => continue,
        };
        let mut removed: Vec<Modality> = Vec::new();
        let blocks = content.as_array().cloned().unwrap_or_default();
        let mut kept: Vec<Value> = Vec::with_capacity(blocks.len());
        for block in &blocks {
            let cap = match block.get("type").and_then(Value::as_str) {
                Some("input_image") => Some(Modality::Vision),
                Some("input_file") => Some(Modality::Pdf),
                _ => None,
            };
            if let Some(cap) = cap {
                if is_unsupported(caps, cap) {
                    if !removed.contains(&cap) {
                        removed.push(cap);
                    }
                    continue;
                }
            }
            kept.push(block.clone());
        }
        for cap in removed.iter() {
            kept.push(json!({"type": "input_text", "text": placeholder(*cap, is_last)}));
        }
        *content = Value::Array(kept);
    }
}

/// `stripGeminiParts(contents, caps)` — Gemini `contents[].parts[]`.
fn strip_gemini_parts(contents: &mut Value, caps: &Value) {
    let Some(items) = contents.as_array_mut() else {
        return;
    };
    let last = items.len() as i64 - 1;
    for (index, entry) in items.iter_mut().enumerate() {
        let is_last = index as i64 == last;
        let parts = match entry.get_mut("parts").filter(|value| value.is_array()) {
            Some(parts) => parts,
            None => continue,
        };
        let mut removed: Vec<Modality> = Vec::new();
        let blocks = parts.as_array().cloned().unwrap_or_default();
        let mut kept: Vec<Value> = Vec::with_capacity(blocks.len());
        for part in &blocks {
            // `p?.inlineData?.mimeType || p?.fileData?.mimeType`
            let mime = part
                .get("inlineData")
                .and_then(|data| data.get("mimeType"))
                .filter(|value| js_truthy(value))
                .or_else(|| {
                    part.get("fileData")
                        .and_then(|data| data.get("mimeType"))
                        .filter(|value| js_truthy(value))
                });
            if let Some(cap) = cap_for_mime(mime) {
                if is_unsupported(caps, cap) {
                    if !removed.contains(&cap) {
                        removed.push(cap);
                    }
                    continue;
                }
            }
            kept.push(part.clone());
        }
        // The Gemini placeholder has **no** `type` key.
        for cap in removed.iter() {
            kept.push(json!({"text": placeholder(*cap, is_last)}));
        }
        *parts = Value::Array(kept);
    }
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `stripUnsupportedModalities(body, sourceFormat, caps)`.
///
/// Returns `false` when the body or caps are missing, or when the model supports
/// every strippable modality; otherwise strips in place and returns `true`.
pub fn strip_unsupported_modalities(
    body: &mut Value,
    source_format: &str,
    caps: Option<&Value>,
) -> bool {
    // `if (!body || !caps) return false` — a JSON `null` body is falsy too.
    if body.is_null() {
        return false;
    }
    let Some(caps) = caps.filter(|value| js_truthy(value)) else {
        return false;
    };

    // Fast exit: nothing to strip.
    let supported = |cap: Modality| {
        caps.get(match cap {
            Modality::Vision => "vision",
            Modality::AudioInput => "audioInput",
            Modality::Pdf => "pdf",
        }) != Some(&Value::Bool(false))
    };
    if supported(Modality::Vision) && supported(Modality::AudioInput) && supported(Modality::Pdf) {
        return false;
    }

    match source_format {
        OPENAI | OLLAMA | KIRO | CURSOR | COMMANDCODE => strip_openai(body, caps),
        CLAUDE => strip_claude(body, caps),
        OPENAI_RESPONSES | OPENAI_RESPONSE | CODEX => strip_responses(body, caps),
        GEMINI | GEMINI_CLI | VERTEX => {
            if let Some(contents) = body.get_mut("contents") {
                strip_gemini_parts(contents, caps);
            }
        }
        ANTIGRAVITY => {
            // `stripGeminiParts(body?.request?.contents, caps)` — a missing
            // `request` leaves `contents` undefined and the helper returns early.
            if let Some(contents) = body.get_mut("request").and_then(|r| r.get_mut("contents")) {
                strip_gemini_parts(contents, caps);
            }
        }
        _ => strip_openai(body, caps),
    }
    true
}

/// The `caps` object the source reads, kept as a helper so callers do not have
/// to spell the JSON by hand.
pub fn caps_json(vision: Option<bool>, audio_input: Option<bool>, pdf: Option<bool>) -> Value {
    let mut map = Map::new();
    if let Some(value) = vision {
        map.insert("vision".into(), json!(value));
    }
    if let Some(value) = audio_input {
        map.insert("audioInput".into(), json!(value));
    }
    if let Some(value) = pdf {
        map.insert("pdf".into(), json!(value));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_vision() -> Value {
        caps_json(Some(false), Some(true), Some(true))
    }

    #[test]
    fn a_fully_capable_model_is_a_fast_exit() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}
        ]}]});
        let caps = caps_json(Some(true), Some(true), Some(true));
        assert!(!strip_unsupported_modalities(
            &mut body,
            OPENAI,
            Some(&caps)
        ));
        // Untouched.
        assert_eq!(
            body["messages"][0]["content"][0]["type"],
            json!("image_url")
        );
    }

    #[test]
    fn a_missing_capability_key_keeps_the_block() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": "x"}}
        ]}]});
        // Only `audioInput` is mentioned; `vision` is undefined, not false.
        let caps = caps_json(None, Some(false), None);
        assert!(strip_unsupported_modalities(&mut body, OPENAI, Some(&caps)));
        assert_eq!(
            body["messages"][0]["content"][0]["type"],
            json!("image_url")
        );
    }

    #[test]
    fn a_strict_false_removes_and_appends_one_placeholder() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "text", "text": "look"},
            {"type": "image_url", "image_url": {"url": "x"}},
            {"type": "image_url", "image_url": {"url": "y"}},
        ]}]});
        assert!(strip_unsupported_modalities(
            &mut body,
            OPENAI,
            Some(&no_vision())
        ));
        let content = body["messages"][0]["content"].as_array().unwrap();
        // One text block survives, one placeholder is appended.
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], json!("text"));
        assert_eq!(content[1]["text"], json!(PLACEHOLDER_CURRENT_VISION));
    }

    #[test]
    fn placeholders_are_appended_in_first_seen_order() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "file", "file": {}},
            {"type": "image_url", "image_url": {}},
        ]}]});
        let caps = caps_json(Some(false), Some(true), Some(false));
        strip_unsupported_modalities(&mut body, OPENAI, Some(&caps));
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["text"], json!(PLACEHOLDER_CURRENT_PDF));
        assert_eq!(content[1]["text"], json!(PLACEHOLDER_CURRENT_VISION));
    }

    #[test]
    fn earlier_turns_get_the_neutral_placeholder() {
        let mut body = json!({"messages": [
            {"role": "user", "content": [{"type": "image_url", "image_url": {}}]},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": "next"},
        ]});
        strip_unsupported_modalities(&mut body, OPENAI, Some(&no_vision()));
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            json!(PLACEHOLDER_PREV_VISION)
        );
    }

    #[test]
    fn an_emptied_current_turn_still_counts_as_current() {
        let mut body = json!({"messages": [
            {"role": "user", "content": [{"type": "image_url", "image_url": {}}]},
        ]});
        strip_unsupported_modalities(&mut body, OPENAI, Some(&no_vision()));
        // Index 0 is `length - 1`, so this is the current turn.
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            json!(PLACEHOLDER_CURRENT_VISION)
        );
    }

    #[test]
    fn images_and_image_attachments_are_dropped_for_a_vision_less_model() {
        let mut body = json!({"messages": [{
            "role": "user",
            "images": ["a", "b"],
            "attachments": [
                {"contentType": "image/png"},
                {"contentType": "text/plain"},
                {"url": "data:image/png;base64,AA"},
            ],
            "content": "plain",
        }]});
        strip_unsupported_modalities(&mut body, OPENAI, Some(&no_vision()));
        let msg = &body["messages"][0];
        assert!(msg.get("images").is_none(), "array images deleted");
        assert_eq!(msg["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(msg["attachments"][0]["contentType"], json!("text/plain"));
    }

    #[test]
    fn string_content_is_left_alone() {
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert!(strip_unsupported_modalities(
            &mut body,
            OPENAI,
            Some(&no_vision())
        ));
        assert_eq!(body["messages"][0]["content"], json!("hi"));
    }

    #[test]
    fn claude_documents_map_to_pdf() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "document", "source": {}},
            {"type": "image", "source": {}},
        ]}]});
        let caps = caps_json(Some(true), Some(true), Some(false));
        strip_unsupported_modalities(&mut body, CLAUDE, Some(&caps));
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], json!("image"), "vision kept");
        assert_eq!(content[1]["text"], json!(PLACEHOLDER_CURRENT_PDF));
    }

    #[test]
    fn responses_placeholders_are_input_text() {
        let mut body = json!({"input": [{"role": "user", "content": [
            {"type": "input_image"},
        ]}]});
        strip_unsupported_modalities(&mut body, OPENAI_RESPONSES, Some(&no_vision()));
        let content = body["input"][0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], json!("input_text"));
        assert_eq!(content[0]["text"], json!(PLACEHOLDER_CURRENT_VISION));
    }

    #[test]
    fn gemini_placeholders_have_no_type_key() {
        let mut body = json!({"contents": [{"parts": [
            {"inlineData": {"mimeType": "image/png"}},
            {"text": "keep"},
        ]}]});
        strip_unsupported_modalities(&mut body, GEMINI, Some(&no_vision()));
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert!(parts[1].get("type").is_none(), "no type key for Gemini");
        assert_eq!(parts[1]["text"], json!(PLACEHOLDER_CURRENT_VISION));
    }

    #[test]
    fn antigravity_reads_request_contents_only() {
        let mut body = json!({
            "request": {"contents": [{"parts": [{"inlineData": {"mimeType": "audio/mp3"}}]}]},
            "contents": [{"parts": [{"inlineData": {"mimeType": "image/png"}}]}],
        });
        let caps = caps_json(Some(true), Some(false), Some(true));
        strip_unsupported_modalities(&mut body, ANTIGRAVITY, Some(&caps));
        assert_eq!(
            body["request"]["contents"][0]["parts"][0]["text"],
            json!(PLACEHOLDER_CURRENT_AUDIO)
        );
        // The top-level `contents` is ignored for antigravity.
        assert_eq!(
            body["contents"][0]["parts"][0]["inlineData"]["mimeType"],
            json!("image/png")
        );
    }

    #[test]
    fn an_unknown_format_falls_back_to_the_openai_stripper() {
        let mut body = json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {}}
        ]}]});
        assert!(strip_unsupported_modalities(
            &mut body,
            "made-up",
            Some(&no_vision())
        ));
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            json!(PLACEHOLDER_CURRENT_VISION)
        );
    }

    #[test]
    fn a_null_body_or_missing_caps_is_false() {
        let mut null_body = Value::Null;
        assert!(!strip_unsupported_modalities(
            &mut null_body,
            OPENAI,
            Some(&no_vision())
        ));
        let mut body = json!({"messages": []});
        assert!(!strip_unsupported_modalities(&mut body, OPENAI, None));
        assert!(!strip_unsupported_modalities(
            &mut body,
            OPENAI,
            Some(&Value::Null)
        ));
    }

    #[test]
    fn an_empty_message_array_never_matches_the_last_index() {
        // `last` is -1, so no turn is the current one; with no messages there is
        // nothing to strip either, but the call still reports eligibility.
        let mut body = json!({"messages": []});
        assert!(strip_unsupported_modalities(
            &mut body,
            OPENAI,
            Some(&no_vision())
        ));
    }
}
