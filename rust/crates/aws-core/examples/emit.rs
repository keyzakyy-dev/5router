//! Emits aws-core results as JSON for `tests/compat/aws-crosscheck.mjs`.
//!
//! Frame cases carry hex in both directions: a JS-produced frame for Rust to
//! parse, and a Rust-produced frame for JS to parse. Signing cases carry every
//! intermediate string, so a mismatch is attributable to a stage.

use aws_core::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn parse_out(hex_frame: &str) -> Value {
    let bytes = hex::decode(hex_frame).expect("hex");
    match parse_event_frame(&bytes, Limits::default()) {
        Ok(frame) => {
            let mut headers = serde_json::Map::new();
            for (k, v) in frame.headers {
                let value = match v {
                    HeaderValue::Bool(b) => json!(b),
                    HeaderValue::I8(n) => json!(n),
                    HeaderValue::I16(n) => json!(n),
                    HeaderValue::I32(n) => json!(n),
                    HeaderValue::Bytes(b) => json!({"__bytes": hex::encode(b)}),
                    HeaderValue::String(s) => json!(s),
                    HeaderValue::Skipped => json!(null),
                };
                headers.insert(k, value);
            }
            json!({"ok": {"headers": headers, "payload": frame.payload}})
        }
        Err(e) => json!({"err": e}),
    }
}

fn headers_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

struct Case<'a> {
    method: &'a str,
    url: &'a str,
    headers: &'a [(&'a str, &'a str)],
    body: &'a str,
    service: &'a str,
    session_token: Option<&'a str>,
    double_encode: bool,
}

fn sign_case(c: Case) -> Value {
    let headers = headers_map(c.headers);
    let req = SignRequest {
        method: c.method,
        url: c.url,
        headers: &headers,
        body: c.body,
        region: "us-east-1",
        service: c.service,
        credentials: Credentials {
            access_key_id: "AKIDEXAMPLE",
            secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            session_token: c.session_token,
        },
        double_encode_path: c.double_encode,
        amz_date: "20150830T123600Z",
        date_stamp: "20150830",
    };
    match sign_aws_request(&req) {
        Ok(signed) => {
            let headers: serde_json::Map<String, Value> = signed
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            json!({
                "ok": {
                    "headers": headers,
                    "canonicalRequest": signed.trace.canonical_request,
                    "stringToSign": signed.trace.string_to_sign,
                    "payloadHash": signed.trace.payload_hash,
                    "signedHeaders": signed.trace.signed_headers,
                    "credentialScope": signed.trace.credential_scope,
                    "signingKeyHex": signed.trace.signing_key_hex,
                    "signature": signed.trace.signature,
                }
            })
        }
        Err(e) => json!({"err": e}),
    }
}

fn main() {
    let mut out = serde_json::Map::new();

    // --- crc32 --------------------------------------------------------------
    out.insert(
        "crc32".into(),
        json!({
            "empty": crc32(b""),
            "abc": crc32(b"abc"),
            "0123": crc32(&[0, 1, 2, 3]),
            "long": crc32(b"the quick brown fox jumps over the lazy dog"),
        }),
    );

    // --- frames produced by Rust (JS parses these) ---------------------------
    let rust_frames = [
        ("a", hex::encode(encode_event_frame(&[("a", "b")], None))),
        ("empty", hex::encode(encode_event_frame(&[], None))),
        (
            "emptyObj",
            hex::encode(encode_event_frame(&[], Some(&json!({})))),
        ),
        (
            "twoHeaders",
            hex::encode(encode_event_frame(
                &[
                    (":message-type", "event"),
                    ("content-type", "application/json"),
                ],
                Some(&json!({"hello": "world"})),
            )),
        ),
        (
            "unicode",
            hex::encode(encode_event_frame(
                &[("a", "\u{1F600}")],
                Some(&json!({"t": "héllo"})),
            )),
        ),
    ];
    out.insert(
        "rustFrames".into(),
        json!(rust_frames
            .iter()
            .map(|(n, h)| json!({"name": n, "hex": h}))
            .collect::<Vec<_>>()),
    );

    // --- parse frames the JS produced (hex baked from the JS run) -----------
    // Filled by the crosscheck itself: it sends JS-encoded hex in via argv.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(hex_frames) = args.first() {
        let frames: Value = serde_json::from_str(hex_frames).expect("json arg");
        let parsed: Vec<Value> = frames
            .as_array()
            .expect("array")
            .iter()
            .map(|f| {
                let name = f.get("name").and_then(Value::as_str).unwrap_or("?");
                let h = f.get("hex").and_then(Value::as_str).unwrap_or("");
                json!({"name": name, "result": parse_out(h)})
            })
            .collect();
        out.insert("parsedJsFrames".into(), Value::Array(parsed));
    }

    // --- malformed frames (hex from JS, expect the same error text) ---------
    if let Some(hex_errors) = args.get(1) {
        let cases: Value = serde_json::from_str(hex_errors).expect("json arg");
        let results: Vec<Value> = cases
            .as_array()
            .expect("array")
            .iter()
            .map(|c| {
                let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
                let h = c.get("hex").and_then(Value::as_str).unwrap_or("");
                let limits = if c.get("limit").is_some() {
                    Limits {
                        max_message_bytes: 4,
                        max_headers_bytes: 128 * 1024,
                    }
                } else {
                    Limits::default()
                };
                let result = match hex::decode(h) {
                    Ok(bytes) => match parse_event_frame(&bytes, limits) {
                        Ok(_) => json!({"ok": true}),
                        Err(e) => json!({"err": e}),
                    },
                    Err(e) => json!({"badhex": e.to_string()}),
                };
                json!({"name": name, "result": result})
            })
            .collect();
        out.insert("parsedJsErrors".into(), Value::Array(results));
    }

    // --- sigv4 --------------------------------------------------------------
    const IAM_BODY: &str = "Action=ListUsers&Version=2010-05-08";
    const BEDROCK_BODY: &str = "{\"anthropic_version\":\"bedrock-2023-05-31\",\"messages\":[]}";
    const BEDROCK_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com/model/us.anthropic.claude-sonnet-4-20250514-v1%3A0/invoke-with-response-stream";

    out.insert(
        "escapeUri".into(),
        json!([
            escape_uri("a!b'c(d)e*f"),
            escape_uri("us.anthropic.claude-sonnet-4-20250514-v1:0"),
            escape_uri("a b/c~d_e-f.g*"),
            escape_uri(""),
        ]),
    );

    out.insert(
        "sigv4".into(),
        json!({
            "iam": sign_case(Case {
                method: "POST",
                url: "https://iam.amazonaws.com/",
                headers: &[("Content-Type", "application/x-www-form-urlencoded; charset=utf-8"),
                           ("Content-Length", "35")],
                body: IAM_BODY, service: "iam", session_token: None, double_encode: true,
            }),
            "bedrock": sign_case(Case {
                method: "POST", url: BEDROCK_URL,
                headers: &[("Content-Type", "application/json")],
                body: BEDROCK_BODY, service: "bedrock", session_token: None, double_encode: true,
            }),
            "bedrockSingleEncode": sign_case(Case {
                method: "POST", url: BEDROCK_URL,
                headers: &[("Content-Type", "application/json")],
                body: BEDROCK_BODY, service: "bedrock", session_token: None, double_encode: false,
            }),
            "bedrockSessionToken": sign_case(Case {
                method: "POST", url: BEDROCK_URL,
                headers: &[("Content-Type", "application/json")],
                body: BEDROCK_BODY, service: "bedrock",
                session_token: Some("FwoGZXIvYXdzEExample"), double_encode: true,
            }),
            "queryString": sign_case(Case {
                method: "POST",
                url: "https://bedrock-runtime.us-east-1.amazonaws.com/model/x/invoke?b=2",
                headers: &[], body: "", service: "bedrock",
                session_token: None, double_encode: true,
            }),
        }),
    );

    // Whitespace collapsing / header ordering case.
    out.insert(
        "sigv4HeaderCanonicalization".into(),
        sign_case(Case {
            method: "POST",
            url: "https://example.amazonaws.com/",
            headers: &[
                ("Zeta", "  a   b  "),
                ("Alpha", "x"),
                ("Content-Type", "application/json"),
            ],
            body: "",
            service: "test",
            session_token: None,
            double_encode: true,
        }),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
