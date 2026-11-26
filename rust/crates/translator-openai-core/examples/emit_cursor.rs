//! Emits `openaiToCursorRequest` results for
//! `tests/compat/translator-cursor-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::cursor::openai_to_cursor_request;

fn main() {
    let bodies: Vec<Value> = vec![
        // Every dropped key present, plus a key the source keeps.
        json!({
            "model": "m",
            "user": "u",
            "metadata": {"a": 1},
            "tool_choice": "auto",
            "stream_options": {"include_usage": true},
            "system": "s",
            "temperature": 0.2,
            "max_tokens": 5,
            "messages": [{"role": "user", "content": "hi"}],
        }),
        // System turn, image-only user turn, an assistant with tool_calls and
        // its tool reply, then an empty user turn.
        json!({
            "messages": [
                {"role": "system", "content": "be brief"},
                {"role": "system", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": 5}]},
                {"role": "user", "content": [{"type": "text", "text": "q"}, {"type": "image_url", "image_url": {"url": "x"}}]},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"index": 0, "id": "c1", "type": "function", "function": {"name": "f", "arguments": "{}"}},
                    {"index": 1, "id": "c2\nsecond", "type": "function", "function": {"name": "g", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
                {"role": "tool", "tool_call_id": "c2", "name": "explicit", "content": [
                    {"type": "text", "text": "a<b & c>"},
                    {"type": "text", "text": 7},
                ]},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "y"}}]},
            ],
        }),
        // Claude-shaped assistant tool_use blocks and user tool_result blocks,
        // with a normalized (first-line) id lookup and an unknown id.
        json!({
            "messages": [
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "t1\nmore", "name": "read_file", "input": {"p": "a<b"}},
                    {"type": "tool_use", "id": "", "name": "nameless"},
                    {"type": "tool_use", "name": 5, "input": null},
                    {"type": "text", "text": "aside"},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1\nmore", "content": "x&y"},
                    {"type": "tool_result", "tool_use_id": "unknown"},
                    {"type": "text", "text": ""},
                    "not an object",
                ]},
            ],
        }),
        // Control characters in a tool result, and an assistant whose content
        // array has no tool_use but does have text.
        json!({
            "messages": [
                {"role": "tool", "tool_call_id": "z", "content": "a\u{0}b\u{8}c\u{b}d\u{1f}e\u{7f}f\tg\nh"},
                {"role": "assistant", "content": [{"type": "text", "text": "only text"}]},
                {"role": "assistant", "content": [{"type": "image", "source": {"x": 1}}]},
                {"role": "developer", "content": "ignored"},
            ],
        }),
        // No messages key, and messages is not an array.
        json!({"model": "m", "system": "drop me"}),
        json!({"messages": "abc"}),
        // tool_calls with no function and a non-object entry.
        json!({
            "messages": [
                {"role": "assistant", "content": "x", "tool_calls": [{"id": "c9"}, 5]},
                {"role": "tool", "tool_call_id": "c9", "content": "r"},
            ],
        }),
    ];

    let out: Vec<Value> = bodies.iter().map(openai_to_cursor_request).collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "cursorRequest": out })).expect("serialisable")
    );
}
