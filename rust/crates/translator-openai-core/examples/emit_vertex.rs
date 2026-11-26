//! Emits `openaiToVertexRequest` results for
//! `tests/compat/translator-vertex-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::gemini::GeminiRequestContext;
use translator_openai_core::vertex::openai_to_vertex_request;
use utils_core::MemorySignatures;

fn main() {
    let bodies: Vec<Value> = vec![
        // A tool pair: the converter stamps a synthetic signature on the first
        // functionCall, and Vertex must see its own signature and no ids.
        json!({
            "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"type": "function", "id": "c1", "function": {"name": "f", "arguments": "{\"a\":1}"}},
                    {"type": "function", "id": "c2", "function": {"name": "g", "arguments": "{}"}},
                ]},
                {"role": "tool", "tool_call_id": "c1", "content": "ok"},
            ],
            "tools": [{"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}}],
        }),
        // No tools at all — nothing to sign.
        json!({
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.5,
        }),
        // Reasoning with a caller-supplied signature, plus an image part.
        json!({
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "look"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                ]},
                {"role": "assistant", "content": null, "reasoning_content": "hm", "tool_calls": [
                    {"type": "function", "id": "c9", "function": {"name": "h", "arguments": "{}"}},
                ]},
            ],
            "tools": [{"type": "function", "function": {"name": "h", "parameters": {"type": "object"}}}],
        }),
    ];

    let mut out: Vec<Value> = Vec::new();
    for body in &bodies {
        let mut signatures = MemorySignatures::default();
        let mut context = GeminiRequestContext {
            session_id: None,
            signatures: &mut signatures,
            now_ms: 1_700_000_000_000,
        };
        out.push(openai_to_vertex_request(
            &json!("gemini-3-pro"),
            body,
            &mut context,
        ));
    }

    println!(
        "{}",
        serde_json::to_string(&json!({ "vertexRequest": out })).expect("serialisable")
    );
}
