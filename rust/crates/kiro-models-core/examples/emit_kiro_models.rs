//! Emits the Kiro model-catalog helper results for
//! `tests/compat/kiro-models-crosscheck.mjs`.

use std::io::Read;

use kiro_models_core::{
    build_kiro_fingerprint_headers, build_variants, cache_key, catalog_url, expand_catalog,
    format_display_name, region_from_profile_arn, strip_synthetic_suffixes, KiroCredentials,
};
use serde_json::{json, Value};

fn headers_to_json(headers: &[(&str, String)]) -> Value {
    let mut map = serde_json::Map::new();
    for (name, value) in headers {
        map.insert((*name).to_string(), json!(value));
    }
    Value::Object(map)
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
            "strip" => json!(strip_synthetic_suffixes(
                case["value"].as_str().unwrap_or("")
            )),
            "region" => json!(region_from_profile_arn(Some(&case["value"]))),
            "variants" => json!(build_variants(
                case["upstream"].as_str().unwrap_or(""),
                case.get("display").and_then(Value::as_str),
            )),
            "display" => json!(format_display_name(
                case.get("name"),
                case.get("id"),
                case.get("rate"),
            )),
            "cache" => json!(cache_key(&KiroCredentials::from_value(
                &case["credentials"]
            ))),
            "fingerprint" => json!({
                "headers": headers_to_json(&build_kiro_fingerprint_headers(
                    &KiroCredentials::from_value(&case["credentials"]),
                    case["invocationId"].as_str().unwrap_or("uuid-fixed"),
                )),
            }),
            "url" => json!(catalog_url(Some(&case["arn"]))),
            "expand" => json!(expand_catalog(&case["raw"])),
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
