//! Emits `cursorToOpenAIResponse` results for
//! `tests/compat/translator-cursor-response-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::cursor_response::cursor_to_openai_response;

fn main() {
    let chunks: Vec<Value> = vec![
        // Falsy inputs: the only branch that does anything.
        json!(null),
        json!(0),
        json!(""),
        json!(false),
        // `{}` is truthy.
        json!({}),
        // Every shape the source's branches name, plus one it does not.
        json!({"object": "chat.completion.chunk", "choices": [{"index": 0, "delta": {"content": "x"}}]}),
        json!({"object": "chat.completion", "choices": [{"index": 0, "message": {"content": "x"}}]}),
        json!({"object": "other", "choices": []}),
        json!({"choices": []}),
        // Key order is a passthrough detail worth pinning.
        json!({"z": 1, "object": "chat.completion.chunk", "a": [1, 2]}),
    ];

    let out: Vec<Value> = chunks
        .iter()
        .map(|chunk| cursor_to_openai_response(Some(chunk)).unwrap_or(Value::Null))
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "cursorResponse": out })).expect("serialisable")
    );
}
