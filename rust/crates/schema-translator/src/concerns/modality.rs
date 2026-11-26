//! Port of `open-sse/translator/concerns/modality.js`.
//!
//! `stripUnsupportedModalities` removes the media blocks a model cannot read
//! **before** translation, replacing each removed kind with one short text
//! placeholder so a turn never becomes empty.
//!
//! Two details the JS relies on and this port keeps:
//!
//! - the placeholder differs between the **current** turn (explanatory) and an
//!   earlier one (neutral), because a combo may route each turn to a different
//!   model;
//! - a placeholder is appended **after** the filter, once per removed kind, not
//!   in the position the block was removed from. `removed` is a `Set`, so the
//!   insertion order is the order the block was first seen — reproduced with a
//!   `Vec` that refuses duplicates.
//!
//! "Current turn" is the last element of the array the JS walks (`messages`,
//! `input`, or `contents`), including the `body.request.contents` shape.

use serde_json::{Map, Value};

use crate::concerns::js_truthy;

// Format ids, copied from `open-sse/translator/formats.js` (ADR-042 owns the
// crate that exports them). Repeated here as private constants instead of adding
// a `formats-core` dependency edge: this crate has no other dependency and the
// values are three-character strings the crosscheck pins against the JS module.
mod formats {
    pub const OPENAI: &str = "openai";
    pub const OLLAMA: &str = "ollama";
    pub const KIRO: &str = "kiro";
    pub const CURSOR: &str = "cursor";
    pub const COMMANDCODE: &str = "commandcode";
    pub const CLAUDE: &str = "claude";
    pub const OPENAI_RESPONSES: &str = "openai-responses";
    pub const OPENAI_RESPONSE: &str = "openai-response";
    pub const CODEX: &str = "codex";
    pub const GEMINI: &str = "gemini";
    pub const GEMINI_CLI: &str = "gemini-cli";
    pub const VERTEX: &str = "vertex";
    pub const ANTIGRAVITY: &str = "antigravity";
}

const PLACEHOLDER_CURRENT_VISION: &str = "[image omitted: model has no vision support]";
const PLACEHOLDER_CURRENT_AUDIO: &str = "[audio omitted: model has no audio support]";
const PLACEHOLDER_CURRENT_PDF: &str = "[file omitted: model has no document support]";

const PLACEHOLDER_PREV_VISION: &str = "[Previous image omitted from context.]";
const PLACEHOLDER_PREV_AUDIO: &str = "[Previous audio omitted from context.]";
const PLACEHOLDER_PREV_PDF: &str = "[Previous file omitted from context.]";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cap {
    Vision,
    Audio,
    Pdf,
}

impl Cap {
    fn key(self) -> &'static str {
        match self {
            Cap::Vision => "vision",
            Cap::Audio => "audioInput",
            Cap::Pdf => "pdf",
        }
    }

    fn placeholder(self, is_last: bool) -> &'static str {
        match (self, is_last) {
            (Cap::Vision, true) => PLACEHOLDER_CURRENT_VISION,
            (Cap::Vision, false) => PLACEHOLDER_PREV_VISION,
            (Cap::Audio, true) => PLACEHOLDER_CURRENT_AUDIO,
            (Cap::Audio, false) => PLACEHOLDER_PREV_AUDIO,
            (Cap::Pdf, true) => PLACEHOLDER_CURRENT_PDF,
            (Cap::Pdf, false) => PLACEHOLDER_PREV_PDF,
        }
    }
}

/// `caps[cap] === false` — a *strict* compare: a missing key, `0`, `"false"` and
/// `null` all leave the block in place.
fn cap_is_false(caps: &Value, cap: Cap) -> bool {
    caps.get(cap.key()) == Some(&Value::Bool(false))
}

/// Order-preserving set: first insertion wins, repeats are dropped.
fn push_unique(removed: &mut Vec<Cap>, cap: Cap) {
    if !removed.contains(&cap) {
        removed.push(cap);
    }
}

fn cap_for_mime(mime: Option<&Value>) -> Option<Cap> {
    let mime = mime?.as_str()?;
    if mime.starts_with("image/") {
        Some(Cap::Vision)
    } else if mime.starts_with("audio/") {
        Some(Cap::Audio)
    } else if mime == "application/pdf" {
        Some(Cap::Pdf)
    } else {
        None
    }
}

fn cap_for_openai_block(block: &Value) -> Option<Cap> {
    match block.get("type").and_then(Value::as_str) {
        Some("image_url") | Some("image") => Some(Cap::Vision),
        Some("input_audio") | Some("audio_url") => Some(Cap::Audio),
        Some("file") => Some(Cap::Pdf),
        _ => None,
    }
}

fn cap_for_claude_block(block: &Value) -> Option<Cap> {
    match block.get("type").and_then(Value::as_str) {
        Some("image") => Some(Cap::Vision),
        Some("document") => Some(Cap::Pdf),
        _ => None,
    }
}

/// `filterBlocks`: drop unsupported blocks, then append one placeholder per
/// removed kind at the end.
fn filter_blocks(
    blocks: &[Value],
    cap_of: impl Fn(&Value) -> Option<Cap>,
    caps: &Value,
    is_last: bool,
) -> Vec<Value> {
    let mut removed: Vec<Cap> = Vec::new();
    let mut out: Vec<Value> = Vec::with_capacity(blocks.len());
    for block in blocks {
        if let Some(cap) = cap_of(block) {
            if cap_is_false(caps, cap) {
                push_unique(&mut removed, cap);
                continue;
            }
        }
        out.push(block.clone());
    }
    for cap in removed {
        out.push(placeholder(cap, is_last));
    }
    out
}

fn placeholder(cap: Cap, is_last: bool) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::String("text".into()));
    m.insert(
        "text".into(),
        Value::String(cap.placeholder(is_last).into()),
    );
    Value::Object(m)
}

fn responses_placeholder(cap: Cap, is_last: bool) -> Value {
    let mut m = Map::new();
    m.insert("type".into(), Value::String("input_text".into()));
    m.insert(
        "text".into(),
        Value::String(cap.placeholder(is_last).into()),
    );
    Value::Object(m)
}

fn gemini_placeholder(cap: Cap, is_last: bool) -> Value {
    // Gemini parts carry no `type`: just `{ text }`.
    let mut m = Map::new();
    m.insert(
        "text".into(),
        Value::String(cap.placeholder(is_last).into()),
    );
    Value::Object(m)
}

/// An attachment is dropped when its `contentType` starts with `image/`, or its
/// `url` is a `data:image/` URL.
fn is_image_attachment(a: &Value) -> bool {
    let by_type = a
        .get("contentType")
        .and_then(Value::as_str)
        .is_some_and(|s| s.starts_with("image/"));
    let by_url = a
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(|s| s.starts_with("data:image/"));
    by_type || by_url
}

fn strip_openai(body: &mut Value, caps: &Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let last = messages.len().saturating_sub(1);
    for (i, msg) in messages.iter_mut().enumerate() {
        if cap_is_false(caps, Cap::Vision) {
            let Some(obj) = msg.as_object_mut() else {
                continue;
            };
            if obj.get("images").is_some_and(Value::is_array) {
                obj.remove("images");
            }
            for key in ["experimental_attachments", "attachments"] {
                if obj.get(key).is_some_and(Value::is_array) {
                    if let Some(Value::Array(items)) = obj.get_mut(key) {
                        items.retain(|a| !is_image_attachment(a));
                    }
                }
            }
        }
        // `if (!Array.isArray(msg.content)) return;`
        let Some(Value::Array(content)) = msg.get_mut("content") else {
            continue;
        };
        *content = filter_blocks(content, cap_for_openai_block, caps, i == last);
    }
}

fn strip_claude(body: &mut Value, caps: &Value) {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    let last = messages.len().saturating_sub(1);
    for (i, msg) in messages.iter_mut().enumerate() {
        let Some(Value::Array(content)) = msg.get_mut("content") else {
            continue;
        };
        *content = filter_blocks(content, cap_for_claude_block, caps, i == last);
    }
}

fn strip_responses(body: &mut Value, caps: &Value) {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return;
    };
    let last = items.len().saturating_sub(1);
    for (i, item) in items.iter_mut().enumerate() {
        let Some(Value::Array(content)) = item.get_mut("content") else {
            continue;
        };
        let mut removed: Vec<Cap> = Vec::new();
        content.retain(|b| {
            let cap = match b.get("type").and_then(Value::as_str) {
                Some("input_image") => Some(Cap::Vision),
                Some("input_file") => Some(Cap::Pdf),
                _ => None,
            };
            match cap {
                Some(cap) if cap_is_false(caps, cap) => {
                    push_unique(&mut removed, cap);
                    false
                }
                _ => true,
            }
        });
        for cap in removed {
            content.push(responses_placeholder(cap, i == last));
        }
    }
}

fn strip_gemini_parts(contents: Option<&mut Value>, caps: &Value) {
    let Some(Value::Array(contents)) = contents else {
        return;
    };
    let last = contents.len().saturating_sub(1);
    for (i, c) in contents.iter_mut().enumerate() {
        let Some(Value::Array(parts)) = c.get_mut("parts") else {
            continue;
        };
        let mut removed: Vec<Cap> = Vec::new();
        parts.retain(|p| {
            // `p?.inlineData?.mimeType || p?.fileData?.mimeType` — the chain
            // falls through on a falsy value.
            let mime = p
                .get("inlineData")
                .and_then(|d| d.get("mimeType"))
                .filter(|v| js_truthy(v))
                .or_else(|| p.get("fileData").and_then(|d| d.get("mimeType")));
            match cap_for_mime(mime) {
                Some(cap) if cap_is_false(caps, cap) => {
                    push_unique(&mut removed, cap);
                    false
                }
                _ => true,
            }
        });
        for cap in removed {
            parts.push(gemini_placeholder(cap, i == last));
        }
    }
}

/// `stripUnsupportedModalities(body, sourceFormat, caps)`.
///
/// Mutates `body` in place and returns `true` when it entered a stripping path
/// (the source returns `true` after the switch, even when nothing was removed).
/// `false` means the model supports everything strippable, or `body`/`caps` is
/// missing.
pub fn strip_unsupported_modalities(body: &mut Value, source_format: &str, caps: &Value) -> bool {
    if body.is_null() || !js_truthy(caps) {
        return false;
    }
    if !cap_is_false(caps, Cap::Vision)
        && !cap_is_false(caps, Cap::Audio)
        && !cap_is_false(caps, Cap::Pdf)
    {
        return false;
    }

    match source_format {
        formats::OPENAI
        | formats::OLLAMA
        | formats::KIRO
        | formats::CURSOR
        | formats::COMMANDCODE => strip_openai(body, caps),
        formats::CLAUDE => strip_claude(body, caps),
        formats::OPENAI_RESPONSES | formats::OPENAI_RESPONSE | formats::CODEX => {
            strip_responses(body, caps)
        }
        formats::GEMINI | formats::GEMINI_CLI | formats::VERTEX => {
            strip_gemini_parts(body.get_mut("contents"), caps)
        }
        formats::ANTIGRAVITY => strip_gemini_parts(
            body.get_mut("request").and_then(|r| r.get_mut("contents")),
            caps,
        ),
        _ => strip_openai(body, caps),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn caps(vision: bool, audio: bool, pdf: bool) -> Value {
        json!({"vision": vision, "audioInput": audio, "pdf": pdf})
    }

    #[test]
    fn no_stripping_when_every_capability_is_supported() {
        let mut body = json!({"messages": [{"content": [{"type": "image_url"}]}]});
        let before = body.clone();
        assert!(!strip_unsupported_modalities(
            &mut body,
            formats::OPENAI,
            &caps(true, true, true)
        ));
        assert_eq!(body, before);
    }

    #[test]
    fn missing_or_null_body_and_caps_return_false() {
        let mut null_body = Value::Null;
        assert!(!strip_unsupported_modalities(
            &mut null_body,
            formats::OPENAI,
            &caps(false, true, true)
        ));
        let mut body = json!({"messages": []});
        assert!(!strip_unsupported_modalities(
            &mut body,
            formats::OPENAI,
            &Value::Null
        ));
    }

    #[test]
    fn a_strict_false_is_required_caps_absent_keeps_the_block() {
        // `caps["vision"] === false` is strict: absent, 0 and "false" keep it.
        for caps_value in [
            json!({"pdf": false}),
            json!({"vision": 0, "pdf": false}),
            json!({"vision": "false", "pdf": false}),
        ] {
            let mut body = json!({"messages": [{"content": [{"type": "image_url"}]}]});
            strip_unsupported_modalities(&mut body, formats::OPENAI, &caps_value);
            assert_eq!(
                body["messages"][0]["content"].as_array().unwrap().len(),
                1,
                "{caps_value}"
            );
        }
    }

    #[test]
    fn openai_current_turn_uses_the_explanatory_placeholder() {
        let mut body = json!({"messages": [
            {"content": [{"type": "text", "text": "hi"}]},
            {"content": [{"type": "text", "text": "look"}, {"type": "image_url", "image_url": {"url": "x"}}]}
        ]});
        assert!(strip_unsupported_modalities(
            &mut body,
            formats::OPENAI,
            &caps(false, true, true)
        ));
        let content = body["messages"][1]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[1],
            json!({"type": "text", "text": "[image omitted: model has no vision support]"})
        );
        // Earlier turn keeps its untouched text block.
        assert_eq!(
            body["messages"][0]["content"][0],
            json!({"type": "text", "text": "hi"})
        );
    }

    #[test]
    fn openai_earlier_turn_uses_the_prev_placeholder() {
        let mut body = json!({"messages": [
            {"content": [{"type": "image_url", "image_url": {"url": "x"}}]},
            {"content": [{"type": "text", "text": "now"}]}
        ]});
        strip_unsupported_modalities(&mut body, formats::OPENAI, &caps(false, true, true));
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(
            content[content.len() - 1],
            json!({"type": "text", "text": "[Previous image omitted from context.]"})
        );
    }

    #[test]
    fn one_placeholder_per_removed_kind_in_first_seen_order() {
        let mut body = json!({"messages": [{"content": [
            {"type": "input_audio"},
            {"type": "image_url"},
            {"type": "image"},
            {"type": "input_audio"}
        ]}]});
        strip_unsupported_modalities(&mut body, formats::OPENAI, &caps(false, false, true));
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[0]["text"],
            json!("[audio omitted: model has no audio support]")
        );
        assert_eq!(
            content[1]["text"],
            json!("[image omitted: model has no vision support]")
        );
    }

    #[test]
    fn openai_drops_image_attachments_only_for_vision_false() {
        let mut body = json!({"messages": [{
            "images": ["a"],
            "experimental_attachments": [
                {"contentType": "image/png"},
                {"contentType": "text/plain"}
            ],
            "attachments": [{"url": "data:image/png;base64,AAAA"}],
            "content": "plain"
        }]});
        strip_unsupported_modalities(&mut body, formats::OPENAI, &caps(false, true, true));
        let msg = &body["messages"][0];
        assert!(msg.get("images").is_none());
        assert_eq!(
            msg["experimental_attachments"],
            json!([{"contentType": "text/plain"}])
        );
        assert_eq!(msg["attachments"], json!([]));
    }

    #[test]
    fn claude_blocks_image_and_document() {
        let mut body = json!({"messages": [{"content": [
            {"type": "text", "text": "t"},
            {"type": "image"},
            {"type": "document"}
        ]}]});
        strip_unsupported_modalities(&mut body, formats::CLAUDE, &caps(false, true, false));
        let content = body["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(
            content[1]["text"],
            json!("[image omitted: model has no vision support]")
        );
        assert_eq!(
            content[2]["text"],
            json!("[file omitted: model has no document support]")
        );
    }

    #[test]
    fn responses_uses_input_text_placeholders() {
        let mut body = json!({"input": [{"content": [
            {"type": "input_text", "text": "q"},
            {"type": "input_image"}
        ]}]});
        strip_unsupported_modalities(
            &mut body,
            formats::OPENAI_RESPONSES,
            &caps(false, true, true),
        );
        let content = body["input"][0]["content"].as_array().unwrap();
        assert_eq!(
            content[1],
            json!({"type": "input_text", "text": "[image omitted: model has no vision support]"})
        );
    }

    #[test]
    fn gemini_parts_match_by_mime_and_carry_no_type() {
        let mut body = json!({"contents": [{"parts": [
            {"text": "hi"},
            {"inlineData": {"mimeType": "image/png"}},
            {"fileData": {"mimeType": "application/pdf"}}
        ]}]});
        strip_unsupported_modalities(&mut body, formats::GEMINI, &caps(false, true, false));
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            parts[1],
            json!({"text": "[image omitted: model has no vision support]"})
        );
        assert_eq!(
            parts[2],
            json!({"text": "[file omitted: model has no document support]"})
        );
    }

    #[test]
    fn antigravity_reads_request_contents() {
        let mut body = json!({"request": {"contents": [{"parts": [{"inlineData": {"mimeType": "image/png"}}]}]}});
        strip_unsupported_modalities(&mut body, formats::ANTIGRAVITY, &caps(false, true, true));
        let parts = body["request"]["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(
            parts[0],
            json!({"text": "[image omitted: model has no vision support]"})
        );
    }

    #[test]
    fn an_unknown_format_falls_back_to_the_openai_walker() {
        let mut body = json!({"messages": [{"content": [{"type": "image_url"}]}]});
        strip_unsupported_modalities(&mut body, "something-else", &caps(false, true, true));
        assert_eq!(body["messages"][0]["content"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn unknown_mime_is_kept() {
        let mut body =
            json!({"contents": [{"parts": [{"inlineData": {"mimeType": "text/plain"}}]}]});
        strip_unsupported_modalities(&mut body, formats::GEMINI, &caps(false, false, false));
        let parts = body["contents"][0]["parts"].as_array().unwrap();
        assert_eq!(parts[0], json!({"inlineData": {"mimeType": "text/plain"}}));
    }

    #[test]
    fn returns_true_even_when_nothing_was_removed() {
        // The source returns true after the switch regardless of removals.
        let mut body = json!({"messages": []});
        assert!(strip_unsupported_modalities(
            &mut body,
            formats::OPENAI,
            &caps(false, true, true)
        ));
    }
}
