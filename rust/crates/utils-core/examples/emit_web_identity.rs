//! Emits `webIdentity.js` + `grokTlsClient.js` pure results for
//! `tests/compat/web-identity-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use utils_core::web_identity::{
    cookie_jar, decode_jwt_payload, has_web_identity_probe, is_cloudflare_challenge,
    GROK_TLS_USER_AGENT,
};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case["kind"].as_str().unwrap_or("") {
            "jar" => {
                let raw = case.get("raw").and_then(Value::as_str);
                let jar = cookie_jar(raw);
                let size = jar.len();
                let entries: Vec<Value> = jar.iter().map(|(k, v)| json!([k, v])).collect();
                json!({"entries": entries, "size": size})
            }
            "jwt" => {
                let token = case.get("token").and_then(Value::as_str);
                json!({"payload": decode_jwt_payload(token)})
            }
            "probe" => {
                let id = case["provider"].as_str().unwrap_or("");
                json!({"result": has_web_identity_probe(id)})
            }
            "cloudflare" => {
                let text = case["text"].as_str().unwrap_or("");
                json!({"result": is_cloudflare_challenge(text)})
            }
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({
            "userAgent": GROK_TLS_USER_AGENT,
            "results": results,
        }))
        .expect("json")
    );
}
