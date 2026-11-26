//! Emits error-core results as JSON for `tests/compat/error-crosscheck.mjs`.
//!
//! Key order is preserved in the emitted JSON, so the crosscheck compares both
//! the structure and the serialised order.

use error_core::*;
use serde_json::{json, Value};

fn first_keys(v: &Value) -> Vec<String> {
    v.get("error")
        .and_then(Value::as_object)
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

fn main() {
    let mut out = serde_json::Map::new();

    // buildErrorBody: status x message, with the serialised text so order is compared too.
    let statuses = [
        400u16, 401, 402, 403, 404, 406, 429, 500, 502, 503, 504, 418, 599, 200,
    ];
    let bodies: Vec<Value> = statuses
        .iter()
        .map(|s| {
            let v = build_error_body(*s, None);
            json!({
                "status": s,
                "json": serde_json::to_string(&v).expect("serialise"),
                "keyOrder": first_keys(&v),
            })
        })
        .collect();
    out.insert("buildErrorBody".into(), Value::Array(bodies));

    let overrides: Vec<Value> = [
        (400u16, Some("custom")),
        (400, Some("")),
        (429, Some("")),
        (502, Some("upstream said no")),
    ]
    .iter()
    .map(|(s, m)| {
        let v = build_error_body(*s, *m);
        json!({
            "status": s,
            "message": m,
            "json": serde_json::to_string(&v).expect("serialise"),
        })
    })
    .collect();
    out.insert("buildErrorBodyOverrides".into(), Value::Array(overrides));

    // unavailableResponse with a fixed clock.
    const NOW: &str = "2025-01-01T00:00:00.000Z";
    let now_ms = parse_iso8601_ms(NOW).expect("now");
    let cases = [
        (
            429u16,
            "All accounts limited",
            "2025-01-01T00:00:30.000Z",
            "reset after 30s",
            vec![],
        ),
        (503, "x", "2024-12-31T23:59:00.000Z", "soon", vec![]),
        (
            429,
            "y",
            "2025-01-01T00:00:01.500Z",
            "h",
            vec![("x-extra", "1")],
        ),
        (429, "z", "2025-01-01T00:00:00.001Z", "ms", vec![]),
    ];
    let unavailable: Vec<Value> = cases
        .iter()
        .map(|(status, message, retry, human, extra)| {
            let extra: Vec<(&str, String)> =
                extra.iter().map(|(k, v)| (*k, (*v).to_string())).collect();
            match unavailable_response(*status, message, retry, human, &extra, now_ms) {
                Ok(r) => json!({
                    "ok": {
                        "status": r.status,
                        "body": serde_json::to_string(&r.body).expect("serialise"),
                        "headers": r.headers,
                    }
                }),
                Err(e) => json!({"err": e}),
            }
        })
        .collect();
    out.insert("unavailableResponse".into(), Value::Array(unavailable));

    // formatProviderError
    let mut code_err = JsError::new("x");
    code_err.code = Some("ECONNRESET".into());
    let mut both_cause = JsError::new("f");
    both_cause.cause_code = Some("ECONNRESET".into());
    both_cause.cause_message = Some("reset by peer".into());
    let mut cause_code = JsError::new("fetch failed");
    cause_code.cause_code = Some("UND_ERR_SOCKET".into());
    let mut cause_msg = JsError::new("fetch failed");
    cause_msg.cause_message = Some("socket hang up".into());
    let mut empty_cause = JsError::new("f");
    empty_cause.cause_code = Some(String::new());
    empty_cause.cause_message = Some(String::new());
    let empty_message = JsError {
        message: Some(String::new()),
        ..Default::default()
    };

    out.insert(
        "formatProviderError".into(),
        json!({
            "plain": format_provider_error(&JsError::new("boom"), Some("502")),
            "noStatusHasCode": format_provider_error(&code_err, None),
            "neither": format_provider_error(&JsError::new("x"), None),
            "statusString": format_provider_error(&JsError::new("x"), Some("FETCH_FAILED")),
            "causeCode": format_provider_error(&cause_code, Some("500")),
            "causeMsgOnly": format_provider_error(&cause_msg, None),
            "causeBoth": format_provider_error(&both_cause, None),
            "causeEmpty": format_provider_error(&empty_cause, None),
            "emptyMessage": format_provider_error(&empty_message, None),
            "noMessageAtAll": format_provider_error(&JsError::default(), None),
            "falsyStatusUsesCode": format_provider_error(&code_err, Some("")),
        }),
    );

    out.insert(
        "isoParsing".into(),
        json!({
            "epoch": parse_iso8601_ms("1970-01-01T00:00:00.000Z"),
            "y2025": parse_iso8601_ms("2025-01-01T00:00:00.000Z"),
            "garbage": parse_iso8601_ms("nope"),
            "withOffset": parse_iso8601_ms("2025-01-01T00:00:00+01:00"),
            "noMillis": parse_iso8601_ms("2025-01-01T00:00:00Z"),
        }),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
