//! Emits `openaiToAntigravityRequest` results (both branches) for
//! `tests/compat/translator-antigravity-crosscheck.mjs`.
//!
//! The JS side stubs `crypto.randomUUID`, `generateProjectId`'s RNG and
//! `Date.now` to the same constants, so ids are comparable.

use serde_json::{json, Value};
use translator_openai_core::gemini::{
    openai_to_antigravity_request, EnvelopeEntropy, GeminiRequestContext,
};
use utils_core::MemorySignatures;

const UUID: &str = "00000000-1111-4222-8333-444444444444";
const PROJECT: &str = "useful-fuze-abcde";
const SESSION: &str = "-4242424242";

fn main() {
    let bodies: Vec<(Value, Value)> = vec![
        // Claude model: text, tool_use pair, a tool_result with a text array,
        // tools and a system prompt — every branch of the converter.
        (
            json!("claude-sonnet-4.5"),
            json!({
                "messages": [
                    {"role": "system", "content": "be brief"},
                    {"role": "user", "content": "list files"},
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"type": "function", "id": "t1", "function": {"name": "list_dir", "arguments": "{\"path\":\"/\"}"}},
                    ]},
                    {"role": "tool", "tool_call_id": "t1", "content": [
                        {"type": "text", "text": "a.txt"},
                        {"type": "text", "text": "b.txt"},
                    ]},
                    {"role": "user", "content": "again"},
                ],
                "tools": [{"type": "function", "function": {
                    "name": "list_dir", "description": "list",
                    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
                }}],
                "temperature": 0.4,
                "max_tokens": 900,
            }),
        ),
        // Claude model with no temperature/max_tokens/tools/system: the
        // `|| 1` and `|| 4096` defaults, and no toolConfig.
        (
            json!("claude-haiku-4-5"),
            json!({"messages": [{"role": "user", "content": "hi"}]}),
        ),
        // Claude with an image part and a non-object tool_result payload, plus
        // a tool whose input is an object (not a JSON string).
        (
            json!("CLAUDE-x"),
            json!({
                "messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": "see"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}},
                    ]},
                    {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "u1", "name": "run<it>", "input": {"cmd": "ls"}},
                        {"type": "text", "text": "after"},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "u1", "content": {"ok": true}},
                    ]},
                ],
            }),
        ),
        // Gemini model: the other branch, for the same body.
        (
            json!("gemini-3-pro"),
            json!({
                "messages": [{"role": "user", "content": "hi"}],
                "temperature": 0.7,
                "max_tokens": 100,
            }),
        ),
        // Claude model, max_tokens 0 and temperature 0 — both falsy, so the
        // defaults apply; and an empty messages array.
        (
            json!("claude-sonnet-4.5"),
            json!({"messages": [], "max_tokens": 0, "temperature": 0}),
        ),
    ];

    let mut out: Vec<Value> = Vec::new();
    for (model, body) in &bodies {
        let mut signatures = MemorySignatures::new();
        let mut context = GeminiRequestContext {
            session_id: Some(&json!(SESSION)),
            signatures: &mut signatures,
            now_ms: 1_700_000_000_000,
        };
        let entropy = EnvelopeEntropy {
            uuid: UUID,
            project_id: PROJECT,
            session_id: &json!(SESSION),
        };
        out.push(openai_to_antigravity_request(
            model,
            body,
            Some(&json!(true)),
            translator_openai_core::gemini::DEFAULT_THINKING_AG_SIGNATURE,
            &mut context,
            &entropy,
        ));
    }

    println!(
        "{}",
        serde_json::to_string(&json!({ "antigravityRequest": out })).expect("serialisable")
    );
}
