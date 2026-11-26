//! Emits `kiroCreateResponse.js` results for
//! `tests/compat/kiro-create-response-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use utils_core::kiro_create_response::{
    build_kiro_create_response_body, build_kiro_create_response_headers,
    build_kiro_create_response_url, CreateResponseCredentials, CreateResponseHeaderCredentials,
};

fn headers_to_json(headers: &[(&str, String)]) -> Value {
    Value::Array(
        headers
            .iter()
            .map(|(name, value)| json!([name, value]))
            .collect(),
    )
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case.get("kind").and_then(Value::as_str) {
            Some("url") => {
                let region = case.get("region").and_then(Value::as_str);
                json!({"url": build_kiro_create_response_url(region)})
            }
            Some("body") => {
                let credentials = case
                    .get("credentials")
                    .filter(|value| !value.is_null())
                    .map(|value| CreateResponseCredentials {
                        profile_arn: value
                            .get("providerSpecificData")
                            .and_then(|data| data.get("profileArn"))
                            .and_then(Value::as_str),
                    });
                json!({
                    "body": build_kiro_create_response_body(
                        &case["body"],
                        credentials.as_ref(),
                        &case["model"],
                    ),
                })
            }
            Some("headers") => {
                let credentials = case
                    .get("credentials")
                    .filter(|value| !value.is_null())
                    .map(|value| {
                        let specific = value.get("providerSpecificData");
                        CreateResponseHeaderCredentials {
                            access_token: value.get("accessToken").and_then(Value::as_str),
                            api_key: value.get("apiKey").and_then(Value::as_str),
                            auth_method: specific
                                .and_then(|data| data.get("authMethod"))
                                .and_then(Value::as_str),
                            profile_arn: specific
                                .and_then(|data| data.get("profileArn"))
                                .and_then(Value::as_str),
                        }
                    });
                let body = case.get("body").filter(|value| !value.is_null());
                json!({"headers": headers_to_json(&build_kiro_create_response_headers(
                    credentials.as_ref(),
                    body,
                ))})
            }
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
