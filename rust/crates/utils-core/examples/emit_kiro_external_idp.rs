//! Emits `kiro_external_idp` results for
//! `tests/compat/kiro-external-idp-crosscheck.mjs`.

use std::io::Read;

use serde_json::{json, Value};
use utils_core::kiro_external_idp::{
    build_external_idp_refresh_params, decode_external_idp_jwt_payload, normalize_scope,
    resolve_expires_at, validate_microsoft_token_endpoint,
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
            "endpoint" => match validate_microsoft_token_endpoint(case.get("endpoint")) {
                Ok(url) => json!({ "ok": url }),
                Err(error) => json!({ "err": error.message(), "type": "Error" }),
            },
            "scope" => json!({ "ok": normalize_scope(case.get("scopes")) }),
            "jwt" => json!({ "ok": decode_external_idp_jwt_payload(case.get("jwt")) }),
            // Pinned clock: the harness sets `Date.now` to this value.
            "expires" => json!({ "ok": resolve_expires_at(case.get("input"), 1_785_000_000_000) }),
            "params" => {
                match build_external_idp_refresh_params(case.get("refreshToken"), case.get("psd")) {
                    Ok(built) => json!({ "ok": {
                        "tokenEndpoint": built.token_endpoint,
                        "body": built.body,
                        "providerSpecificData": built.provider_specific_data,
                    }}),
                    Err(error) => json!({
                        "err": error.message(),
                        "type": if error.is_type_error() { "TypeError" } else { "Error" },
                    }),
                }
            }
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
