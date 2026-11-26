//! JSON harness for `tests/compat/formats-crosscheck.mjs`.
//!
//!   cargo run -q -p formats-core --example emit
//!   cargo run -q -p formats-core --example emit -- detect <pathname> [<body_json>]
//!
//! With no arguments it prints the table and the fixed detection case list. The
//! `detect` subcommand answers one case so the crosscheck can probe pathnames
//! its own list does not carry.

use formats_core::{detect_format_by_endpoint, FORMATS};
use serde_json::{json, Value};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.first().map(String::as_str) == Some("detect") {
        let pathname = args.get(1).expect("pathname required");
        let body: Option<Value> = args
            .get(2)
            .map(|raw| serde_json::from_str(raw).expect("body must be JSON"));
        let out = json!(detect_format_by_endpoint(pathname, body.as_ref()));
        println!("{}", serde_json::to_string(&out).expect("serialise"));
        return;
    }

    let table: Vec<Value> = FORMATS
        .iter()
        .map(|(k, v)| json!({ "key": k, "value": v }))
        .collect();

    // (pathname, body) pairs, spelled out here rather than derived.
    let cases: Vec<(&str, Option<Value>)> = vec![
        ("/v1/responses", None),
        ("/v1/responses", Some(json!({}))),
        ("/v1/responses", Some(json!({"input": null}))),
        ("/v1/messages", None),
        ("/v1/messages", Some(json!({"input": []}))),
        ("/v1/messages/v1/responses", None),
        ("/v1/responses/v1/messages", None),
        ("/v1/chat/completions", Some(json!({"input": []}))),
        ("/v1/chat/completions", Some(json!({"input": "x"}))),
        ("/v1/chat/completions", Some(json!({"input": null}))),
        ("/v1/chat/completions", Some(json!({"messages": []}))),
        ("/v1/chat/completions", None),
        ("/api/v1/responses", Some(json!({"input": []}))),
        ("/v1/messages/x", None),
        ("/V1/RESPONSES", None),
        ("/v1/responses ", None),
        ("", None),
        ("/other", None),
    ];

    let detections: Vec<Value> = cases
        .iter()
        .map(|(path, body)| {
            json!({
                "pathname": path,
                "body": body,
                "result": detect_format_by_endpoint(path, body.as_ref()),
            })
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "table": table, "detections": detections }))
            .expect("serialise")
    );
}
