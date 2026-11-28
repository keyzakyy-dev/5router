//! Emits `buildUrl`/`buildHeaders`/`transformRequest` results for
//! `tests/compat/executor-crosscheck.mjs`. Provider ids arrive as argv[1] (JSON
//! array) so the crosscheck decides the set instead of the example guessing.

use executor_core::{
    build_headers, build_url, transform_request, ExecutorConfig, HeaderEnv, RequestIds,
};
use serde_json::{json, Map, Value};

fn env() -> HeaderEnv {
    HeaderEnv {
        app_version: "1.0.0".into(),
        platform: "linux".into(),
        arch: "x64".into(),
        hostname: "host-a".into(),
        node_version: std::env::var("TEST_NODE_VERSION").unwrap_or_else(|_| "v22.0.0".into()),
        now_ms: 1_700_000_000_000,
    }
}

fn ids() -> RequestIds {
    RequestIds {
        request_id: "req-1".into(),
        conversation_id: "conv-1".into(),
        timezone_offset_seconds: -420,
        session_id: Some("sess-1".into()),
    }
}

fn url_of(provider: &str, credentials: Value, model: &str, stream: bool) -> Value {
    let exec = ExecutorConfig::new(provider);
    match build_url(&exec, model, stream, 0, &credentials) {
        Ok(Some(u)) => Value::String(u),
        Ok(None) => Value::Null,
        Err(e) => json!({"error": e}),
    }
}

fn headers_of(provider: &str, credentials: Value, model: &str, stream: bool, body: Value) -> Value {
    let exec = ExecutorConfig::new(provider);
    Value::Object(build_headers(
        &exec,
        &credentials,
        stream,
        if model.is_empty() { None } else { Some(model) },
        &body,
        &env(),
        &ids(),
    ))
}

fn transform_of(
    provider: &str,
    credentials: Value,
    model: &str,
    stream: bool,
    body: Value,
) -> Value {
    let exec = ExecutorConfig::new(provider);
    transform_request(&exec, model, &body, stream, &credentials)
}

fn main() {
    let ids_arg = std::env::args().nth(1).unwrap_or_else(|| "[]".into());
    let provider_ids: Vec<String> = serde_json::from_str(&ids_arg).unwrap_or_default();

    let mut rows = Vec::new();
    for provider in &provider_ids {
        let p = provider.as_str();

        // The cases the executor branches on.
        let creds_with_key = json!({"apiKey": "k"});
        let creds_with_token = json!({"accessToken": "tok"});
        let creds_empty = json!({});
        let empty_body = json!({});

        for (case_name, creds, model, stream) in [
            ("url/basic", creds_with_key.clone(), "gpt-5", false),
            ("url/stream", creds_with_key.clone(), "gpt-5", true),
            ("url/no-creds", creds_empty.clone(), "gpt-5", false),
        ] {
            rows.push(json!({
                "provider": p,
                "caseName": case_name,
                "credentials": creds,
                "model": model,
                "body": empty_body,
                "stream": stream,
                "url": url_of(p, creds.clone(), model, stream),
            }));
        }

        for (case_name, creds, model, stream, body) in [
            (
                "headers/basic",
                creds_with_key.clone(),
                "gpt-5",
                false,
                empty_body.clone(),
            ),
            (
                "headers/stream",
                creds_with_key.clone(),
                "gpt-5",
                true,
                empty_body.clone(),
            ),
            (
                "headers/no-token",
                creds_empty.clone(),
                "gpt-5",
                false,
                empty_body.clone(),
            ),
            (
                "headers/access-token",
                creds_with_token.clone(),
                "claude-sonnet-4.5",
                true,
                empty_body.clone(),
            ),
        ] {
            rows.push(json!({
                "provider": p,
                "caseName": case_name,
                "credentials": creds,
                "model": model,
                "body": body,
                "stream": stream,
                "headers": headers_of(p, creds.clone(), model, stream, body.clone()),
            }));
        }

        let transform_body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "stream": false,
            "stream_options": {"include_usage": true},
            "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}},
        });
        rows.push(json!({
            "provider": p,
            "caseName": "transform/body",
            "credentials": creds_with_key.clone(),
            "model": "gpt-5",
            "body": transform_body,
            "stream": false,
            "transform": transform_of(p, creds_with_key, "gpt-5", false, transform_body),
        }));
    }

    let mut out = Map::new();
    out.insert("rows".into(), Value::Array(rows));
    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
