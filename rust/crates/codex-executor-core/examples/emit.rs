//! Emits `codex.js` request-shaping results for
//! `tests/compat/codex-executor-crosscheck.mjs`.

use std::io::Read;

use codex_executor_core::{
    extract_sse_error_message, find_nested_message, is_responses_lite_model,
    normalize_reasoning_effort, normalize_responses_input, peek_sse_transient, transform_request,
    TransformContext,
};
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "transform" => {
                let ctx = TransformContext {
                    session_id: case
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    compact: case
                        .get("compact")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    auto_codex_web_search: case
                        .get("autoWebSearch")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                let model = case["model"].as_str().unwrap_or("");
                json!(transform_request(model, &case["body"], &ctx))
            }
            "normalizeInput" => json!(normalize_responses_input(case.get("input"))),
            "responsesLite" => json!(is_responses_lite_model(
                case["model"].as_str().unwrap_or("")
            )),
            "effort" => json!(normalize_reasoning_effort(
                case["model"].as_str().unwrap_or(""),
                case["value"].as_str().unwrap_or("")
            )),
            "peek" => json!(
                match peek_sse_transient(case["text"].as_str().unwrap_or("")) {
                    codex_executor_core::PeekVerdict::Pending => "pending",
                    codex_executor_core::PeekVerdict::Retry(hit) => {
                        return json!({"verdict": "retry", "hit": hit});
                    }
                    codex_executor_core::PeekVerdict::AccountFallback(hit) => {
                        return json!({"verdict": "accountFallback", "hit": hit});
                    }
                    codex_executor_core::PeekVerdict::UserOutput => "userOutput",
                }
            ),
            "nestedMessage" => json!(find_nested_message(&case["json"])),
            "sseMessage" => json!(extract_sse_error_message(
                case["text"].as_str().unwrap_or(""),
                case.get("fallback").and_then(Value::as_str)
            )),
            _ => Value::Null,
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
