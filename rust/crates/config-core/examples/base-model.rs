//! Bulk harness for `tests/compat/base-model-crosscheck.mjs`.
//!
//! Reads a JSON array of model ids on stdin and prints a JSON array of their
//! `base_model` results, in order.
//!
//!   echo '["vendor/gpt-5.6-sol"]' | cargo run -q -p config-core --example base-model

use config_core::capabilities::base_model;
use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("stdin must be readable");
    let ids: Vec<String> =
        serde_json::from_str(&input).expect("stdin must be a JSON array of strings");
    let out: Vec<&str> = ids.iter().map(|id| base_model(id)).collect();
    println!("{}", serde_json::to_string(&out).expect("serialise"));
}
