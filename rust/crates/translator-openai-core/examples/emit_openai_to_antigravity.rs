//! Emits `openaiToAntigravityResponse` results for
//! `tests/compat/translator-openai-to-antigravity-crosscheck.mjs`.
//!
//! Two scripted streams: one plain text turn with a usage tail, and one tool
//! turn whose arguments arrive in fragments and whose name is cloak-prefixed.

use serde_json::{json, Value};
use translator_openai_core::openai_to_antigravity::{
    openai_to_antigravity_response, AntigravityResponseState,
};

const NOW: i64 = 1_700_000_000_000;

fn run(chunks: &[Value], tool_name_map: Option<Vec<(String, String)>>) -> Vec<Value> {
    let mut state = AntigravityResponseState::new();
    state.tool_name_map = tool_name_map;
    chunks
        .iter()
        .map(|chunk| {
            openai_to_antigravity_response(
                if chunk.is_null() { None } else { Some(chunk) },
                &mut state,
                NOW,
            )
            .unwrap_or(Value::Null)
        })
        .collect()
}

fn main() {
    let plain: Vec<Value> = vec![
        // No `id`/`model`: both take their fallbacks.
        json!({"choices": [{"index": 0, "delta": {"reasoning_content": "thinking"}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {"content": "He"}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {"reasoning": "alias"}, "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {"content": "llo"}, "finish_reason": "stop"}]}),
        // A usage-only chunk after the finish: nothing emitted, usage kept.
        json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]}),
        Value::Null,
    ];

    let tools: Vec<Value> = vec![
        // Ids and models are present here, so neither fallback fires.
        json!({"id": "chatcmpl-1", "model": "om", "choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 0, "id": "t1", "function": {"name": "re", "arguments": "{\"a\":"}}]},
            "finish_reason": null}]}),
        json!({"choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 0, "function": {"name": "ad", "arguments": "1}"}}]},
            "finish_reason": null}]}),
        // A second call with no arguments at all, plus content in the same chunk.
        json!({"choices": [{"index": 0,
            "delta": {"content": "done", "tool_calls": [{"index": 1, "id": "t2", "function": {"name": "read_ide"}}]},
            "finish_reason": "tool_calls"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3,
                "completion_tokens_details": {"reasoning_tokens": 7},
                "prompt_tokens_details": {"cached_tokens": 4}}}),
        // A broken accumulator: arguments that are not JSON.
        json!({"choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 0, "id": "t3", "function": {"name": "bad", "arguments": "nope"}}]},
            "finish_reason": null}]}),
        json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "content_filter"}]}),
        // A tool_calls-only chunk with no finish and no content: swallowed.
        json!({"choices": [{"index": 0,
            "delta": {"tool_calls": [{"index": 5, "function": {"arguments": "{}"}}]},
            "finish_reason": null}]}),
    ];

    let out = json!({
        "antigravityResponsePlain": run(&plain, None),
        "antigravityResponseTools": run(
            &tools,
            Some(vec![("read_ide".to_string(), "read".to_string())]),
        ),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
