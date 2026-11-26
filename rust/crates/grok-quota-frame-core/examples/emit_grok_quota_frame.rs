//! Emits `grok_quota_frame_core` results for
//! `tests/compat/grok-quota-frame-crosscheck.mjs`.

use std::io::Read;

use grok_quota_frame_core::{decode_grok_credits_frame, probe_frame_header};
use serde_json::{json, Value};

fn bytes_from(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let buffer = bytes_from(case["bufferHex"].as_str().unwrap_or(""));
            if case["kind"].as_str() == Some("header") {
                let offset = case["offset"].as_u64().unwrap_or(0) as usize;
                return match probe_frame_header(&buffer, offset) {
                    Some(header) => json!({
                        "flag": header.flag,
                        "payloadStart": header.payload_start,
                        "payloadLength": header.payload_length,
                    }),
                    None => json!(null),
                };
            }
            json!(decode_grok_credits_frame(&buffer))
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
