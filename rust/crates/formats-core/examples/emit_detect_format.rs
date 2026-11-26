//! Emits `detectFormat` results for `tests/compat/detect-format-crosscheck.mjs`.

use std::io::Read;

use formats_core::detect_format;
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("bodies on stdin");
    let bodies: Vec<Value> = serde_json::from_str(&input).expect("JSON array");
    let results: Vec<&str> = bodies.iter().map(detect_format).collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
