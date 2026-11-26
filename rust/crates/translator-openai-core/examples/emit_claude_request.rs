//! Emits `openaiToClaudeRequest` / `openaiToClaudeRequestForAntigravity`
//! results for `tests/compat/translator-claude-request-crosscheck.mjs`.
//!
//! Inputs are fixed literals mirrored by the JS side, so both run the same
//! bodies. Output is the whole request body, key order included.

use serde_json::{json, Value};
use translator_openai_core::claude_request::{
    openai_to_claude_request, openai_to_claude_request_for_antigravity,
};

fn main() {
    let bodies: Vec<(Value, Value, Option<Value>)> = vec![
        // 1 — response_format json_schema, tools with + without a type, a
        //     forced tool_choice, temperature and max_tokens.
        (
            json!("claude-sonnet-4.5"),
            json!({
                "max_tokens": 100,
                "temperature": 0.3,
                "messages": [
                    {"role": "system", "content": "Answer like a tutor."},
                    {"role": "user", "content": "What is 2+2?"},
                    {"role": "assistant", "content": [{"type": "text", "text": "4"},
                                                      {"type": "thinking", "thinking": "hm", "signature": "s"}]},
                ],
                "tools": [
                    {"type": "function", "function": {"name": "echo", "description": "d",
                        "parameters": {"type": "object", "properties": {"x": {"type": "string"}}}}},
                    {"function": {"name": "echo", "parameters": {"type": "object"}}},
                    {"type": "web_search_20250305", "name": "web_search"},
                    {"type": "function", "function": {"name": "bare"}},
                ],
                "tool_choice": {"type": "function", "function": {"name": "echo"}},
                "response_format": {"type": "json_schema", "json_schema": {"schema": {
                    "type": "object",
                    "properties": {"answer": {"type": "number"}, "why": {"type": "string"}},
                    "required": ["answer"],
                }}},
            }),
            Some(json!(true)),
        ),
        // 2 — billing headers in a string turn, block turns and a masked one;
        //     mixed-case and CRLF variants; a later block after a stable prefix.
        (
            json!("claude-opus-4-8"),
            json!({
                "messages": [
                    {"role": "system", "content": "x-anthropic-billing-header: cc_version=2.1.322; cc_entrypoint=cli;\nFollow the project instructions.\nKeep answers concise."},
                    {"role": "system", "content": [
                        {"type": "text", "text": "X-ANTHROPIC-BILLING-HEADER: CC_VERSION=2.1.323;\r\nSecond block."},
                    ]},
                    {"role": "system", "content": "Stable prefix\nx-anthropic-billing-header: cc_workload=cron;\nBody"},
                    {"role": "system", "content": "x-anthropic-billing-header: only-header"},
                    {"role": "user", "content": "x-anthropic-billing-header: not-stripped-in-user-text"},
                ],
                "response_format": {"type": "json_object"},
            }),
            Some(json!(false)),
        ),
        // 3 — tool result with image parts, an unsupported part, and a missing
        //     content key; `is_error` from the source object.
        (
            json!("claude-haiku-4-5"),
            json!({
                "messages": [
                    {"role": "user", "content": "look"},
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"type": "function", "id": "t1", "function": {"name": "v", "arguments": "{\"q\":\"x\"}"}},
                        {"type": "function", "id": "t2", "function": {"name": "v", "arguments": "not json"}},
                        {"type": "other", "id": "t3", "function": {"name": "ignored", "arguments": "{}"}},
                    ]},
                    {"role": "tool", "tool_call_id": "t1", "content": [
                        {"type": "text", "text": "shot"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                        {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                        {"type": "image_url", "image_url": {"url": "ftp://x/z"}},
                        {"type": "input_audio", "input_audio": {"data": "AAA"}},
                    ], "status": "error"},
                    {"role": "tool", "tool_call_id": "t2"},
                ],
            }),
            Some(json!(true)),
        ),
        // 4 — a Claude-shaped user turn carrying tool_result blocks (content
        //     array and missing), a pdf file, a non-pdf file, an image part and
        //     an OpenAI-style image_url part.
        (
            json!("claude-x"),
            json!({
                "messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": ""},
                        {"type": "text", "text": "read"},
                        {"type": "file", "file": {"filename": "d.pdf", "file_data": "data:application/pdf;base64,JVBERi0xLjE="}},
                        {"type": "file", "file": {"file_data": "data:image/png;base64,QUJD"}},
                        {"type": "file", "file": {"file_data": "https://x/d.pdf"}},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QQ=="}},
                        {"type": "image_url", "image_url": {"url": "data:image/webp;base64,QUJD"}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "u1", "content": [{"type": "text", "text": "ok"}]},
                        {"type": "tool_result", "tool_use_id": "u2", "is_error": true},
                    ]},
                ],
            }),
            None,
        ),
        // 5 — assistant string vs array content, a tool_use passthrough with no
        //     input, and a thinking block that must lose cache_control.
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "assistant", "content": "plain"},
                    {"role": "assistant", "content": [{"type": "text", "text": 5}]},
                    {"role": "assistant", "content": {"weird": "object"}},
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "a1", "name": "f"},
                        {"type": "tool_use", "id": "a2", "name": "g", "input": {"z": 1.0}},
                        {"type": "thinking", "thinking": "t", "cache_control": {"type": "ephemeral"}},
                    ]},
                    {"role": "weird", "content": "x"},
                ],
            }),
            Some(json!(false)),
        ),
        // 6 — empty / falsy shapes: max_tokens 0, tools [], tool_choice "none",
        //     messages not an array, no messages key at all.
        (
            json!("m"),
            json!({
                "max_tokens": 0,
                "tools": [],
                "tool_choice": "none",
                "messages": "not an array",
            }),
            Some(json!(true)),
        ),
        (json!("m"), json!({"messages": []}), None),
        // 7 — thinking budget above the tool floor, and a string max_tokens.
        (
            json!("claude-sonnet-4.5"),
            json!({
                "max_tokens": "5000",
                "thinking": {"budget_tokens": 90000},
                "tools": [{"type": "function", "function": {"name": "f"}}],
                "messages": [{"role": "user", "content": "q"}],
            }),
            Some(json!(true)),
        ),
        // 8 — consecutive same-role turns, a tool turn between them, and a
        //     trailing assistant turn so the cache marker has a target.
        (
            json!("m"),
            json!({
                "messages": [
                    {"role": "user", "content": "a"},
                    {"role": "user", "content": "b"},
                    {"role": "assistant", "content": [{"type": "text", "text": "c"}]},
                    {"role": "user", "content": "d"},
                    {"role": "assistant", "content": [{"type": "image", "source": {"type": "url", "url": "https://x"}}]},
                ],
            }),
            Some(json!(false)),
        ),
    ];

    let mut request: Vec<Value> = Vec::new();
    let mut antigravity: Vec<Value> = Vec::new();
    for (model, body, stream) in &bodies {
        request.push(openai_to_claude_request(model, body, stream.as_ref()));
        antigravity.push(openai_to_claude_request_for_antigravity(
            model,
            body,
            stream.as_ref(),
        ));
    }

    let out = json!({ "claudeRequestBody": request, "claudeRequestAntigravity": antigravity });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
