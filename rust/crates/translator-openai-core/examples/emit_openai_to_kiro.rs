//! Emits `openaiToKiroRequest` results for
//! `tests/compat/translator-openai-to-kiro-crosscheck.mjs`.
//!
//! The stores, clock and UUID are pinned so both sides see the same values. The
//! `new Date().toISOString()` timestamp is compared too, which pins the
//! date-rendering helper against Node's own formatter.

use serde_json::{json, Value};
use translator_openai_core::openai_to_kiro::{openai_to_kiro_request, KiroRequestState};
use utils_core::kiro_session_replay::KiroSessionStore;
use utils_core::session_manager::SessionStore;

const NOW: i64 = 1_700_000_000_000;
const UUID: &str = "00000000-1111-4222-8333-444444444444";

struct Run {
    body: Option<Value>,
    upstream: Value,
    tool_name_map: Option<Vec<Value>>,
}

fn run(
    model: &Value,
    body: &Value,
    auth_method: Option<&str>,
    profile_arn: Option<&str>,
    replay: &mut KiroSessionStore,
    sessions: &mut SessionStore,
) -> Run {
    let mut state = KiroRequestState {
        connection_id: Some("conn-1"),
        raw_headers: None,
        client_session_id: None,
        auth_method,
        profile_arn,
        now_ms: NOW,
        uuid: UUID,
        replay_store: replay,
        sessions,
    };
    let out = openai_to_kiro_request(model, body, &mut state);
    Run {
        body: out.body,
        upstream: out.upstream_model,
        tool_name_map: out
            .tool_name_map
            .map(|pairs| pairs.into_iter().map(|(k, v)| json!([k, v])).collect()),
    }
}

fn with_session(body: Value) -> Value {
    let mut body = body;
    if let Some(map) = body.as_object_mut() {
        map.insert("session_id".into(), json!("sess-xyz"));
    }
    body
}

fn main() {
    let cases: Vec<(&str, Value, Option<&str>, Option<&str>)> = vec![
        // A full request: system, user, assistant tool call, tool reply, tools
        // with a name that needs sanitizing.
        (
            "claude-sonnet-4.5-thinking-agentic",
            json!({
                "messages": [
                    {"role": "system", "content": "be brief"},
                    {"role": "user", "content": "go"},
                    {"role": "assistant", "content": null, "tool_calls": [
                        {"id": "c1", "type": "function", "function": {"name": "mcp__a__b", "arguments": "{\"x\":1}"}},
                    ]},
                    {"role": "tool", "tool_call_id": "c1", "content": "result"},
                    {"role": "user", "content": "next"},
                ],
                "tools": [{"type": "function", "function": {"name": "mcp__a__b", "parameters": {"type": "object"}}}],
                "temperature": 0.4,
                "top_p": 0.9,
            }),
            Some("builder-id"),
            None,
        ),
        // A GPT model with native effort: the thinking prefix must NOT be
        // injected, and the effort lands in additionalModelRequestFields.
        (
            "gpt-5.6",
            json!({
                "messages": [{"role": "user", "content": "q"}],
                "reasoning_effort": "high",
            }),
            Some("google"),
            None,
        ),
        // Account-bound auth with a resolved ARN: that ARN is used verbatim.
        (
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("api_key"),
            Some("arn:aws:codewhisperer:us-east-1:1:profile/XYZ"),
        ),
        // Account-bound auth with NO resolved ARN: an empty string, never the
        // shared default.
        (
            "claude-opus-4.7",
            json!({"messages": [{"role": "user", "content": "q"}]}),
            Some("idc"),
            None,
        ),
        // Images in both spellings, a remote URL that becomes text, and a
        // tool_result block carried inside a user turn.
        (
            "claude-sonnet-4.5",
            json!({
                "messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": "see"},
                        {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
                        {"type": "image_url", "image_url": {"url": "https://x/y.png"}},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "QQ=="}},
                        {"type": "tool_result", "tool_use_id": "t9", "is_error": true, "content": [{"text": "bad"}]},
                    ]},
                ],
            }),
            None,
            None,
        ),
        // Consecutive user turns merge; the trailing user turn becomes
        // currentMessage; an assistant-only body gets a minimal current turn.
        (
            "claude-sonnet-4.5",
            json!({"messages": [
                {"role": "user", "content": "a"},
                {"role": "user", "content": "b"},
                {"role": "assistant", "content": "reply"},
                {"role": "user", "content": "c"},
            ]}),
            None,
            None,
        ),
        (
            "claude-sonnet-4.5",
            json!({"messages": [{"role": "assistant", "content": "only"}]}),
            None,
            None,
        ),
        // Empty / missing shape.
        ("claude-sonnet-4.5", json!({}), None, None),
    ];

    // One store for the whole run, like a long-lived process: the replay hit
    // only happens on a repeated `conversationId`.
    let mut replay = KiroSessionStore::new();
    let mut sessions = SessionStore::new();
    let out: Vec<Value> = cases
        .iter()
        .map(|(model, body, auth, arn)| {
            let result = run(
                &json!(model),
                &with_session(body.clone()),
                *auth,
                *arn,
                &mut replay,
                &mut sessions,
            );
            json!({
                "body": result.body,
                "upstream": result.upstream,
                "toolNameMap": result.tool_name_map,
            })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "kiroRequest": out })).expect("serialisable")
    );
}
