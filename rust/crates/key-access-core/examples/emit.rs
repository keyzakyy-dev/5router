//! Emits key-access-core results for `tests/compat/key-access-crosscheck.mjs`.
//! Every row carries its input next to the output, so the crosscheck feeds the
//! same input to the live JS module.
//!
//!   cargo run -q -p key-access-core --example emit

use key_access_core::*;
use serde_json::{json, Map, Value};

fn access_json(a: &KeyAccess) -> Value {
    let mut m = Map::new();
    m.insert("restricted".into(), Value::Bool(a.restricted));
    m.insert(
        "allow".into(),
        Value::Array(a.allow.iter().map(|s| Value::String(s.clone())).collect()),
    );
    Value::Object(m)
}

fn main() {
    let mut out = Map::new();

    out.insert(
        "constants".into(),
        json!({
            "maxEntries": KEY_ACCESS_MAX_ENTRIES,
            "maxEntryLength": KEY_ACCESS_MAX_ENTRY_LENGTH,
            "unrestricted": access_json(&key_access_unrestricted()),
            "providerAsModelKinds": KEY_ACCESS_PROVIDER_AS_MODEL_KINDS,
            "comboOwner": KEY_ACCESS_COMBO_OWNER,
            "casingDeviation": casing_deviation(),
        }),
    );

    let messages = ["openai/model-a", "", "tavily", "a\"b"];
    out.insert(
        "deniedMessage".into(),
        Value::Array(
            messages
                .iter()
                .map(|m| json!({ "requested": m, "out": key_access_denied_message(m) }))
                .collect(),
        ),
    );

    // --- normalizeAllowList -------------------------------------------------
    let lists = [
        json!([" a ", "A", "", 3, "b"]),
        json!([]),
        json!(null),
        json!("not a list"),
        json!(["Main", "main", "cx/gpt-5"]),
        json!(["  ", "\t", "\n"]),
        json!([null, true, 0, ["nested"], {"a": 1}]),
        json!(["\u{feff}x\u{feff}", "\u{85}y\u{85}", "\u{a0}z\u{3000}"]),
        json!(["İstanbul", "istanbul", "I", "i"]),
        json!(["ΑΣ", "ας", "ΣΣ", "σς"]),
        json!(["\u{a7dd}", "\u{277}"]),
        json!(["ΑΣΑ", "ασα"]),
        json!([
            "\u{a7dd}\u{277}",
            "\u{a7e2}\u{27c}",
            "\u{ab6c}\u{ab4b}",
            "\u{ab6d}\u{ab4c}"
        ]),
        json!(["\u{1df40}\u{1df41}", "\u{1df7f}\u{1df80}"]),
        json!(["ΑΣ", "ας"]),
        json!(["ΣΣ", "σς"]),
        json!(["ΑΣΑ", "ασα"]),
        json!(["İ", "i̇"]),
        json!(["İstanbul", "istanbul", "I", "i"]),
        json!(["\u{feff}x\u{feff}"]),
        json!(["\u{85}y\u{85}"]),
        json!(["\u{a0}z\u{3000}"]),
    ];
    let rows: Vec<Value> = lists
        .iter()
        .map(|l| json!({ "list": l, "out": normalize_allow_list(l) }))
        .collect();
    out.insert("normalizeAllowList".into(), Value::Array(rows));

    // --- keyAccessFromColumns ----------------------------------------------
    let columns: Vec<(Value, Value)> = vec![
        (json!(0), json!("[\"x\"]")),
        (json!(null), json!(null)),
        (json!(1), json!("not json")),
        (json!(1), json!("{\"a\":1}")),
        (json!(1), json!("[\" a \", \"A\", \"\", 3, \"b\"]")),
        (json!(true), json!("[]")),
        (json!(false), json!("[\"x\"]")),
        (json!("1"), json!("[\"x\"]")),
        (json!(2), json!("[\"x\"]")),
        (json!(1.0), json!("[\"x\"]")),
        (json!(1), json!("")),
        (json!(1), json!("null")),
        (json!(1), json!("[\"A\",\"a\"]")),
        (json!(1), json!("\"string\"")),
    ];
    let rows: Vec<Value> = columns
        .iter()
        .map(|(restricted, allow)| {
            json!({
                "restrictedCol": restricted,
                "allowCol": allow,
                "out": access_json(&key_access_from_columns(restricted, allow)),
            })
        })
        .collect();
    out.insert("keyAccessFromColumns".into(), Value::Array(rows));

    // --- keyAccessToColumns -------------------------------------------------
    let accesses = [
        Value::Null,
        json!({ "restricted": false, "allow": [] }),
        json!({ "restricted": true, "allow": ["x", "X"] }),
        json!({ "restricted": false, "allow": ["x"] }),
        json!({ "restricted": true, "allow": [] }),
        json!({ "restricted": true, "allow": [" a ", "", 3] }),
        json!({ "restricted": true, "allow": ["\u{8}", "\u{c}", "\u{7f}", "\u{85}", "\u{2028}"] }),
        json!({ "restricted": true, "allow": ["quote\"back\\slash"] }),
    ];
    let rows: Vec<Value> = accesses
        .iter()
        .map(|a| {
            let parsed = if a.is_null() {
                None
            } else {
                Some(KeyAccess {
                    restricted: a["restricted"].as_bool().unwrap_or(false),
                    allow: a["allow"]
                        .as_array()
                        .map(|v| {
                            v.iter()
                                .filter_map(|x| x.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                })
            };
            let (r, s) = key_access_to_columns(parsed.as_ref());
            json!({
                "access": a,
                "out": { "accessRestricted": r, "accessAllow": s },
            })
        })
        .collect();
    out.insert("keyAccessToColumns".into(), Value::Array(rows));

    // --- validateKeyAccessInput --------------------------------------------
    let too_many: Vec<Value> = (0..=KEY_ACCESS_MAX_ENTRIES)
        .map(|i| json!(format!("m{i}")))
        .collect();
    let inputs = vec![
        json!({ "restricted": true, "allow": [" Main ", "main", "cx/gpt-5"] }),
        json!({ "restricted": false }),
        json!({ "restricted": false, "allow": [] }),
        json!({ "restricted": true, "allow": [] }),
        Value::Null,
        json!([]),
        json!("x"),
        json!(5),
        json!({ "restricted": "yes", "allow": [] }),
        json!({ "restricted": true, "allow": "Main" }),
        json!({ "restricted": true, "allow": [1] }),
        json!({ "restricted": true, "allow": [], "mode": "deny" }),
        json!({ "restricted": true, "mode": "deny" }),
        json!({ "allow": [] }),
        json!({ "restricted": true, "allow": ["x".repeat(300)] }),
        json!({ "restricted": true, "allow": ["x".repeat(256)] }),
        json!({ "restricted": true, "allow": ["\u{feff}".repeat(256) + "a"] }),
        json!({ "restricted": true, "allow": Value::Array(too_many) }),
        json!({ "restricted": true, "allow": ["😀".repeat(128)] }),
        json!({ "restricted": true, "allow": ["😀".repeat(129)] }),
        json!({ "allow": [], "restricted": true }),
        json!({ "restricted": true, "allow": [null] }),
        json!({ "restricted": true, "allow": ["", "  "] }),
    ];
    let rows: Vec<Value> = inputs
        .iter()
        .map(|input| {
            let v = validate_key_access_input(input);
            let out = match &v {
                KeyAccessValidation::Ok(a) => json!({ "ok": true, "value": access_json(a) }),
                KeyAccessValidation::Err(e) => json!({ "ok": false, "error": e }),
            };
            json!({ "input": input, "out": out })
        })
        .collect();
    out.insert("validateKeyAccessInput".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
