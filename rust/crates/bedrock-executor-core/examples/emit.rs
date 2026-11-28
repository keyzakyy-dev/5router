//! Crosscheck probe for `tests/compat/bedrock-crosscheck.mjs`.
//!
//! Reads the cases the script builds and prints one answer per case, so the
//! comparison stays in the script (where the oracle lives).

use std::io::Read;

use bedrock_executor_core::{build_headers, build_url, transform_request, WireFormat};
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("json");

    let out: Vec<Value> = cases
        .iter()
        .map(|case| {
            let wire = WireFormat::from_config(case.get("wire").and_then(Value::as_str));
            match case.get("kind").and_then(Value::as_str) {
                Some("url") => {
                    let region = case.get("region").and_then(Value::as_str).unwrap_or("");
                    let model = case.get("model").and_then(Value::as_str).unwrap_or("");
                    let stream = case.get("stream").and_then(Value::as_bool).unwrap_or(true);
                    match build_url(region, model, stream, wire) {
                        Ok(url) => json!({ "url": url }),
                        Err(message) => json!({ "url": { "err": message } }),
                    }
                }
                Some("body") => {
                    let body = case.get("body").cloned().unwrap_or(Value::Null);
                    json!({ "transformed": transform_request(&body, wire) })
                }
                Some("headers") => {
                    let stream = case.get("stream").and_then(Value::as_bool).unwrap_or(true);
                    let map: serde_json::Map<String, Value> = build_headers(stream)
                        .into_iter()
                        .map(|(k, v)| (k, Value::String(v)))
                        .collect();
                    json!({ "headers": map })
                }
                _ => Value::Null,
            }
        })
        .collect();

    println!("{}", Value::Array(out));
}
