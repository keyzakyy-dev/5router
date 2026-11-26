//! Emits the usage/token-refresh helper results for
//! `tests/compat/usage-models-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use usage_models_core::{
    build_refresh_body, classify_oauth_refresh_error, normalize_cloud_code_project_id,
    parse_kiro_quota_data, parse_reset_time, to_finite_number, RefreshConfig, RefreshProfile,
};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let value = |key: &str| case.get(key).filter(|v| !v.is_null());
            match case["kind"].as_str().unwrap_or("") {
                "reset" => json!({ "ok": parse_reset_time(case.get("value")) }),
                "finite" => json!({
                    "ok": to_finite_number(
                        case.get("value"),
                        case["fallback"].as_f64().unwrap_or(0.0),
                    ),
                }),
                "project" => json!({ "ok": normalize_cloud_code_project_id(case.get("value")) }),
                "classify" => json!({
                    "ok": classify_oauth_refresh_error(
                        case["text"].as_str().unwrap_or(""),
                        case["status"].as_i64().unwrap_or(0),
                    ),
                }),
                "body" => {
                    let format = value("profile")
                        .and_then(|p| p.get("bodyFormat"))
                        .and_then(Value::as_str);
                    let secret = value("profile").and_then(|p| p.get("includeClientSecret"));
                    // A function-valued `includeClientSecret` arrives as `null`
                    // through JSON; the source treats a function as the caller's
                    // decision, so `None` (include) is the faithful mapping.
                    let secret = secret.filter(|v| v.is_boolean());
                    let profile = RefreshProfile {
                        body_format: format,
                        include_client_secret: secret,
                        url: None,
                    };
                    let config = RefreshConfig::from_value(value("config"));
                    let (format, body) = build_refresh_body(&profile, &config, value("token"));
                    json!({ "ok": { "format": format, "body": body } })
                }
                "quota" => match parse_kiro_quota_data(case.get("data")) {
                    Some(quota) => json!({ "ok": quota }),
                    None => json!({ "throws": "TypeError" }),
                },
                _ => json!(null),
            }
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
