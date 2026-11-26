//! Bulk harness for `tests/compat/vision-crosscheck.mjs`.
//!
//! Reads a JSON array of model-id strings on stdin and prints a JSON array of
//! booleans, one per entry, in order. Lets the crosscheck sweep every real model
//! id and a generated vocabulary without duplicating any list in Rust.
//!
//!   echo '["qwen3-vl-plus"]' | cargo run -q -p config-core --example vision

use config_core::looks_like_vision_model;
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("stdin must be readable");
    let ids: Vec<String> =
        serde_json::from_str(&input).expect("stdin must be a JSON array of strings");
    let out: Vec<bool> = ids
        .iter()
        .map(|id| looks_like_vision_model(Some(id)))
        .collect();
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
