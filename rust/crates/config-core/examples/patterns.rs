//! Bulk harness for `tests/compat/patterns-crosscheck.mjs`.
//!
//! Reads a JSON array of `[pattern, model]` pairs on stdin and prints a JSON
//! array of booleans, one per pair, in order. Exists so the crosscheck can drive
//! the **real** capability patterns and a case-folding sweep without copying the
//! tables into Rust (the live JS module stays the only source of that data).
//!
//!   echo '[["*a*","xay"]]' | cargo run -q -p config-core --example patterns

use config_core::match_pattern;
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("stdin must be readable");
    let pairs: Vec<(String, String)> =
        serde_json::from_str(&input).expect("stdin must be a JSON array of [pattern, model] pairs");
    let out: Vec<bool> = pairs
        .into_iter()
        .map(|(pattern, model)| match_pattern(&pattern, &model))
        .collect();
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
