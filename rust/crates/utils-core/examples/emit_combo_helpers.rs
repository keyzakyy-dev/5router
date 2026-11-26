//! Emits `combo.js` pure-helper results for
//! `tests/compat/combo-helpers-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use utils_core::combo_helpers::{get_combo_models_from_data, is_zero_content_response};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "comboModels" => {
                let model = case["model"].as_str().unwrap_or("");
                json!({
                    "result": get_combo_models_from_data(model, case.get("combos")),
                })
            }
            "zeroContent" => json!({
                "result": is_zero_content_response(&case["data"]),
            }),
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
