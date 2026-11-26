//! Emits `injectReasoningContent` results for
//! `tests/compat/reasoning-inject-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use utils_core::reasoning_content_injector::{inject_reasoning_content, provider_rule};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let provider = case.get("provider").and_then(Value::as_str);
            let model = case.get("model").and_then(Value::as_str);
            let body = &case["body"];
            let rule = case.get("reasoningInject").filter(|v| !v.is_null());
            json!({
                "body": inject_reasoning_content(provider, model, body, rule),
                "rule": provider_rule(rule).map(|scope| scope.as_str()),
            })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
