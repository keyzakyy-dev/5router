//! Port of `open-sse/rtk/index.js` — `compressMessages` and `formatRtkLog`
//! (ADR-056).
//!
//! Runs the detected filter over every `tool_result` in a request body and
//! rewrites the body in place. **All-or-nothing on failure**: a JS exception
//! anywhere returns `null` and leaves the body as it was — the source mutates
//! during the loop, so it cannot promise more than that, and neither does this
//! port. What it *can* promise is the same per-field guarantee: a candidate is
//! only replaced when the filter output is non-empty and strictly shorter.
//!
//! `text.length` is UTF-16 code units in JS; `bytes_before`/`bytes_after` are
//! therefore counted in `chars().count()`-equivalent units, not UTF-8 bytes.
//! `saved` is derived from those two, so it stays in JS units as well.

use crate::constants::{MIN_COMPRESS_SIZE, RAW_CAP};
use crate::{auto_detect_filter, safe_apply};

/// One recorded compression, as `hits.push({shape, filter, saved})`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtkHit {
    pub shape: &'static str,
    pub filter: &'static str,
    pub saved: usize,
}

/// The `{bytesBefore, bytesAfter, hits}` object.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RtkStats {
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub hits: Vec<RtkHit>,
}

/// `compressMessages(body, enabled)`.
///
/// Returns `None` for a falsy `enabled`/`body` (the JS `null`). An empty stats
/// object is returned when there was simply nothing to compress — the caller
/// distinguishes the two, so the difference is kept.
pub fn compress_messages(body: &mut serde_json::Value, enabled: bool) -> Option<RtkStats> {
    if !enabled || !body.is_object() {
        return None;
    }

    // Kiro shape takes its own path (conversationState, not messages/input).
    if body.get("conversationState").is_some() {
        return Some(compress_kiro_format(body));
    }

    let key = if body.get("messages").is_some_and(|v| v.is_array()) {
        "messages"
    } else if body.get("input").is_some_and(|v| v.is_array()) {
        "input"
    } else {
        return None;
    };

    let mut stats = RtkStats::default();
    // `let…else` mirrors the source's `if (!items) return null`; `?` would need
    // an `Option` return and obscure that this is the same branch.
    #[allow(clippy::question_mark)]
    let Some(items) = body.get_mut(key).and_then(|v| v.as_array_mut()) else {
        return None;
    };

    for msg in items.iter_mut() {
        if msg.is_null() {
            continue;
        }
        let is_object = msg.is_object();

        // Shape 4: Responses `function_call_output`.
        if is_object && msg.get("type").and_then(|v| v.as_str()) == Some("function_call_output") {
            match msg.get_mut("output") {
                Some(serde_json::Value::String(text)) => {
                    let out = compress_text(text, &mut stats, "openai-responses-string");
                    *text = out;
                }
                Some(serde_json::Value::Array(parts)) => {
                    for part in parts.iter_mut() {
                        if part.get("type").and_then(|v| v.as_str()) == Some("input_text") {
                            if let Some(serde_json::Value::String(text)) = part.get_mut("text") {
                                let out = compress_text(text, &mut stats, "openai-responses-array");
                                *text = out;
                            }
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        // Shape 1: Chat tool message with a string body.
        if is_object && msg.get("role").and_then(|v| v.as_str()) == Some("tool") {
            if let Some(serde_json::Value::String(text)) = msg.get_mut("content") {
                let out = compress_text(text, &mut stats, "openai-tool");
                *text = out;
                continue;
            }
        }

        // Read the role before taking the mutable borrow of `content`.
        let is_tool_role = msg.get("role").and_then(|v| v.as_str()) == Some("tool");
        let Some(serde_json::Value::Array(content)) = msg.get_mut("content") else {
            continue;
        };

        // Shape 1b: Chat tool message with text parts.
        if is_tool_role {
            for part in content.iter_mut() {
                if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                    if let Some(serde_json::Value::String(text)) = part.get_mut("text") {
                        let out = compress_text(text, &mut stats, "openai-tool-array");
                        *text = out;
                    }
                }
            }
            continue;
        }

        // Shapes 2/3: `tool_result` blocks.
        for block in content.iter_mut() {
            if block.get("type").and_then(|v| v.as_str()) != Some("tool_result") {
                continue;
            }
            // `block.is_error === true` — strictly true, not truthy.
            if block.get("is_error") == Some(&serde_json::Value::Bool(true)) {
                continue;
            }
            match block.get_mut("content") {
                Some(serde_json::Value::String(text)) => {
                    let out = compress_text(text, &mut stats, "claude-string");
                    *text = out;
                }
                Some(serde_json::Value::Array(parts)) => {
                    for part in parts.iter_mut() {
                        if part.get("type").and_then(|v| v.as_str()) == Some("text") {
                            if let Some(serde_json::Value::String(text)) = part.get_mut("text") {
                                let out = compress_text(text, &mut stats, "claude-array");
                                *text = out;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Some(stats)
}

/// `compressKiroFormat(body, enabled)`.
///
/// The tool results live at
/// `userInputMessage.userInputMessageContext.toolResults[].content[].text`; the
/// current turn is appended to the history list, so it is compressed too.
fn compress_kiro_format(body: &mut serde_json::Value) -> RtkStats {
    let mut stats = RtkStats::default();
    let Some(state) = body.get_mut("conversationState") else {
        return stats;
    };

    // Collect the two source arrays as index paths, because the mutable borrow
    // of `state` has to be re-taken per message.
    let history_len = state
        .get("history")
        .and_then(|h| h.as_array())
        .map(|h| h.len())
        .unwrap_or(0);
    let has_current = state.get("currentMessage").is_some();

    for i in 0..history_len {
        compress_kiro_message(state, &KiroSlot::History(i), &mut stats);
    }
    if has_current {
        compress_kiro_message(state, &KiroSlot::Current, &mut stats);
    }
    stats
}

enum KiroSlot {
    History(usize),
    Current,
}

fn compress_kiro_message(state: &mut serde_json::Value, slot: &KiroSlot, stats: &mut RtkStats) {
    let Some(msg) = (match slot {
        KiroSlot::History(i) => state
            .get_mut("history")
            .and_then(|h| h.as_array_mut())
            .and_then(|h| h.get_mut(*i)),
        KiroSlot::Current => state.get_mut("currentMessage"),
    }) else {
        return;
    };

    let Some(tool_results) = msg
        .get_mut("userInputMessage")
        .and_then(|u| u.get_mut("userInputMessageContext"))
        .and_then(|c| c.get_mut("toolResults"))
        .and_then(|t| t.as_array_mut())
    else {
        return;
    };

    for tr in tool_results.iter_mut() {
        // `tr.status === "error"` — preserve error traces.
        if tr.get("status").and_then(|v| v.as_str()) == Some("error") {
            continue;
        }
        let Some(parts) = tr.get_mut("content").and_then(|c| c.as_array_mut()) else {
            continue;
        };
        for part in parts.iter_mut() {
            if let Some(serde_json::Value::String(text)) = part.get_mut("text") {
                let out = compress_text(text, stats, "kiro-tool-result");
                *text = out;
            }
        }
    }
}

/// `compressText(text, stats, shape)` — the size gate, detection, and the
/// two safety rules that keep the output from being empty or larger.
fn compress_text(text: &str, stats: &mut RtkStats, shape: &'static str) -> String {
    let bytes_in = utf16_len(text);
    stats.bytes_before += bytes_in;

    if !(MIN_COMPRESS_SIZE..=RAW_CAP).contains(&bytes_in) {
        stats.bytes_after += bytes_in;
        return text.to_string();
    }

    let Some(detected) = auto_detect_filter(text) else {
        stats.bytes_after += bytes_in;
        return text.to_string();
    };

    let out = safe_apply(detected, text);
    let out_len = utf16_len(&out);

    // Never return empty, never grow the input.
    if out.is_empty() || out_len >= bytes_in {
        stats.bytes_after += bytes_in;
        return text.to_string();
    }

    stats.bytes_after += out_len;
    stats.hits.push(RtkHit {
        shape,
        filter: detected.filter_name(),
        saved: bytes_in - out_len,
    });
    out
}

/// `String.prototype.length` — UTF-16 code units, not UTF-8 bytes and not
/// Unicode scalar values. A BMP character counts 1, an astral one counts 2.
fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

/// `formatRtkLog(stats)` — `None` when there is nothing to report.
pub fn format_rtk_log(stats: Option<&RtkStats>) -> Option<String> {
    let stats = stats?;
    if stats.hits.is_empty() {
        return None;
    }
    let saved = stats.bytes_before.saturating_sub(stats.bytes_after);
    // `bytesBefore > 0 ? ((saved / bytesBefore) * 100).toFixed(1) : "0"`
    let pct = if stats.bytes_before > 0 {
        format!("{:.1}", (saved as f64 / stats.bytes_before as f64) * 100.0)
    } else {
        "0".to_string()
    };

    // `Array.from(new Set(hits.map(h => h.filter)))` — first-seen order, no
    // duplicates.
    let mut filters: Vec<&str> = Vec::new();
    for hit in &stats.hits {
        if !filters.contains(&hit.filter) {
            filters.push(hit.filter);
        }
    }

    Some(format!(
        "[RTK] saved {saved}B / {}B ({pct}%) via [{}] hits={}",
        stats.bytes_before,
        filters.join(","),
        stats.hits.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A body large enough to pass the 500-byte gate and detect as `tree`.
    fn big_tree() -> String {
        let mut s = String::from(".\n├── a\n└── b\n");
        while s.len() < 2000 {
            s.push_str("│   └── filler line that keeps the tree shape going\n");
        }
        s
    }

    #[test]
    fn disabled_or_bodiless_input_returns_none() {
        let mut body = json!({ "messages": [] });
        assert_eq!(compress_messages(&mut body, false), None);
        let mut not_object = json!("str");
        assert_eq!(compress_messages(&mut not_object, true), None);
        let mut no_items = json!({ "other": 1 });
        assert_eq!(compress_messages(&mut no_items, true), None);
    }

    #[test]
    fn an_openai_tool_string_is_compressed_in_place() {
        let original = big_tree();
        let mut body = json!({ "messages": [{ "role": "tool", "content": original }] });
        let stats = compress_messages(&mut body, true).expect("stats");
        assert_eq!(stats.hits.len(), 1);
        assert_eq!(stats.hits[0].shape, "openai-tool");
        let after = body["messages"][0]["content"].as_str().expect("string");
        assert!(after.len() < original.len());
        assert_eq!(
            stats.bytes_after,
            after.chars().map(char::len_utf16).sum::<usize>()
        );
    }

    #[test]
    fn a_claude_tool_result_is_compressed() {
        let original = big_tree();
        let mut body = json!({ "messages": [{ "content": [
            { "type": "tool_result", "content": original },
        ]}]});
        let stats = compress_messages(&mut body, true).expect("stats");
        assert_eq!(stats.hits[0].shape, "claude-string");
    }

    #[test]
    fn is_error_true_is_preserved() {
        let original = big_tree();
        let mut body = json!({ "messages": [{ "content": [
            { "type": "tool_result", "is_error": true, "content": original },
        ]}]});
        let stats = compress_messages(&mut body, true).expect("stats");
        assert!(stats.hits.is_empty(), "error traces must not be touched");
        assert_eq!(
            body["messages"][0]["content"][0]["content"],
            json!(original)
        );
    }

    #[test]
    fn a_truthy_but_not_true_is_error_is_compressed() {
        // `block.is_error === true` is a strict comparison.
        let original = big_tree();
        let mut body = json!({ "messages": [{ "content": [
            { "type": "tool_result", "is_error": "true", "content": original },
        ]}]});
        let stats = compress_messages(&mut body, true).expect("stats");
        assert_eq!(stats.hits.len(), 1);
    }

    #[test]
    fn small_text_is_skipped_without_a_hit() {
        let mut body = json!({ "messages": [{ "role": "tool", "content": "tiny" }] });
        let stats = compress_messages(&mut body, true).expect("stats");
        assert!(stats.hits.is_empty());
        assert_eq!(stats.bytes_before, 4);
        assert_eq!(stats.bytes_after, 4);
    }

    #[test]
    fn responses_function_call_output_both_shapes() {
        let original = big_tree();
        let mut body = json!({ "input": [
            { "type": "function_call_output", "output": original },
            { "type": "function_call_output", "output": [
                { "type": "input_text", "text": original },
                { "type": "other", "text": original },
            ]},
        ]});
        let stats = compress_messages(&mut body, true).expect("stats");
        let shapes: Vec<&str> = stats.hits.iter().map(|h| h.shape).collect();
        assert_eq!(
            shapes,
            vec!["openai-responses-string", "openai-responses-array"]
        );
    }

    #[test]
    fn kiro_tool_results_are_compressed_and_errors_skipped() {
        let original = big_tree();
        let mut body = json!({ "conversationState": {
            "history": [
                { "userInputMessage": { "userInputMessageContext": { "toolResults": [
                    { "content": [{ "text": original }] },
                    { "status": "error", "content": [{ "text": original }] },
                    { "status": "success", "content": [{ "text": original }] },
                ]}}},
            ],
            "currentMessage": { "userInputMessage": { "userInputMessageContext": {
                "toolResults": [{ "content": [{ "text": original }] }],
            }}},
        }});
        let stats = compress_messages(&mut body, true).expect("stats");
        assert_eq!(stats.hits.len(), 3);
        assert!(stats.hits.iter().all(|h| h.shape == "kiro-tool-result"));
    }

    #[test]
    fn the_log_line_matches_the_source_format() {
        let stats = RtkStats {
            bytes_before: 2000,
            bytes_after: 500,
            hits: vec![
                RtkHit {
                    shape: "openai-tool",
                    filter: "tree",
                    saved: 1000,
                },
                RtkHit {
                    shape: "claude-string",
                    filter: "tree",
                    saved: 500,
                },
                RtkHit {
                    shape: "claude-array",
                    filter: "grep",
                    saved: 0,
                },
            ],
        };
        assert_eq!(
            format_rtk_log(Some(&stats)).as_deref(),
            Some("[RTK] saved 1500B / 2000B (75.0%) via [tree,grep] hits=3")
        );
        assert_eq!(format_rtk_log(None), None);
        let empty = RtkStats::default();
        assert_eq!(format_rtk_log(Some(&empty)), None);
    }

    #[test]
    fn a_zero_sized_before_reports_pct_zero() {
        let stats = RtkStats {
            bytes_before: 0,
            bytes_after: 0,
            hits: vec![RtkHit {
                shape: "x",
                filter: "y",
                saved: 0,
            }],
        };
        assert_eq!(
            format_rtk_log(Some(&stats)).as_deref(),
            Some("[RTK] saved 0B / 0B (0%) via [y] hits=1")
        );
    }
}
