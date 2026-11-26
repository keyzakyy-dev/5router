//! Emits `emptyFailover.js` results for
//! `tests/compat/empty-failover-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use sse_framing_core::empty_failover::{
    delta_has_client_content, inspect_sse_line, is_no_retry_finish, scan_sse_buffer, ScanState,
};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case.get("kind").and_then(Value::as_str) {
            Some("delta") => json!({"result": delta_has_client_content(case.get("delta"))}),
            Some("line") => {
                let info = inspect_sse_line(case["line"].as_str().unwrap_or(""));
                json!({"content": info.content, "finishReason": info.finish_reason})
            }
            Some("scan") => {
                let mut state = ScanState::default();
                if let Some(initial) = case.get("state") {
                    state.saw_content = initial["sawContent"].as_bool().unwrap_or(false);
                    state.finish_reason = initial.get("finishReason").cloned();
                }
                let scanned = scan_sse_buffer(case["text"].as_str().unwrap_or(""), state);
                json!({
                    "sawContent": scanned.saw_content,
                    "finishReason": scanned.finish_reason,
                    "pending": scanned.pending,
                })
            }
            Some("noRetry") => json!({"result": is_no_retry_finish(case.get("finishReason"))}),
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
