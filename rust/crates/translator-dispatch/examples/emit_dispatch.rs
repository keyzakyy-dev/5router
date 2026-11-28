//! Emits `translateRequest` results for
//! `tests/compat/translator-dispatch-crosscheck.mjs`.
//!
//! Every case runs the real pipeline (strip → normalize → tool ids → thinking →
//! pair → target cleanup) with a fixed clock, so the comparison covers the
//! ordering the source's `translateRequest` performs, not just one translator.

use serde_json::{json, Value};
use translator_dispatch::{
    translate_request, DispatchEnv, RequestContext, StreamState, TranslatorStates,
};

const NOW: i64 = 1_700_000_000_000;
const UUID: &str = "00000000-0000-4000-8000-000000000000";

fn run(
    from: &str,
    to: &str,
    model: Value,
    provider: Option<&str>,
    stream: bool,
    strip: &[&str],
    body: Value,
) -> Value {
    let mut env = DispatchEnv {
        now_ms: NOW,
        uuid: UUID,
        ..DispatchEnv::default()
    };
    let ctx = RequestContext {
        source_format: from,
        target_format: to,
        model: &model,
        stream,
        credentials: None,
        provider,
        strip_list: strip,
    };
    let out = translate_request(&ctx, &mut env, body);
    json!({
        "body": out.body,
        "sessionId": out.client_session_id,
        "customToolNames": out.custom_tool_names,
    })
}

fn main() {
    let claude_req = json!({
        "model": "claude-3",
        "max_tokens": 100,
        "messages": [
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [{"type": "text", "text": "hello"}]},
        ],
        "tools": [{"name": "Read", "input_schema": {"type": "object"}}],
        "system": "be brief",
    });

    let openai_req = json!({
        "model": "gpt-4",
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": [
                {"type": "text", "text": "look"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
            ]},
        ],
        "tools": [{"type": "function", "function": {"name": "f", "parameters": {"type": "object"}}}],
        "tool_choice": "auto",
        "thinking": {"type": "enabled", "budget_tokens": 1000},
    });

    let gemini_req = json!({
        "contents": [{"role": "user", "parts": [{"text": "hi"}]}],
        "generationConfig": {"temperature": 0.2},
    });

    // A Responses client body: instructions, mixed input items, a custom tool, a
    // hosted tool without a name, and the Responses-only knobs.
    let responses_req = json!({
        "model": "gpt-5",
        "instructions": "be brief",
        "input": [
            {"role": "user", "content": [
                {"type": "input_text", "text": "look"},
                {"type": "input_image", "image_url": "https://x/y.png"},
            ]},
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "hmm"}],
             "encrypted_content": "enc"},
            {"type": "message", "role": "assistant", "content": [
                {"type": "output_text", "text": "sure"},
            ]},
            {"type": "function_call", "call_id": "c1", "name": "read", "arguments": "{\"p\":1}"},
            {"type": "function_call", "name": "", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c1", "output": {"ok": true}},
            {"type": "custom_tool_call", "call_id": "c2", "name": "shell", "input": "ls"},
            {"type": "custom_tool_call_output", "call_id": "c2", "output": "a.txt"},
            {"type": "additional_tools", "tools": [{"type": "custom", "name": "grep"}]},
        ],
        "tools": [
            {"type": "function", "name": "f", "parameters": {"type": "object"}},
            {"type": "custom", "name": "shell", "format": {"syntax": "bash"}},
            {"type": "web_search"},
        ],
        "max_output_tokens": 64,
        "reasoning": {"effort": "high"},
        "store": false,
        "include": ["reasoning.encrypted_content"],
        "client_metadata": {"a": 1},
        "prompt_cache_key": "k",
    });

    let openai_multi_turn = json!({
        "model": "gpt-4",
        "messages": [
            {"role": "system", "content": [{"type": "text", "text": "sys"}]},
            {"role": "developer", "content": "second system is dropped"},
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": null, "reasoning_content": "why",
             "encrypted_content": "enc",
             "tool_calls": [{"id": "call_a", "type": "function",
                             "function": {"name": "  ", "arguments": "{}"}},
                            {"id": "call_b", "type": "function",
                             "function": {"name": " read ", "arguments": "{bad}"}}]},
            {"role": "tool", "tool_call_id": "call_b", "content": [{"text": "a"}, {"text": "b"}]},
            {"role": "tool", "content": {"x": 1}},
        ],
        "tools": [{"type": "function", "function": {"name": "read", "parameters": {"type": "object"}}},
                  {"type": "web_search"}],
        "max_tokens": 10, "temperature": 0.1, "top_p": 0.9,
        "reasoning_effort": "low", "service_tier": "auto", "prompt_cache_key": "pk",
    });

    let out = json!({
        // direct pair: claude -> openai
        "claudeToOpenai": run("claude", "openai", json!("claude-3"), None, false, &[], claude_req),
        // pivot: gemini -> openai -> claude
        "geminiToClaude": run("gemini", "claude", json!("gemini-3-pro"), None, true, &[], gemini_req),
        // openai -> claude with strip[] and thinking
        "openaiToClaudeStripped": run("openai", "claude", json!("claude-3"), None, true, &["image"], openai_req.clone()),
        // same format: only the normalization steps run
        "openaiToOpenai": run("openai", "openai", json!("gpt-4"), None, false, &[], openai_req),
        // unknown pair: body passes through normalized
        "unknownPair": run("claude", "ollama", json!("m"), None, false, &[], json!({"messages": [{"role": "user", "content": "x"}]})),
        // the two Responses request pairs
        "responsesToOpenai": run("openai-responses", "openai", json!("gpt-5"), None, false, &[], responses_req),
        "openaiToResponses": run("openai", "openai-responses", json!("gpt-5"), None, false, &[], openai_multi_turn),
        // a Responses body already in Responses shape keeps its input[]
        "openaiToResponsesPassthrough": run("openai", "openai-responses", json!("gpt-5"), None, false, &[], json!({"input": "hi", "max_completion_tokens": 5, "max_tokens": 7})),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));

    // Silence "unused" for the response-side types the CLI imports for parity.
    let _ = StreamState::new("openai", NOW);
    let _ = std::any::type_name::<TranslatorStates>();
}
