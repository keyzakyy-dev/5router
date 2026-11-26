//! Emits `claude-message-core` results as JSON for
//! `tests/compat/claude-message-crosscheck.mjs`.

use claude_message_core::openai_completion_to_claude_message;
use serde_json::{json, Value};

const NOW: i64 = 1_700_000_000_000;

fn main() {
    let cases: Vec<Value> = vec![
        json!({}),
        json!({"choices": []}),
        json!({"choices": [null]}),
        json!({"choices": [{}]}),
        json!({
            "id": "chatcmpl-abc",
            "model": "m",
            "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 4},
        }),
        json!({
            "id": "msg_keep",
            "choices": [{"message": {"content": ""}, "finish_reason": "length"}],
        }),
        json!({
            "id": "",
            "model": "",
            "choices": [{"message": {}, "finish_reason": "tool_calls"}],
        }),
        json!({
            "choices": [{
                "message": {
                    "reasoning_content": "why",
                    "content": "text",
                    "tool_calls": [{"id": "call_1", "function": {"name": "f", "arguments": "{\"a\":1}"}}],
                },
            }],
        }),
        // `reasoning` string alias, and a non-string `reasoning` (ignored).
        json!({"choices": [{"message": {"reasoning": "alias", "content": "c"}}]}),
        json!({"choices": [{"message": {"reasoning": {"x": 1}, "content": "c"}}]}),
        json!({"choices": [{"message": {"reasoning": 7, "content": "c"}}]}),
        json!({"choices": [{"message": {"reasoning": "", "content": "c"}}]}),
        // `provider_specific_fields.reasoning_content` wins over `reasoning`.
        json!({"choices": [{"message": {
            "provider_specific_fields": {"reasoning_content": "psf"},
            "reasoning": "alias",
        }}]}),
        // `reasoning_content` wins over both.
        json!({"choices": [{"message": {
            "reasoning_content": "rc",
            "provider_specific_fields": {"reasoning_content": "psf"},
            "reasoning": "alias",
        }}]}),
        // Empty `reasoning_content` falls through (falsy).
        json!({"choices": [{"message": {"reasoning_content": "", "reasoning": "alias"}}]}),
        // Non-string content is ignored; only a string produces a text block.
        json!({"choices": [{"message": {"content": [{"type": "text", "text": "x"}]}}]}),
        // Tool calls: missing id/name, object arguments, non-object arguments.
        json!({"choices": [{"message": {"tool_calls": [{"function": {"arguments": "{}"}}]}}]}),
        json!({"choices": [{"message": {"tool_calls": [
            {"id": "a", "function": {"name": "f", "arguments": "{\"b\":2}"}},
            {"id": "b", "name": "top", "arguments": {"c": 3}},
            {"function": {"name": "g", "arguments": "{bad"}},
        ]}}]}),
        json!({"choices": [{"message": {"tool_calls": []}}]}),
        json!({"choices": [{"message": {"tool_calls": "notarray", "content": "c"}}]}),
        // Usage fallbacks.
        json!({"choices": [{}], "usage": {"input_tokens": 7, "output_tokens": 8}}),
        json!({"choices": [{}], "usage": {"prompt_tokens": 0, "completion_tokens": null}}),
        json!({"choices": [{}], "usage": null}),
        // finish_reason mapping through fromOpenAIFinish(claude).
        json!({"choices": [{"finish_reason": "content_filter"}]}),
        json!({"choices": [{"finish_reason": "weird"}]}),
        json!({"choices": [{"finish_reason": null}]}),
        json!({"choices": [{}], "model": "kept"}),
        // `chatcmpl-` id stripping only at the start.
        json!({"id": "x-chatcmpl-1", "choices": [{}]}),
        json!({"id": 42, "choices": [{}]}),
    ];

    let results: Vec<Value> = cases
        .iter()
        .map(|c| openai_completion_to_claude_message(c, NOW))
        .collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("serialise")
    );
}
