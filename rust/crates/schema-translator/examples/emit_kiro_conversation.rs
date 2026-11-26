//! Emits `kiroConversation` results for
//! `tests/compat/kiro-conversation-crosscheck.mjs`.

use schema_translator::concerns::kiro_conversation::*;
use serde_json::{json, Value};

fn main() {
    // --- normalizeKiroToolSpecs -------------------------------------------
    let tool_inputs: Vec<Value> = vec![
        // Both shapes, a duplicate source name, an empty name, a non-object.
        json!([
            {"type": "function", "function": {"name": "read file", "description": "d1",
                "parameters": {"type": "object", "additionalProperties": false,
                    "properties": {"p": {"type": "string", "additionalProperties": true},
                        "q": {"type": "number"}},
                    "required": ["p", "missing", "p"]}}},
            {"name": "claude_tool", "description": "", "input_schema": {"type": "object",
                "properties": {"x": {}}, "required": []}},
            {"function": {"name": "read file", "description": "dup"}},
            {"function": {"name": "   "}},
            {"name": "name!", "parameters": {"type": "object", "properties": {}}},
            {"name": "name?", "parameters": {"type": "object", "properties": {}}},
            {"name": "no-schema"},
            5,
            {"function": {"name": "no-desc"}},
            {"name": "__x__", "parameters": {}},
            {"name": "has desc", "description": "explicit"},
        ]),
        json!([]),
        json!("not an array"),
        Value::Null,
    ];
    let normalized_specs: Vec<Value> = tool_inputs
        .iter()
        .map(|tools| {
            let out = normalize_kiro_tool_specs(Some(tools));
            json!({
                "specs": out.specs,
                "nameMap": out.name_map.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
            })
        })
        .collect();

    // --- canonicalizeKiroConversation -------------------------------------
    // Each case mixes history/current shapes so the merge, the pairing repair
    // and the fallback all run.
    let cases: Vec<Value> = vec![
        // The happy path: one tool pair, then a plain exchange.
        json!({
            "history": [],
            "currentMessage": {"userInputMessage": {"content": "go", "modelId": "m1"}},
            "modelId": "m1",
            "toolSpecs": [{"toolSpecification": {"name": "read", "description": "d",
                "inputSchema": {"json": {"type": "object"}}}}],
            "nameMap": [],
        }),
        // No history, tool result only: placeholder text.
        json!({
            "currentMessage": {"userInputMessage": {
                "content": "  ",
                "userInputMessageContext": {"toolResults": [{"toolUseId": "t1", "content": "x"}]}}},
            "modelId": "m1",
            "toolSpecs": [{"toolSpecification": {"name": "read"}}],
        }),
        // A conversation that already has pairs, plus a missing result and an
        // orphan result — the repair path.
        json!({
            "history": [
                {"userInputMessage": {"content": "q1", "modelId": "m1"}},
                {"assistantResponseMessage": {"content": "a1", "toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": {"p": 1}},
                    {"toolUseId": "t2", "name": "write", "input": "{\"q\":2}"},
                ]}},
                {"userInputMessage": {"content": "", "userInputMessageContext": {"toolResults": [
                    {"toolUseId": "t1", "content": [{"text": "a"}, {"text": "b"}]},
                    {"toolUseId": "zzz", "content": "orphan"},
                ]}}},
            ],
            "currentMessage": {"userInputMessage": {"content": "next"}},
            "modelId": "m1",
            "toolSpecs": [{"toolSpecification": {"name": "read"}},
                          {"toolSpecification": {"name": "write"}}],
            "nameMap": [["readSrc", "read"]],
        }),
        // Adjacent same-role turns merge; a leading assistant turn gets a
        // "continue" opener; an empty history still yields one user turn.
        json!({
            "history": [
                {"assistantResponseMessage": {"content": "early"}},
                {"userInputMessage": {"content": "u1"}},
                {"userInputMessage": {"content": "u2", "userInputMessageContext": {"tools": [{"t": 1}]}}},
                {"assistantResponseMessage": {"content": "a1"}},
                {"assistantResponseMessage": {"content": "a2"}},
            ],
            "currentMessage": {"userInputMessage": {"content": "done"}},
            "modelId": "m1",
        }),
        json!({"history": [], "modelId": "m1"}),
        // Tool calls whose input is invalid (array), whose name is not in the
        // specs, and whose ids collide — every repair counter fires.
        json!({
            "history": [
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "same id!", "name": "read", "input": [1]},
                    {"toolUseId": "same id!", "name": "nope", "input": {}},
                    {"toolUseId": "", "name": "read", "input": null},
                    {"toolUseId": "---", "name": "read", "input": "not json"},
                ]}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "same id!", "status": "error", "content": "e"},
                    {"toolUseId": "same id!", "content": "ok"},
                ]}}},
            ],
            "currentMessage": {"userInputMessage": {"content": "c"}},
            "toolSpecs": [{"toolSpecification": {"name": "read"}}],
        }),
        // A trailing assistant turn with tool calls but no follow-up user turn:
        // the fallback flattens everything into text.
        json!({
            "history": [
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"toolUses": [
                    {"toolUseId": "t1", "name": "read", "input": {}},
                ]}},
            ],
            "currentMessage": {"userInputMessage": {"content": ""}},
            "toolSpecs": [{"toolSpecification": {"name": "read"}}],
        }),
        // Leading tool results on turn 0 (orphan:0) and a non-object history.
        json!({
            "history": [
                {"userInputMessage": {"content": "q", "userInputMessageContext": {
                    "toolResults": [{"toolUseId": "lead", "content": "L"}]}}},
                {"assistantResponseMessage": {"content": "a"}},
            ],
            "currentMessage": {"userInputMessage": {"content": "c"}},
            "toolSpecs": [],
        }),
        json!({"history": "nope", "currentMessage": {"userInputMessage": {"content": "c"}}}),
        // A turn with BOTH keys is dropped (`isUser === isAssistant`), and a
        // tool result content that is an object (not an array).
        json!({
            "history": [
                {"userInputMessage": {"content": "a"}, "assistantResponseMessage": {"content": "b"}},
                {"userInputMessage": {"content": "q"}},
                {"assistantResponseMessage": {"content": "a1"}},
                {"userInputMessage": {"userInputMessageContext": {"toolResults": [
                    {"toolUseId": "x", "content": {"obj": 1}},
                ]}}},
            ],
            "currentMessage": {"userInputMessage": {"content": "c"}},
        }),
    ];

    let canonical: Vec<Value> = cases
        .iter()
        .map(|case| {
            let tool_specs: Vec<Value> = case
                .get("toolSpecs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let name_map: Vec<(String, String)> = case
                .get("nameMap")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .map(|entry| {
                            (
                                entry[0].as_str().unwrap_or_default().to_string(),
                                entry[1].as_str().unwrap_or_default().to_string(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let model_id = case.get("modelId").cloned().unwrap_or(Value::Null);
            let out = canonicalize_kiro_conversation(
                case.get("history"),
                case.get("currentMessage"),
                &model_id,
                &tool_specs,
                &name_map,
            );
            json!({
                "history": out.history,
                "currentMessage": out.current_message,
                "repairs": out.repairs.to_json(),
                "valid": out.valid,
                "errors": out.errors,
            })
        })
        .collect();

    // --- validateKiroConversation, over the canonical outputs ---------------
    let validated: Vec<Value> = canonical
        .iter()
        .enumerate()
        .map(|(index, result)| {
            let tool_specs = cases[index]
                .get("toolSpecs")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            validate_kiro_conversation(
                result.get("history"),
                result.get("currentMessage"),
                &tool_specs,
            )
        })
        .collect();

    let out = json!({
        "normalizedSpecs": normalized_specs,
        "canonical": canonical,
        "validated": validated,
        "emptyContent": [
            kiro_empty_user_content(true),
            kiro_empty_user_content(false),
        ],
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
