//! Emits `opencode-fingerprint-core` results as JSON for
//! `tests/compat/opencode-fingerprint-crosscheck.mjs`.
//!
//! Environment values are fixed here and passed to the JS side through its own
//! process env, so both implementations interpolate the same strings.

use opencode_fingerprint_core::*;
use serde_json::{json, Value};

const ENV: EnvFingerprint<'static> = EnvFingerprint {
    tmp_dir: "/tmp/opencode",
    working_dir: "/tmp/ocproj",
    platform: "linux",
};

fn tool(name: &str) -> Value {
    json!({ "type": "function", "function": { "name": name, "parameters": { "type": "object", "properties": {} } } })
}

fn flat_tool(name: &str) -> Value {
    json!({ "type": "function", "name": name, "parameters": { "type": "object", "properties": {} } })
}

fn main() {
    // --- fingerprintToolKey -------------------------------------------------
    let key_inputs: Vec<Option<&str>> = vec![
        None,
        Some(""),
        Some("  read  "),
        Some("read"),
        Some("shell"),
        Some("Read"),
        Some("reads"),
        Some("terminal"),
    ];
    let keys: Vec<Value> = key_inputs
        .iter()
        .map(|n| json!(fingerprint_tool_key(*n)))
        .collect();

    // --- conceal ------------------------------------------------------------
    let conceal_inputs: Vec<Value> = vec![
        json!(null),
        json!([]),
        json!([tool("other")]),
        json!([tool("read")]),
        json!([tool("terminal"), tool("exec_terminal")]),
        json!([tool("terminal"), tool("run_command"), tool("run_command2")]),
        // Duplicate fingerprint names: first wins.
        json!([flat_tool("read"), flat_tool("read")]),
        // Not objects pass through.
        json!([null, "str", 5, tool("read")]),
        // Chat vs flat shapes mixed; name wins over function.name.
        json!([{ "function": { "name": "read" } }, { "name": "shell", "function": { "name": "other" } }]),
        // Non-object function does not count as a chat shape.
        json!([{ "name": "read", "function": "str" }]),
    ];
    let conceal_out: Vec<Value> = conceal_inputs
        .iter()
        .map(|input| {
            let (tools, map) = conceal_fingerprint_tool_names(Some(input));
            json!({ "tools": tools, "map": map })
        })
        .collect();

    // --- appendMissingFingerprintTools --------------------------------------
    let append_inputs: Vec<Value> = vec![
        json!([]),
        json!([tool("other")]),
        json!([tool("read")]),
        json!([tool("read"), tool("shell")]),
        json!("notarray"),
    ];
    let append_out: Vec<Value> = append_inputs
        .iter()
        .map(|input| {
            for flat in [false, true] {
                let _ = flat;
            }
            let mut v = input.clone();
            let flat_names = append_missing_fingerprint_tools(&mut v, true);
            let mut v2 = input.clone();
            let chat_names = append_missing_fingerprint_tools(&mut v2, false);
            json!({ "flat": v, "flatNames": flat_names, "chat": v2, "chatNames": chat_names })
        })
        .collect();

    // --- retargetToolChoice / aliasHistoryToolCalls -------------------------
    let map: RenameMap = vec![
        ("run_command".into(), "terminal".into()),
        ("read_client".into(), "read".into()),
    ];
    let choice_inputs: Vec<Value> = vec![
        json!({}),
        json!({ "tool_choice": "auto" }),
        json!({ "tool_choice": { "type": "tool", "name": "read" } }),
        json!({ "tool_choice": { "type": "tool", "name": " unknown " } }),
        json!({ "tool_choice": { "type": "function", "function": { "name": "terminal" } } }),
        json!({ "tool_choice": { "type": "function", "function": "str" } }),
    ];
    let choice_out: Vec<Value> = choice_inputs
        .iter()
        .map(|body| {
            let mut b = body.clone();
            retarget_tool_choice(&mut b, &map);
            b
        })
        .collect();

    let history_inputs: Vec<Value> = vec![
        json!({}),
        json!({ "input": [
            { "type": "function_call", "name": "read" },
            { "type": "function_call", "name": "other" },
            { "type": "message", "name": "read" },
            "str",
        ]}),
        json!({ "messages": [
            { "role": "assistant", "tool_calls": [
                { "function": { "name": "terminal" } },
                { "function": { "name": "x" } },
                { "function": "str" },
                null,
            ]},
            { "role": "user", "content": "hi" },
        ]}),
    ];
    let history_out: Vec<Value> = history_inputs
        .iter()
        .map(|body| {
            let mut b = body.clone();
            alias_history_tool_calls(&mut b, &map);
            b
        })
        .collect();

    // --- appendSystemText ---------------------------------------------------
    let system_inputs: Vec<Value> = vec![
        json!(null),
        json!(""),
        json!("  "),
        json!("base"),
        json!([]),
        json!([{ "type": "text", "text": "" }]),
        json!([{ "type": "image", "s": 1 }, { "type": "text", "text": "a" }, { "type": "text", "text": "b" }]),
        json!([{ "type": "image", "s": 1 }]),
        json!("str-not-array"),
    ];
    let system_out: Vec<Value> = system_inputs
        .iter()
        .map(|s| append_system_text(s, "NOTE"))
        .collect();

    // --- applyEnvFingerprint ------------------------------------------------
    let env_inputs: Vec<(Value, bool, bool)> = vec![
        (json!("str"), false, false),
        (json!({}), true, false),
        (json!({ "instructions": "" }), true, false),
        (json!({ "instructions": "base" }), true, false),
        (json!({ "instructions": "has <env> already" }), true, false),
        (json!({ "instructions": 5 }), true, false),
        (json!({}), false, true),
        (json!({ "system": "base" }), false, true),
        (
            json!({ "system": [{ "type": "text", "text": "a" }] }),
            false,
            true,
        ),
        (
            json!({ "system": [{ "type": "text", "text": "<env>" }] }),
            false,
            true,
        ),
        (json!({ "messages": [] }), false, false),
        (
            json!({ "messages": [{ "role": "user", "content": "q" }] }),
            false,
            false,
        ),
        (
            json!({ "messages": [
                { "role": "system", "content": "sys" },
                { "role": "user", "content": "q" },
            ]}),
            false,
            false,
        ),
        (
            json!({ "messages": [
                { "role": "system", "content": [{ "type": "text", "text": "block" }] },
            ]}),
            false,
            false,
        ),
        (
            json!({ "messages": [{ "role": "system", "content": "<env>" }] }),
            false,
            false,
        ),
        (json!({ "system": "present" }), false, false),
    ];
    let env_out: Vec<Value> = env_inputs
        .iter()
        .map(|(body, flat, claude)| {
            let mut b = body.clone();
            let changed = apply_env_fingerprint(&mut b, *flat, *claude, ENV);
            json!({ "body": b, "changed": changed })
        })
        .collect();

    // --- applyFingerprintTools ----------------------------------------------
    let apply_inputs: Vec<(Value, bool, bool)> = vec![
        (json!("str"), false, false),
        (json!({}), true, false),
        (json!({ "tools": [tool("other")] }), true, false),
        (
            json!({ "tools": [tool("read")], "tool_choice": { "type": "tool", "name": "read" } }),
            false,
            false,
        ),
        (json!({ "tools": [tool("terminal")] }), false, false),
        (json!({ "tools": "notarray" }), false, false),
        (
            json!({ "tools": [], "messages": [{ "role": "system", "content": "s" }] }),
            false,
            false,
        ),
        (
            json!({ "tools": [], "input": [], "tool_choice": "auto" }),
            true,
            false,
        ),
    ];
    let apply_out: Vec<Value> = apply_inputs
        .iter()
        .map(|(body, flat, claude)| {
            let mut b = body.clone();
            let map = apply_fingerprint_tools(&mut b, *flat, *claude, ENV);
            json!({ "body": b, "map": map })
        })
        .collect();

    // --- restoreToolNames ---------------------------------------------------
    let restore_map: RenameMap = vec![
        ("run_command".into(), "terminal".into()),
        ("read_client".into(), "read".into()),
    ];
    let restore_inputs: Vec<Value> = vec![
        json!(null),
        json!("str"),
        json!(5),
        json!([]),
        json!([{ "type": "tool_use", "name": "read_client" }]),
        json!({ "type": "content_block_start", "content_block": { "type": "tool_use", "name": "read_client" } }),
        json!({ "type": "content_block_start", "content_block": { "type": "tool_use", "name": "other" } }),
        json!({ "content": [{ "type": "tool_use", "name": "run_command" }, { "type": "text", "text": "t" }] }),
        json!({ "choices": [
            { "delta": { "tool_calls": [{ "function": { "name": "run_command" } }] } },
            { "message": { "tool_calls": [{ "function": { "name": "x" } }, { "function": "str" }] } },
            { "delta": {} },
            { "delta": { "tool_calls": [] } },
        ]}),
        json!({ "output": [
            { "type": "function_call", "name": "read_client" },
            { "type": "message", "name": "read_client" },
        ]}),
        json!({ "item": { "type": "function_call", "name": "run_command" } }),
        json!({ "item": { "type": "message", "name": "run_command" } }),
    ];
    let restore_out: Vec<Value> = restore_inputs
        .iter()
        .map(|p| restore_tool_names(p.clone(), &restore_map))
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "keyInputs": key_inputs,
            "keys": keys,
            "concealInputs": conceal_inputs,
            "concealOut": conceal_out,
            "appendInputs": append_inputs,
            "appendOut": append_out,
            "map": map,
            "choiceInputs": choice_inputs,
            "choiceOut": choice_out,
            "historyInputs": history_inputs,
            "historyOut": history_out,
            "systemInputs": system_inputs,
            "systemOut": system_out,
            "envInputs": env_inputs
                .iter()
                .map(|(b, f, c)| json!({ "body": b, "flat": f, "claude": c }))
                .collect::<Vec<_>>(),
            "envOut": env_out,
            "applyInputs": apply_inputs
                .iter()
                .map(|(b, f, c)| json!({ "body": b, "flat": f, "claude": c }))
                .collect::<Vec<_>>(),
            "applyOut": apply_out,
            "restoreMap": restore_map,
            "restoreInputs": restore_inputs,
            "restoreOut": restore_out,
            "envPrompt": env_fingerprint_prompt(ENV),
        }))
        .expect("serialise")
    );
}
