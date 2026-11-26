//! Emits `webLoginConfig.js` results for
//! `tests/compat/web-login-config-crosscheck.mjs`.

use std::collections::BTreeMap;
use std::io::Read;

use config_core::web_login_config::{
    config_to_json, get_web_login_config, is_source_ready, list_web_login_providers,
    validate_cookie_positive_number, validate_token_deepseek,
};
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let table: Vec<Value> = list_web_login_providers()
        .into_iter()
        .map(|provider| {
            let config = get_web_login_config(provider).expect("listed provider resolves");
            json!([provider, config_to_json(config)])
        })
        .collect();

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let kind = case["kind"].as_str().unwrap_or("");
            match kind {
                "config" => {
                    let id = case["provider"].as_str().unwrap_or("");
                    match get_web_login_config(id) {
                        Some(config) => json!({"present": true, "config": config_to_json(config)}),
                        None => json!({"present": false}),
                    }
                }
                "validators" => json!({
                    "deepseek": validate_token_deepseek(case["value"].as_str().unwrap_or("")),
                    "uc": validate_cookie_positive_number(case["value"].as_str().unwrap_or("")),
                }),
                "ready" => {
                    let provider = case["provider"].as_str().unwrap_or("");
                    let cookies: BTreeMap<String, String> = case
                        .get("cookies")
                        .and_then(Value::as_object)
                        .map(|map| {
                            map.iter()
                                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    let local: BTreeMap<String, String> = case
                        .get("localStorage")
                        .and_then(Value::as_object)
                        .map(|map| {
                            map.iter()
                                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    match get_web_login_config(provider) {
                        Some(config) => {
                            json!({"result": is_source_ready(config, &cookies, &local)})
                        }
                        None => json!({"result": null}),
                    }
                }
                _ => json!(null),
            }
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({"table": table, "results": results})).expect("json")
    );
}
