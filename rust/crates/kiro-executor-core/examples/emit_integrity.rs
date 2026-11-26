//! Emits integrity verdicts for
//! `tests/compat/kiro-executor-integrity-crosscheck.mjs`.
//!
//! Each case is `{output, diagnostics}` — the shape `readIntegrityAttempt`
//! assembles after reading a stream — plus optional retry-attempt state.

use std::io::Read;

use kiro_executor_core::integrity::{
    classify_attempt, failure_code, read_attempt_verdict, retry_failure_sse, AttemptOutput,
    AttemptVerdict, ReadOutcome, SafeDiagnostics,
};
use serde_json::{json, Value};

fn verdict_json(verdict: &AttemptVerdict) -> Value {
    json!({
        "kind": verdict.kind.as_str(),
        "repairable": verdict.kind.is_repairable(),
        "instruction": verdict.kind.repair_instruction_kind(),
        "code": failure_code(verdict),
        "message": verdict.message,
    })
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let out = &case["output"];
            let output = AttemptOutput {
                content: out["content"].as_str().unwrap_or("").to_string(),
                reasoning: out["reasoning"].as_str().unwrap_or("").to_string(),
                has_tool_calls: out["hasToolCalls"].as_bool().unwrap_or(false),
                has_error: out["hasError"].as_bool().unwrap_or(false),
                error_message: out["errorMessage"].as_str().map(str::to_string),
            };
            let diagnostics = SafeDiagnostics::from_reported("initial", Some(&case["diagnostics"]));
            // `readOutcome` mirrors the read loop: an overflow bypasses
            // classification entirely.
            let read = match case.get("readBufferExceededBytes").and_then(Value::as_u64) {
                Some(max_bytes) => ReadOutcome::BufferExceeded { max_bytes },
                None => ReadOutcome::Read,
            };
            let verdict = read_attempt_verdict(&output, diagnostics, read);
            let mut value = json!({
                "kind": verdict.kind.as_str(),
                "repairable": verdict.kind.is_repairable(),
                "instruction": verdict.kind.repair_instruction_kind(),
                "code": failure_code(&verdict),
                "message": verdict.message,
            });
            // The retry frame needs a second attempt; build one when supplied.
            if let Some(second) = case.get("secondAttempt") {
                let second_out = AttemptOutput {
                    content: second["content"].as_str().unwrap_or("").to_string(),
                    reasoning: second["reasoning"].as_str().unwrap_or("").to_string(),
                    has_tool_calls: second["hasToolCalls"].as_bool().unwrap_or(false),
                    has_error: second["hasError"].as_bool().unwrap_or(false),
                    error_message: second["errorMessage"].as_str().map(str::to_string),
                };
                let second_diag =
                    SafeDiagnostics::from_reported("retry", Some(&second["diagnostics"]));
                let second_verdict = classify_attempt(&second_out, second_diag);
                value["second"] = verdict_json(&second_verdict);
                value["retryFrame"] = Value::String(retry_failure_sse(&verdict, &second_verdict));
            }
            value
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "verdicts": results })).expect("json")
    );
}
