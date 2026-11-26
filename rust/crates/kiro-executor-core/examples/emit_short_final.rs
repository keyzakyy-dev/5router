//! Emits `is_short_future_action` verdicts for
//! `tests/compat/kiro-executor-short-final-crosscheck.mjs`.
//!
//! Inputs arrive as a JSON array on stdin so the JS oracle owns the case list.

use std::io::Read;

use kiro_executor_core::repair::is_short_future_action;
use serde_json::json;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("inputs on stdin");
    let inputs: Vec<String> = serde_json::from_str(&input).expect("JSON array of strings");
    let verdicts: Vec<bool> = inputs
        .iter()
        .map(|text| is_short_future_action(text))
        .collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "verdicts": verdicts })).expect("json")
    );
}
