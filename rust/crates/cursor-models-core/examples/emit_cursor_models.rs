//! Emits the Cursor/CommandCode pure parser results for
//! `tests/compat/cursor-models-crosscheck.mjs`.

use std::io::Read;

use cursor_models_core::{
    cache_key, cursor_models_url, merge_cursor_model_flags, parse_command_code_models,
    parse_cursor_available_models, parse_cursor_usable_models, resolve_auto_model_selection,
};
use serde_json::{json, Value};

fn bytes_from(value: &Value) -> Vec<u8> {
    value
        .as_str()
        .map(|hex| {
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "usable" => {
                let payload = bytes_from(&case["payloadHex"]);
                json!({"models": parse_cursor_usable_models(&payload)})
            }
            "available" => {
                let payload = bytes_from(&case["payloadHex"]);
                json!({"models": parse_cursor_available_models(&payload)})
            }
            "merge" => {
                let payload = bytes_from(&case["payloadHex"]);
                json!({
                    "models": merge_cursor_model_flags(case.get("models"), &payload),
                })
            }
            "auto" => json!({
                "result": resolve_auto_model_selection(case.get("models")),
            }),
            "commandcode" => json!({
                "models": parse_command_code_models(&case["data"]),
            }),
            "cache" => json!({"key": cache_key(case.get("credentials"))}),
            "url" => json!({"url": cursor_models_url()}),
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "url": cursor_models_core::COMMANDCODE_MODELS_URL,
            "results": results,
        }))
        .expect("json")
    );
}
