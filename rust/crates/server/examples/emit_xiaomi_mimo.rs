//! Emits Xiaomi MiMo crypto + shaping results for
//! `tests/compat/xiaomi-mimo-crosscheck.mjs`.
//!
//! Cases are `{ op, ...args }`; results carry only the JSON-comparable parts
//! (a private key never leaves the process — the round trip is proven inside
//! one case: seal in Node, decrypt here).

use std::io::Read;

use base64::Engine;
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");
    let results: Vec<Value> = cases
        .iter()
        .map(|case| {
            let op = case.get("op").and_then(Value::as_str).unwrap_or("");
            match op {
                // The JS side seals a payload and hands us its private key
                // (the production API takes the DER as an argument too).
                "decrypt" => {
                    let priv_b64 = case
                        .get("privateKeyDer")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let priv_der = base64::engine::general_purpose::STANDARD
                        .decode(priv_b64)
                        .unwrap_or_default();
                    let sealed = case
                        .get("sealedWithOurPublicKey")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match server::routes::xiaomi_mimo::decrypt_callback(&priv_der, sealed) {
                        Ok(v) => json!({ "ok": v }),
                        Err(e) => json!({ "error": e }),
                    }
                }
                "authorize-url" => {
                    let pk = case.get("pk").and_then(Value::as_str).unwrap_or("");
                    let redirect = case.get("redirectUri").and_then(Value::as_str).unwrap_or("");
                    let kn = case.get("keyName").and_then(Value::as_str).unwrap_or("");
                    json!({ "url": server::routes::xiaomi_mimo::build_authorize_url(pk, redirect, kn) })
                }
                "key-name" => json!({ "keyName": server::routes::xiaomi_mimo::get_key_name() }),
                "sign" => {
                    let nonce = case.get("nonce").and_then(Value::as_str).unwrap_or("");
                    let sec = case.get("ssecurity").and_then(Value::as_str).unwrap_or("");
                    json!({ "sign": server::routes::xiaomi_mimo::signature_client_sign(nonce, sec) })
                }
                "account-route" => {
                    let creds = case.get("credentials").cloned().unwrap_or(json!({}));
                    let model = case.get("model").and_then(Value::as_str).unwrap_or("");
                    json!({
                        "isAccountRoute": server::routes::xiaomi_mimo::is_account_route(model, &creds),
                        "url": server::routes::xiaomi_mimo::account_route_url(
                            creds.get("providerSpecificData"),
                        ),
                    })
                }
                "transform" => {
                    let mut body = case.get("body").cloned().unwrap_or(json!({}));
                    server::routes::xiaomi_mimo::transform_account_request(&mut body);
                    json!({ "body": body })
                }
                "usage" => {
                    let account = case.get("account").cloned().unwrap_or(json!({}));
                    let key = case.get("key").and_then(Value::as_str);
                    json!({ "usage": server::routes::xiaomi_mimo::get_usage(&account, key) })
                }
                "reset-at" => {
                    let account = case.get("account").cloned().unwrap_or(json!({}));
                    json!({ "resetAt": server::routes::xiaomi_mimo::reset_at_of(&account) })
                }
                "session-cookie" => {
                    // Round trip inside this process: encode → decode. The
                    // case's createdAt is used as "now" so the TTL never bites.
                    let jar: Vec<[String; 4]> = case
                        .get("jar")
                        .and_then(Value::as_array)
                        .map(|entries| {
                            entries
                                .iter()
                                .map(|e| {
                                    let a = e.as_array().cloned().unwrap_or_default();
                                    [
                                        a.first().and_then(Value::as_str).unwrap_or("").into(),
                                        a.get(1).and_then(Value::as_str).unwrap_or("").into(),
                                        a.get(2).and_then(Value::as_str).unwrap_or("").into(),
                                        a.get(3).and_then(Value::as_str).unwrap_or("/").into(),
                                    ]
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let created = case.get("createdAt").and_then(Value::as_u64).unwrap_or(1000);
                    let enc = server::routes::xiaomi_mimo::encode_session_cookie(
                        case.get("state").and_then(Value::as_str).unwrap_or("s"),
                        case.get("region").and_then(Value::as_str).unwrap_or("cn"),
                        created,
                        case.get("proxyUrl").and_then(Value::as_str).unwrap_or(""),
                        &jar,
                    );
                    match server::routes::xiaomi_mimo::decode_session_cookie(&enc, created) {
                        Some(dec) => json!({
                            "encodedPrefix": enc.split('.').next().unwrap_or(""),
                            "decoded": {
                                "state": dec.state_id,
                                "region": dec.region,
                                "proxyUrl": dec.proxy_url,
                                "jar": dec.jar.iter().map(|c| json!([c[0], c[1], c[2], c[3]])).collect::<Vec<_>>(),
                            },
                            "identity": server::routes::xiaomi_mimo::read_session_identity(&dec.jar),
                        }),
                        None => json!({ "decoded": null }),
                    }
                }
                _ => json!({ "error": format!("unknown op {op}") }),
            }
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
