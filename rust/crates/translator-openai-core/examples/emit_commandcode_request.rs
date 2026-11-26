//! Emits `openaiToCommandCodeRequest` results for
//! `tests/compat/translator-commandcode-request-crosscheck.mjs`.
//!
//! The environment values (`cwd`, platform, date, uuid) are constants here and
//! pinned to the same values on the JS side.

use serde_json::{json, Value};
use translator_openai_core::commandcode_request::{openai_to_command_code_request, CommandCodeEnv};

const WORKING_DIR: &str = "/work";
const PLATFORM: &str = "linux";
const DATE: &str = "2026-11-26";
const UUID: &str = "00000000-1111-4222-8333-444444444444";
const SESSION: &str = "session-abc";

fn main() {
    let cases: Vec<(Value, Value, Option<Value>, Option<Value>)> = vec![
        // Full body: system turns, assistant with reasoning + calls, a tool
        // reply resolved through the map, tools in both shapes, sampling params.
        (
            json!("commandcode-x"),
            json!({
                "messages": [
                    {"role": "system", "content": "be brief"},
                    {"role": "system", "content": [{"type": "text", "text": "second"}, "raw", {"type": "text", "text": 5}]},
                    {"role": "system", "content": ""},
                    {"role": "user", "content": "look"},
                    {"role": "assistant", "reasoning_content": "hm", "content": "answer", "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                        {"id": "c2", "function": {"name": "g", "arguments": "5"}},
                        {"id": "c3", "function": {"name": "h", "arguments": "not json"}},
                        {"id": "c4", "function": {"name": "i"}},
                    ]},
                    {"role": "tool", "tool_call_id": "c1", "content": "ok"},
                    {"role": "tool", "tool_call_id": "unknown", "status": "error", "content": "boom"},
                    {"role": "tool", "tool_call_id": "c2", "name": "explicit", "is_error": true, "content": [{"type": "text", "text": "a"}, "b"]},
                ],
                "tools": [
                    {"type": "function", "function": {"name": "a", "description": "d", "parameters": {"type": "object"}}},
                    {"type": "function", "function": {"name": "b"}},
                    {"name": "c", "input_schema": {"type": "object"}},
                    {"name": "d", "parameters": {"type": "object"}},
                    {"name": "e"},
                    null,
                ],
                "max_tokens": 123,
                "temperature": 0.9,
                "top_p": 0.5,
                "reasoning_effort": "high",
            }),
            Some(json!(true)),
            Some(json!(SESSION)),
        ),
        // Content shapes: images in every supported form, a remote URL, strings,
        // unknown parts, null/empty content, and an array content for tool/role.
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": "see"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                        {"type": "image_url", "image_url": "data:image/webp;base64,QQ=="},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QQ=="}},
                        {"type": "image", "image": "data:image/gif;base64,QQ==", "mimeType": "image/gif"},
                        {"type": "image", "image": "data:image/gif;base64,QQ==", "mimeType": ""},
                        {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                        "plain string",
                        {"type": "unknown", "text": "fallback text"},
                        {"type": "unknown"},
                        {"type": "image"},
                        5,
                    ]},
                    {"role": "user", "content": null},
                    {"role": "user", "content": []},
                    {"role": "user", "content": 7},
                    {"role": "developer", "content": "kept as user"},
                ],
            }),
            Some(json!(false)),
            None,
        ),
        // Reasoning precedence and non-string effort; max_output_tokens fallback.
        (
            json!("m"),
            json!({
                "messages": [],
                "max_tokens": null,
                "max_output_tokens": 7,
                "temperature": null,
                "top_p": null,
                "output_config": {"effort": "low"},
                "reasoning": {"effort": "medium"},
            }),
            None,
            Some(json!("")),
        ),
        (
            json!("m"),
            json!({
                "messages": [],
                "reasoning": {"effort": "medium"},
                "reasoning_effort": 5,
            }),
            Some(json!(true)),
            Some(json!(0)),
        ),
        // An empty assistant turn keeps a placeholder text block; a tool turn
        // with no content yields an empty value.
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "assistant", "content": null},
                    {"role": "assistant", "content": "", "thought": "  "},
                    {"role": "tool", "content": null},
                    {"role": "assistant", "tool_calls": []},
                ],
            }),
            Some(json!(true)),
            Some(json!(SESSION)),
        ),
        // No messages key at all.
        (json!("m"), json!({}), Some(json!(true)), None),
    ];

    let env = CommandCodeEnv {
        working_dir: WORKING_DIR,
        platform: PLATFORM,
        date: DATE,
        uuid: UUID,
    };

    let out: Vec<Value> = cases
        .iter()
        .map(|(model, body, stream, session)| {
            openai_to_command_code_request(model, body, stream.as_ref(), session.as_ref(), &env)
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "commandcodeRequest": out })).expect("serialisable")
    );
}
