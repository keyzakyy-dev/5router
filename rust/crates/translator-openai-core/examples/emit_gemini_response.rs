//! Emits `geminiToOpenAIResponse` results for
//! `tests/compat/translator-gemini-response-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::gemini_response::{gemini_to_openai_response, GeminiResponseState};
use utils_core::MemorySignatures;

const NOW: i64 = 1_700_000_000_000;

fn run(chunks: &[Value], tool_name_map: Option<Vec<(String, String)>>) -> Value {
    let mut state = GeminiResponseState::new();
    state.tool_name_map = tool_name_map;
    state.session_id = Some(json!("sess"));
    let mut signatures = MemorySignatures::new();
    let steps: Vec<Value> = chunks
        .iter()
        .map(|chunk| {
            gemini_to_openai_response(
                if chunk.is_null() { None } else { Some(chunk) },
                &mut state,
                &mut signatures,
                NOW,
            )
            .map(Value::Array)
            .unwrap_or(Value::Null)
        })
        .collect();
    json!({ "steps": steps, "signatures": signatures.len() })
}

fn main() {
    // A plain text turn through the Antigravity wrapper, then usage + finish.
    let plain: Vec<Value> = vec![
        json!({"response": {"candidates": [{"content": {"parts": [{"text": "He"}]}}],
            "responseId": "r1", "modelVersion": "gemini-3"}}),
        json!({"response": {"candidates": [{"content": {"parts": [
            {"thought": true, "text": "hm"},
            {"text": "llo"},
        ]}}]}}),
        json!({"response": {"candidates": [{"finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 3, "candidatesTokenCount": 2, "totalTokenCount": 5}}}),
        // A bare chunk (no wrapper) reuses the state's ids.
        json!({"candidates": [{"content": {"parts": [{"text": "more"}]}}]}),
        json!(null),
        json!({"candidates": []}),
    ];

    // Signatures, tool calls, images and the Stop→tool_calls upgrade.
    let tools: Vec<Value> = vec![
        json!({"response": {"candidates": [{"content": {"parts": [
            // Standalone signature: kept pending, emits nothing.
            {"thoughtSignature": "sig-pending"},
            // Signed text + call in one part.
            {"thoughtSignature": "sig-a", "text": "thinking out loud"},
        ]}}], "responseId": "r2"}}),
        json!({"response": {"candidates": [{"content": {"parts": [
            {"functionCall": {"name": "read_ide", "args": {"p": 1}}},
        ]}}]}}),
        json!({"response": {"candidates": [{"content": {"parts": [
            {"text": "", "functionCall": {"id": "explicit", "name": "g"}},
            {"inlineData": {"mimeType": "image/png", "data": "QUJD"}},
            {"inline_data": {"data": "X"}},
            {"inlineData": {}},
        ]}}]}}),
        json!({"response": {"candidates": [{"finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 1, "candidatesTokenCount": 1, "totalTokenCount": 2}}}),
        // A thought part with no signature is still a reasoning delta.
        json!({"response": {"candidates": [{"content": {"parts": [{"thought": true, "text": "more"}]}}]}}),
        json!({"response": {"candidates": [{"finishReason": "MAX_TOKENS"}]}}),
    ];

    // No signature anywhere: the pending-thought path with a spaced-low budget.
    let no_sig: Vec<Value> = vec![
        json!({"response": {"candidates": [{"content": {"parts": [
            {"text": "x", "functionCall": {"name": "h", "args": {}}},
        ]}}]}}),
        json!({"response": {"candidates": [{"finishReason": "STOP"}]}}),
    ];

    let out = json!({
        "geminiResponsePlain": run(&plain, None),
        "geminiResponseTools": run(
            &tools,
            Some(vec![("read_ide".to_string(), "read".to_string())]),
        ),
        "geminiResponseNoSig": run(&no_sig, None),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
