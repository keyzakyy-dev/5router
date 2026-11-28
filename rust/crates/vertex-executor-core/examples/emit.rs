//! Crosscheck probe for `tests/compat/vertex-crosscheck.mjs`.
//!
//! Reads credential shapes and prints `parse*` verdicts plus the `build_url`
//! answer for each case.

use std::io::Read;

use serde_json::{json, Value};
use vertex_executor_core::{
    build_headers, build_url, parse_adc, parse_service_account, UrlInput, VertexProvider,
};

fn opt<'a>(case: &'a Value, key: &str) -> Option<&'a str> {
    case.get(key).and_then(Value::as_str)
}

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("json");

    let out: Vec<Value> = cases
        .iter()
        .map(|case| match case.get("kind").and_then(Value::as_str) {
            Some("parse") => {
                let api_key = opt(case, "apiKey");
                json!({
                    "sa": parse_service_account(api_key).is_some(),
                    "adc": parse_adc(api_key).is_some(),
                })
            }
            Some("url") => {
                let input = UrlInput {
                    sa_project_id: opt(case, "saProjectId"),
                    adc_quota_project_id: opt(case, "adcQuotaProjectId"),
                    has_service_account: case
                        .get("hasServiceAccount")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    has_adc: case.get("hasAdc").and_then(Value::as_bool).unwrap_or(false),
                    has_access_token: case
                        .get("hasAccessToken")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    raw_key: opt(case, "rawKey"),
                    project_id: opt(case, "projectId"),
                    location: opt(case, "location"),
                    model_default_location: opt(case, "modelDefaultLocation"),
                };
                let provider = match opt(case, "provider") {
                    Some("vertex-partner") => VertexProvider::Partner,
                    _ => VertexProvider::Vertex,
                };
                let model = opt(case, "model").unwrap_or("m");
                let stream = case.get("stream").and_then(Value::as_bool).unwrap_or(true);
                match build_url(provider, model, stream, &input) {
                    Ok(url) => json!({ "url": url }),
                    Err(message) => json!({ "err": message }),
                }
            }
            Some("headers") => {
                let stream = case.get("stream").and_then(Value::as_bool).unwrap_or(true);
                let map: serde_json::Map<String, Value> =
                    build_headers(stream, opt(case, "accessToken"))
                        .into_iter()
                        .map(|(k, v)| (k, Value::String(v)))
                        .collect();
                json!({ "headers": map })
            }
            _ => Value::Null,
        })
        .collect();

    println!("{}", Value::Array(out));
}
