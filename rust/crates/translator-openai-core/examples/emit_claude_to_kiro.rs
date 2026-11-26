//! Emits `claudeToKiroRequest` results for
//! `tests/compat/translator-claude-to-kiro-crosscheck.mjs`.
//!
//! Stores, clock and UUID are pinned so both sides see the same values.

use serde_json::{json, Value};
use translator_openai_core::claude_to_kiro::claude_to_kiro_request;
use translator_openai_core::openai_to_kiro::KiroRequestState;
use utils_core::kiro_session_replay::KiroSessionStore;
use utils_core::session_manager::SessionStore;

const NOW: i64 = 1_700_000_000_000;
const UUID: &str = "00000000-1111-4222-8333-444444444444";

fn main() {
    let cases: Vec<(&str, Value, Option<&str>, Option<&str>)> = vec![
        // Full request: system blocks, user, assistant tool_use, tool_result,
        // tools needing sanitising, max_tokens/temperature/top_p.
        (
            "claude-sonnet-4.5-thinking-agentic",
            json!({
                "system": [{"type": "text", "text": "be brief"}, {"text": "and quiet"}],
                "messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": "go"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QQ=="}},
                    ]},
                    {"role": "assistant", "content": [
                        {"type": "text", "text": "call"},
                        {"type": "tool_use", "id": "tu1", "name": "mcp.a/b", "input": {"x": 1}},
                    ]},
                    {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "tu1", "content": [{"text": "ok"}]},
                        {"type": "text", "text": "then"},
                    ]},
                ],
                "tools": [{"name": "mcp.a/b", "input_schema": {"type": "object"}}],
                "max_tokens": 512,
                "temperature": 0.4,
                "top_p": 0.9,
            }),
            Some("builder-id"),
            None,
        ),
        // GPT model, native effort — no thinking prefix.
        (
            "gpt-5.6",
            json!({"messages": [{"role": "user", "content": "q"}], "reasoning_effort": "high"}),
            Some("google"),
            None,
        ),
        // Account-bound auth with a resolved ARN.
        (
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("api_key"),
            Some("arn:aws:codewhisperer:us-east-1:1:profile/XYZ"),
        ),
        // Account-bound auth with no ARN.
        (
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("idc"),
            None,
        ),
        // Tool-result fallbacks: image-only, and unrepresentable content.
        (
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": [
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QQ=="}},
                    ]},
                ]},
            ]}),
            None,
            None,
        ),
        (
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "weird"}]},
                ]},
            ]}),
            None,
            None,
        ),
        // Two text blocks in one assistant turn — concatenated with no separator.
        (
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": [
                    {"type": "text", "text": "ab"},
                    {"type": "text", "text": "cd"},
                ]},
                {"role": "user", "content": "next"},
            ]}),
            None,
            None,
        ),
        // Consecutive user turns merge; trailing user turn becomes current.
        (
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "user", "content": "  a  "},
                {"role": "user", "content": " b "},
                {"role": "assistant", "content": "r"},
                {"role": "user", "content": "c"},
            ]}),
            None,
            None,
        ),
        // max_tokens present-but-zero, and assistant-only body.
        (
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "assistant", "content": "only"}], "max_tokens": 0}),
            None,
            None,
        ),
        // Empty / missing shape.
        ("claude-sonnet-4.5", json!({}), None, None),
        // `system` as a bare string and as a mixed array.
        (
            "claude-sonnet-4.5",
            json!({"system": "plain", "messages": [{"role": "user", "content": "q"}]}),
            None,
            None,
        ),
    ];

    let mut replay = KiroSessionStore::new();
    let mut sessions = SessionStore::new();
    let out: Vec<Value> = cases
        .iter()
        .map(|(model, body, auth, arn)| {
            let mut body = body.clone();
            if let Some(map) = body.as_object_mut() {
                map.insert("session_id".into(), json!("sess-xyz"));
            }
            let mut state = KiroRequestState {
                connection_id: Some("conn-1"),
                raw_headers: None,
                client_session_id: None,
                auth_method: *auth,
                profile_arn: *arn,
                now_ms: NOW,
                uuid: UUID,
                replay_store: &mut replay,
                sessions: &mut sessions,
            };
            let result = claude_to_kiro_request(&json!(model), &body, &mut state);
            json!({
                "body": result.body,
                "upstream": result.upstream_model,
                "toolNameMap": result
                    .tool_name_map
                    .map(|pairs| pairs.into_iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>()),
            })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "claudeRequest": out })).expect("serialisable")
    );
}
