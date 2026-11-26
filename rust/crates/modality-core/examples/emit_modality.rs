//! Emits `stripUnsupportedModalities` results for
//! `tests/compat/modality-crosscheck.mjs`.
//!
//! Cases arrive on stdin as `{name, body, format, caps}`; the mutated body and
//! the boolean are both reported, so mutation parity is checked too.

use std::io::Read;

use modality_core::strip_unsupported_modalities;
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let mut body = case["body"].clone();
            let format = case["format"].as_str().unwrap_or("");
            let caps = case.get("caps").filter(|v| !v.is_null());
            let stripped = strip_unsupported_modalities(&mut body, format, caps);
            json!({ "stripped": stripped, "body": body })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
