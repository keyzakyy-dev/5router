//! Emits `/v1/messages/count_tokens` estimates for
//! `tests/compat/count-tokens-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");
    let results: Vec<Value> = cases
        .iter()
        .map(|body| json!(server::routes::v1::estimate_anthropic_input_tokens(body)))
        .collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
