//! Emits `claude-cloak-core` results as JSON for
//! `tests/compat/claude-cloak-crosscheck.mjs`.
//!
//! Random values are fixed here and pinned on the JS side to the same strings,
//! so `apply_cloaking` and `generate_fake_user_id` are compared byte-for-byte
//! rather than "looks random".

use claude_cloak_core::*;
use serde_json::{json, Value};

const BUILD_HASH: &str = "a1b";
const SESSION_UUID: &str = "11111111-2222-4333-8444-555555555555";
const DEVICE_HEX: &str = "deadbeef";

fn main() {
    // --- session id extraction --------------------------------------------
    let session_inputs: Vec<Option<&str>> = vec![
        None,
        Some(""),
        Some("claude:abc-123"),
        Some("  claude: abc  "),
        Some("plain"),
        Some(r#"{"session_id":"claude:s1"}"#),
        Some(r#"{"session_id":""}"#),
        Some(r#"{"session_id":5}"#),
        Some(r#"{"other":1}"#),
        Some("{bad json"),
        Some(r#"{"session_id":"claude:  "}"#),
        Some("CLAUDE:up"),
    ];
    let sessions: Vec<Value> = session_inputs
        .iter()
        .map(|u| json!(extract_claude_session_id_from_user_id(*u)))
        .collect();

    // --- derive uuid -------------------------------------------------------
    let uuids: Vec<String> = ["account:k1", "account:", "x"]
        .iter()
        .map(|s| derive_uuid(s))
        .collect();

    // --- fake user id ------------------------------------------------------
    let entropy = FakeUserIdEntropy {
        device_hex: DEVICE_HEX,
        account_uuid: "acct-uuid",
        session_uuid: SESSION_UUID,
    };
    let fake_ids = [
        generate_fake_user_id(Some("claude:s1"), Some("k1"), &entropy),
        generate_fake_user_id(None, Some("k1"), &entropy),
        generate_fake_user_id(Some("claude:"), Some("k1"), &entropy),
        generate_fake_user_id(Some("s2"), None, &entropy),
        generate_fake_user_id(None, None, &entropy),
        generate_fake_user_id(Some(""), None, &entropy),
    ];

    // --- cloak -------------------------------------------------------------
    let cloak_bodies: Vec<Value> = vec![
        json!({}),
        json!({ "tools": [] }),
        json!({ "tools": null }),
        json!({ "tools": "notarray" }),
        json!({ "tools": [{ "name": "read_file" }], "messages": [] }),
        json!({
            "tools": [{ "name": "a" }, { "name": "b", "description": "d" }],
            "messages": [
                { "role": "user", "content": "hi" },
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "t1", "name": "a", "input": {} },
                    { "type": "text", "text": "x" },
                ]},
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "t1", "content": [
                        { "type": "tool_reference", "tool_name": "a" },
                        { "type": "tool_reference", "tool_name": "zzz" },
                        { "type": "text", "text": "ok" },
                    ]},
                ]},
            ],
        }),
        // Built-in server tools keep their name; a forced tool_choice is renamed.
        json!({
            "tools": [{ "type": "web_search_20250305", "name": "web_search" }, { "name": "mine" }],
            "tool_choice": { "type": "tool", "name": "mine" },
        }),
        // tool_choice targeting a built-in is left alone.
        json!({ "tools": [{ "name": "mine" }], "tool_choice": { "type": "auto" } }),
        json!({ "tools": [{ "name": "mine" }], "tool_choice": { "type": "tool", "name": "other" } }),
        // Messages that are not arrays of blocks pass through.
        // `body.messages?.map(...)` throws when `messages` is a non-array object;
        // a string is truthy and also throws. Only arrays and absent values are
        // in the contract, so the corpus keeps those.
        json!({ "tools": [{ "name": "x" }], "messages": [{ "role": "assistant", "content": [{ "type": "tool_use" }] }] }),
    ];
    let cloak_results: Vec<Value> = cloak_bodies
        .iter()
        .map(|b| {
            let c = cloak_claude_tools(b.clone());
            json!({
                "body": c.body,
                "map": match c.tool_name_map {
                    Some(m) => Value::Array(m.into_iter().map(|(k, v)| json!([k, v])).collect()),
                    None => Value::Null,
                },
            })
        })
        .collect();

    // --- stripCloakSuffix --------------------------------------------------
    let strip_inputs = ["read_file_ide", "Bash_ide", "_ide", "plain", "Task", "Bash"];
    let stripped: Vec<Value> = strip_inputs
        .iter()
        .map(|n| json!(strip_cloak_suffix(n)))
        .collect();

    // --- decloak -----------------------------------------------------------
    let map: Vec<(String, String)> =
        vec![("a_ide".into(), "a".into()), ("b_ide".into(), "b".into())];
    let decloak_bodies: Vec<Value> = vec![
        json!({}),
        json!({ "content": "notarray" }),
        json!({ "content": [] }),
        json!({ "content": [
            { "type": "text", "text": "x" },
            { "type": "tool_use", "name": "a_ide" },
            { "type": "tool_use", "name": "unknown_ide" },
            { "type": "tool_use", "name": "Bash_ide" },
            { "type": "tool_use", "name": "Bash" },
            { "type": "tool_use" },
        ]}),
    ];
    let decloak_out: Vec<Value> = decloak_bodies
        .iter()
        .map(|b| {
            json!({
                "withMap": decloak_tool_names(b.clone(), Some(&map)),
                "noMap": decloak_tool_names(b.clone(), None),
            })
        })
        .collect();

    let chunks: Vec<Value> = vec![
        json!(null),
        json!("str"),
        json!({ "type": "message_start" }),
        json!({ "type": "content_block_start", "content_block": { "type": "text", "name": "x_ide" } }),
        json!({ "type": "content_block_start", "content_block": { "type": "tool_use", "name": "a_ide" } }),
        json!({ "type": "content_block_start", "content_block": { "type": "tool_use", "name": "zz_ide" } }),
        json!({ "type": "content_block_start", "content_block": { "type": "tool_use", "name": 5 } }),
        json!({ "type": "content_block_start" }),
    ];
    let chunk_out: Vec<Value> = chunks
        .iter()
        .map(|c| {
            json!({
                "withMap": decloak_stream_chunk(c.clone(), Some(&map)),
                "noMap": decloak_stream_chunk(c.clone(), None),
            })
        })
        .collect();

    // --- applyCloaking -----------------------------------------------------
    let cloaking_entropy = CloakingEntropy {
        build_hash: BUILD_HASH,
        session_uuid: SESSION_UUID,
    };
    let cloaking_cases: Vec<(Value, Option<&str>, Option<&str>)> = vec![
        (json!({}), None, None),
        (json!({}), Some("sk-other"), None),
        (
            json!({ "model": "m" }),
            Some("sk-ant-oat-xyz"),
            Some("claude:ses"),
        ),
        (
            json!({ "system": "existing" }),
            Some("sk-ant-oat-xyz"),
            None,
        ),
        (
            json!({ "system": [{ "type": "text", "text": "a" }] }),
            Some("sk-ant-oat-xyz"),
            None,
        ),
        (
            json!({ "system": [{ "type": "text", "text": "x-anthropic-billing-header: old" }] }),
            Some("sk-ant-oat-xyz"),
            None,
        ),
        (
            json!({ "system": [{ "type": "text", "text": "keep" }],
                 "metadata": { "user_id": "preset", "other": 1 } }),
            Some("sk-ant-oat-xyz"),
            None,
        ),
        (
            json!({ "metadata": { "user_id": "" } }),
            Some("sk-ant-oat-xyz"),
            Some("s"),
        ),
        (
            json!({ "system": 5, "metadata": null }),
            Some("sk-ant-oat-xyz"),
            None,
        ),
    ];
    let cloaking_out: Vec<Value> = cloaking_cases
        .iter()
        .map(|(body, key, sid)| {
            json!(apply_cloaking(
                body.clone(),
                *key,
                *sid,
                "2.1.322",
                &cloaking_entropy
            ))
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "sessionInputs": session_inputs,
            "sessions": sessions,
            "uuids": uuids,
            "fakeIds": fake_ids,
            "cloakBodies": cloak_bodies,
            "cloakResults": cloak_results,
            "stripInputs": strip_inputs,
            "stripped": stripped,
            "decloakBodies": decloak_bodies,
            "decloakOut": decloak_out,
            "chunks": chunks,
            "chunkOut": chunk_out,
            "cloakingCases": cloaking_cases
                .iter()
                .map(|(b, k, s)| json!({ "body": b, "key": k, "session": s }))
                .collect::<Vec<_>>(),
            "cloakingOut": cloaking_out,
        }))
        .expect("serialise")
    );
}
