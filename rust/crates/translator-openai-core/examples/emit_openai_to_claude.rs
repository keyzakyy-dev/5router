//! Emits `openaiToClaudeResponse` results for
//! `tests/compat/translator-openai-to-claude-crosscheck.mjs`.

use serde_json::{json, Value};
use translator_openai_core::openai_to_claude::{openai_to_claude_response, ClaudeStreamState};

const NOW: i64 = 1_700_000_000_000;

fn run(chunks: &[Value]) -> Value {
    let mut state = ClaudeStreamState::new();
    let steps: Vec<Value> = chunks
        .iter()
        .map(|chunk| {
            openai_to_claude_response(chunk, &mut state, NOW)
                .map(Value::Array)
                .unwrap_or(Value::Null)
        })
        .collect();
    json!({ "steps": steps })
}

fn main() {
    // Plain text turn with a reasoning preamble, then usage + finish.
    let plain: Vec<Value> = vec![
        json!({"id": "chatcmpl-abc12345", "model": "glm-4", "choices": [{"delta": {}}]}),
        json!({"choices": [{"delta": {"reasoning_content": "think"}}]}),
        json!({"choices": [{"delta": {"content": "he"}}]}),
        json!({"choices": [{"delta": {"content": [{"type": "text", "text": "yo"}]}}]}),
        json!({"choices": [{"finish_reason": "stop", "delta": {}}],
            "usage": {"prompt_tokens": 12, "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 2, "cache_creation_tokens": 3}}}),
    ];

    // Tool calls: buffering, sanitized args, repeated ids, non-contiguous indexes.
    let tools: Vec<Value> = vec![
        json!({"id": "chatcmpl-tool0001", "model": "m", "choices": [{"delta": {}}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_a", "function": {"name": "proxy_Read",
                "arguments": "{\"limit\":\"9999\",\"offset\":\"-4\"}"}}]}}]}),
        // arg fragment, no id, same index
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "function": {"arguments": ""}}]}}]}),
        // second tool, different index, and a name-less opener
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 2, "id": "call_b", "function": {"name": "Grep", "arguments": "{\"q\":1}"}}]}}]}),
        // repeated id for an already-open index: no second block
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "call_a", "function": {"name": "Read", "arguments": "xx"}}]}}]}),
        json!({"choices": [{"finish_reason": "tool_calls", "delta": {}}]}),
    ];

    // Read arg sanitization edges: bad JSON, non-pdf pages, numeric-string offset.
    let sanitize: Vec<Value> = vec![
        json!({"id": "chatcmpl-sanitize1", "choices": [{"delta": {}}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 0, "id": "c1", "function": {"name": "Read", "arguments": "{not json"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 1, "id": "c2", "function": {"name": "Read",
                "arguments": "{\"file_path\":\"a.PDF\",\"pages\":\"1-2\"}"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 2, "id": "c3", "function": {"name": "Read",
                "arguments": "{\"file_path\":\"a.txt\",\"pages\":\"1\"}"}}]}}]}),
        json!({"choices": [{"delta": {"tool_calls": [
            {"index": 3, "id": "c4", "function": {"name": "proxy_Grep",
                "arguments": "{\"offset\":\"-3\",\"limit\":\"0\"}"}}]}}]}),
        json!({"choices": [{"finish_reason": "length", "delta": {}}]}),
    ];

    // Identity edges: short id + extend_fields, unknown finish, null chunks.
    let ids: Vec<Value> = vec![
        json!({"id": "chat", "extend_fields": {"requestId": "req-0001"},
            "choices": [{"delta": {"content": "a"}}]}),
        json!(null),
        json!({"choices": []}),
        json!({"choices": [null]}),
        json!({"choices": [{"finish_reason": "content_filter", "delta": {}}]}),
    ];

    // Mistral-style thinking inside content, and reasoning_details lanes.
    let reasoning: Vec<Value> = vec![
        json!({"id": "chatcmpl-reason01", "model": "", "choices": [{"delta": {}}]}),
        json!({"choices": [{"delta": {"content": [{"type": "thinking", "thinking": "hm"}]}}]}),
        json!({"choices": [{"delta": {"reasoning_details": [{"text": "a"}, "b", {"content": "c"}]}}]}),
        json!({"choices": [{"delta": {"reasoning": "z"}, "finish_reason": "tool_calls"}]}),
    ];

    let out = json!({
        "claudeResponsePlain": run(&plain),
        "claudeResponseTools": run(&tools),
        "claudeResponseSanitize": run(&sanitize),
        "claudeResponseIds": run(&ids),
        "claudeResponseReasoning": run(&reasoning),
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
