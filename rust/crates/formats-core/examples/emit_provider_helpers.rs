//! Emits `provider.js` helper results for
//! `tests/compat/provider-helpers-crosscheck.mjs`.

use std::io::Read;

use formats_core::provider_helpers::{
    has_thinking_config, is_last_message_from_user, normalize_thinking_config,
    resolve_openai_compatible_api_type,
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
        .map(|case| match case.get("kind").and_then(Value::as_str) {
            Some("apiType") => json!({
                "result": resolve_openai_compatible_api_type(
                    case.get("provider"),
                    case.get("credentials"),
                ),
            }),
            Some("lastFromUser") => json!({
                "result": is_last_message_from_user(&case["body"]),
            }),
            Some("hasThinking") => json!({
                "result": has_thinking_config(&case["body"]),
            }),
            Some("normalize") => {
                let mut body = case["body"].clone();
                normalize_thinking_config(&mut body);
                json!({ "body": body })
            }
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
