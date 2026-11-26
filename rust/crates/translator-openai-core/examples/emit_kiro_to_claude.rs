//! Emits `kiroToClaudeResponse` results for
//! `tests/compat/translator-kiro-to-claude-crosscheck.mjs`.

use serde_json::{json, Map, Value};
use translator_openai_core::kiro_to_claude::{
    kiro_to_claude_non_streaming, kiro_to_claude_response, KiroToClaudeState,
};

const NOW: i64 = 1_700_000_000_000;

fn run(chunks: &[Value], tool_name_map: Option<Vec<(String, String)>>) -> Value {
    let mut state = KiroToClaudeState::new();
    state.tool_name_map = tool_name_map;
    let steps: Vec<Value> = chunks
        .iter()
        .map(|chunk| {
            kiro_to_claude_response(
                if chunk.is_null() { None } else { Some(chunk) },
                &mut state,
                NOW,
            )
            .map(Value::Array)
            .unwrap_or(Value::Null)
        })
        .collect();
    let mut out = Map::new();
    out.insert("steps".into(), Value::Array(steps));
    out.insert(
        "finishReason".into(),
        state.finish_reason.clone().unwrap_or(Value::Null),
    );
    out.insert("usage".into(), state.usage.clone().unwrap_or(Value::Null));
    out.insert("nextBlockIndex".into(), json!(state.next_block_index));
    out.insert(
        "messageId".into(),
        state.message_id.clone().unwrap_or(Value::Null),
    );
    out.insert("model".into(), state.model.clone().unwrap_or(Value::Null));
    Value::Object(out)
}

fn main() {
    // A thinking block, then text, then a tool call whose id and arguments
    // arrive across chunks — the whole state machine in one stream.
    let mixed: Vec<Value> = vec![
        json!({"id": "chatcmpl-abc", "model": "kiro-x",
            "choices": [{"delta": {"reasoning_content": "think"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2,
                "prompt_tokens_details": {"cached_tokens": 3, "cache_creation_tokens": 1}}}),
        json!({"choices": [{"delta": {"reasoning": "more reasoning"}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"content": "Hel"}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"content": "lo"}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "t1", "function": {"name": "read_ide", "arguments": "{\"p\":"}},
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "function": {"arguments": "\"/a\"}"}},
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
    ];

    // Two tools, interleaved arguments, then a length finish. Also exercises
    // the `tool_calls` entry with no `id` (arguments only).
    let two_tools: Vec<Value> = vec![
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "a", "function": {"name": "one", "arguments": "{}"}},
            {"index": 1, "id": "b", "function": {"name": "two", "arguments": ""}},
            {"index": 2, "function": {"arguments": "no-id args"}},
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 1, "function": {"arguments": "{\"x\":"}},
        ]}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {"content": "after tools"}, "finish_reason": null}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "length"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 9}}),
    ];

    // Odd shapes: a string chunk, `[DONE]`, invalid JSON, a chunk with no
    // choices, an empty id, cache values via both spellings.
    let odd: Vec<Value> = vec![
        json!("  "),
        json!("[DONE]"),
        json!("data: {\"choices\":[{\"delta\":{\"content\":\"from data prefix\"}}]}"),
        json!("not json"),
        json!({"choices": []}),
        json!({"id": "chatcmpl-", "choices": [{"delta": {"content": "x"}}]}),
        json!({"choices": [{"delta": {}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 2, "completion_tokens": 3,
                "cache_read_input_tokens": 7, "cache_creation_input_tokens": 0}}),
        json!({"choices": [{"delta": {}, "finish_reason": "weird"}]}),
    ];

    // An empty stream that only ever carried a finish reason.
    let finish_only: Vec<Value> =
        vec![json!({"choices": [{"delta": {}, "finish_reason": "stop"}]})];

    let non_streaming: Vec<Value> = vec![
        json!({"model": "kiro-x", "choices": [{"message": {
                "content": "text",
                "tool_calls": [
                    {"id": "t1", "function": {"name": "read_ide", "arguments": "{\"p\":1}"}},
                    {"function": {"name": "two", "arguments": "not json"}},
                    {"id": "t3", "function": {"name": "three"}},
                ]},
            "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 4, "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 2, "cache_creation_tokens": 1}}}),
        json!({"choices": [{"message": {"content": "", "tool_calls": []}}]}),
        json!({}),
        json!({"choices": [{"message": {"content": "c", "tool_calls": "not an array"}}],
            "usage": {"prompt_tokens": 0, "completion_tokens": 0}}),
    ];

    let with_map = Some(vec![("read_ide".to_string(), "read".to_string())]);

    let out = json!({
        "mixed": run(&mixed, with_map.clone()),
        "twoTools": run(&two_tools, None),
        "odd": run(&odd, None),
        "finishOnly": run(&finish_only, None),
        "nonStreaming": non_streaming
            .iter()
            .map(|data| kiro_to_claude_non_streaming(data, NOW))
            .collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
