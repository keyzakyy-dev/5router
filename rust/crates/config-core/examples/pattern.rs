//! Bulk harness for `tests/compat/pattern-selection-crosscheck.mjs`.
//!
//! Reads a JSON array of model ids on stdin and prints a JSON array where each
//! entry is the **pattern string** the resolver's ordered loop would pick, or
//! `null`. Lets the crosscheck sweep every real model id without duplicating the
//! pattern table.
//!
//!   echo '["vendor/gpt-4o"]' | cargo run -q -p config-core --example pattern

use config_core::capabilities::{base_model, pattern_for_model};
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("stdin must be readable");
    let ids: Vec<String> =
        serde_json::from_str(&input).expect("stdin must be a JSON array of strings");
    let out: Vec<Option<&str>> = ids
        .iter()
        .map(|id| pattern_for_model(id, base_model(id)).map(|(pattern, _)| pattern))
        .collect();
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
