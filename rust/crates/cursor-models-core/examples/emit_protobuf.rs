//! Emits Cursor protobuf request frames for
//! `tests/compat/cursor-protobuf-crosscheck.mjs`.
//!
//! Ids and the metadata timestamp are injected so the bytes are comparable.

use cursor_models_core::protobuf_encode::{
    encode_request, generate_cursor_body, generate_tool_result_body, ChatMessage, MetadataEnv,
    ToolResult,
};
use serde_json::{json, Value};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn messages(case: &Value) -> Vec<ChatMessage> {
    case.get("messages")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|m| ChatMessage {
                    role: m
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("user")
                        .to_string(),
                    content: m
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    tool_results: m
                        .get("tool_results")
                        .and_then(Value::as_array)
                        .map(|results| {
                            results
                                .iter()
                                .map(|r| ToolResult {
                                    tool_name: r
                                        .get("tool_name")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string(),
                                    raw_args: r
                                        .get("raw_args")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                    result_content: r
                                        .get("result_content")
                                        .and_then(Value::as_str)
                                        .map(str::to_string),
                                    tool_call_id: r
                                        .get("tool_call_id")
                                        .and_then(Value::as_str)
                                        .unwrap_or("")
                                        .to_string(),
                                    tool_index: r
                                        .get("tool_index")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(1),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    has_tool_calls: m
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|c| !c.is_empty()),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "body" => {
                let meta = MetadataEnv {
                    platform: "linux".into(),
                    arch: "x64".into(),
                    version: "v20.0.0".into(),
                    cwd: "/tmp".into(),
                    timestamp: "2026-01-01T00:00:00.000Z".into(),
                };
                let mut n = 0u32;
                let mut uuid = move || {
                    n += 1;
                    format!("00000000-0000-4000-8000-{n:012}")
                };
                let tools = case
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let body = generate_cursor_body(
                    &messages(case),
                    case["model"].as_str().unwrap_or("gpt-5"),
                    &tools,
                    case.get("reasoningEffort").and_then(Value::as_str),
                    case.get("forceAgentMode")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    &meta,
                    &mut uuid,
                );
                json!(hex(&body))
            }
            "request" => {
                let meta = MetadataEnv {
                    platform: "linux".into(),
                    arch: "x64".into(),
                    version: "v20.0.0".into(),
                    cwd: "/tmp".into(),
                    timestamp: "2026-01-01T00:00:00.000Z".into(),
                };
                let mut n = 0u32;
                let mut uuid = move || {
                    n += 1;
                    format!("00000000-0000-4000-8000-{n:012}")
                };
                let payload = encode_request(
                    &messages(case),
                    case["model"].as_str().unwrap_or("gpt-5"),
                    &[],
                    None,
                    false,
                    &meta,
                    &mut uuid,
                );
                json!(hex(&payload))
            }
            "toolResult" => {
                let tr = &case["toolResult"];
                let tool_result = ToolResult {
                    tool_name: tr
                        .get("tool_name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    raw_args: tr
                        .get("raw_args")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    result_content: tr
                        .get("result_content")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    tool_call_id: tr
                        .get("tool_call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    tool_index: 1,
                };
                json!(hex(&generate_tool_result_body(&tool_result)))
            }
            _ => Value::Null,
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
