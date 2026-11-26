//! Emits the `runtimeConfig.js` remainder for
//! `tests/compat/runtime-config-crosscheck.mjs`.

use std::io::Read;

use config_core::defaults::{
    resolve_keep_alive_timeouts, resolve_retry_entry, HTTP_STATUS, RETRY_CONFIG_DELAY_MS,
};
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let mut retries = Vec::new();
    let mut keepalive = Vec::new();
    for case in &cases {
        match case.get("kind").and_then(Value::as_str) {
            Some("retry") => {
                let entry = case.get("entry").filter(|value| !value.is_null());
                retries.push(json!({
                    "input": entry,
                    "result": resolve_retry_entry(entry),
                }));
            }
            Some("keepalive") => {
                let raw = case.get("env").and_then(Value::as_str);
                let timeouts = resolve_keep_alive_timeouts(raw);
                keepalive.push(json!({
                    "input": raw,
                    // Emitted as a float so a value past `2^53` renders the way
                    // `JSON.stringify` renders the JS number (`1e+21`).
                    "keepAliveTimeout": timeouts.keep_alive_timeout as f64,
                    "keepAliveMaxTimeout": timeouts.keep_alive_max_timeout as f64,
                }));
            }
            _ => {}
        }
    }

    let http_status: Vec<Value> = HTTP_STATUS
        .iter()
        .map(|(name, value)| json!([name, value]))
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "httpStatus": http_status,
            "retryConfigDelayMs": RETRY_CONFIG_DELAY_MS,
            "retries": retries,
            "keepalive": keepalive,
        }))
        .expect("json")
    );
}
