//! End-to-end request shaping: `transformRequest` → `buildUrl` →
//! `buildHeaders` exactly as `BaseExecutor.execute` calls them, so the three
//! units are checked against each other rather than in isolation.

use executor_core::{
    build_headers, build_url, transform_request, ExecutorConfig, HeaderEnv, RequestIds,
};
use serde_json::{json, Value};

fn env() -> HeaderEnv {
    HeaderEnv {
        app_version: "1.0.0".into(),
        platform: "linux".into(),
        arch: "x64".into(),
        hostname: "host-a".into(),
        node_version: "v22.14.0".into(),
        now_ms: 0,
    }
}

fn ids() -> RequestIds {
    RequestIds {
        request_id: "r".into(),
        conversation_id: "c".into(),
        timezone_offset_seconds: 0,
        session_id: Some("s".into()),
    }
}

fn shape(
    provider: &str,
    model: &str,
    body: &Value,
    stream: bool,
    credentials: &Value,
) -> (String, Value, Value) {
    let exec = ExecutorConfig::new(provider);
    let transformed = transform_request(&exec, model, body, stream, credentials);
    let url = build_url(&exec, model, stream, 0, credentials)
        .expect("no accountId error")
        .expect("baseUrl");
    let headers = Value::Object(build_headers(
        &exec,
        credentials,
        stream,
        Some(model),
        &transformed,
        &env(),
        &ids(),
    ));
    (url, headers, transformed)
}

#[test]
fn openai_request_is_passed_through_with_a_bearer() {
    let (url, headers, body) = shape(
        "openai",
        "gpt-5.5",
        &json!({"messages": [{"role": "user", "content": "hi"}], "max_tokens": 10}),
        false,
        &json!({"apiKey": "k"}),
    );
    assert_eq!(url, "https://api.openai.com/v1/chat/completions");
    assert_eq!(headers["Authorization"], json!("Bearer k"));
    // stripUnsupportedParams renames max_tokens for openai.
    assert_eq!(body["max_completion_tokens"], json!(10));
    assert!(body.get("max_tokens").is_none());
}

#[test]
fn claude_streaming_request_carries_the_beta_flags_and_suffix() {
    let (url, headers, _) = shape(
        "claude",
        "claude-opus-4.5",
        &json!({"messages": [], "temperature": 1}),
        true,
        &json!({"accessToken": "sk-ant-oat-xyz", "rawHeaders": {"anthropic-beta": "client-x"}}),
    );
    assert_eq!(url, "https://api.anthropic.com/v1/messages?beta=true");
    assert_eq!(headers["Accept"], json!("text/event-stream"));
    let beta = headers["Anthropic-Beta"].as_str().unwrap();
    assert!(beta.contains("effort-2025-11-24"), "{beta}");
    assert!(beta.ends_with(",client-x"), "{beta}");
}

#[test]
fn third_party_anthropic_compatible_request_loses_the_claude_code_identity() {
    let credentials = json!({
        "apiKey": "k",
        "providerSpecificData": {"baseUrl": "https://gw.example/v1"},
        "rawHeaders": {"anthropic-beta": "client-x"}
    });
    let (url, headers, _) = shape(
        "anthropic-compatible-node",
        "claude-sonnet-4.5",
        &json!({"messages": []}),
        true,
        &credentials,
    );
    assert_eq!(url, "https://gw.example/v1/messages");
    assert_eq!(headers["Authorization"], json!("Bearer k"));
    assert_eq!(headers["x-api-key"], json!("k"));
    let beta = headers["Anthropic-Beta"].as_str().unwrap();
    assert!(!beta.contains("claude-code-20250219"), "{beta}");
}

#[test]
fn nous_request_gets_attribution_tags_before_json_schema_fallback() {
    // A real `openai-compatible-*` node keeps its URL in
    // `credentials.providerSpecificData.baseUrl`; `buildUrl` reads it there, not
    // from the registry config (verified against `default.js`).
    let exec = ExecutorConfig::from_config("openai-compatible-nous", json!({"format": "openai"}));
    let body = json!({
        "messages": [{"role": "user", "content": "hi"}],
        "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "object"}}},
        "stream_options": {"include_usage": true},
    });
    let credentials = json!({
        "apiKey": "k",
        "providerSpecificData": {"baseUrl": "https://inference-api.nousresearch.com/v1"}
    });
    let transformed = transform_request(&exec, "hermes-4", &body, false, &credentials);
    assert_eq!(transformed["tags"].as_array().unwrap().len(), 3);
    assert_eq!(
        transformed["response_format"],
        json!({"type": "json_object"})
    );
    assert!(transformed.get("stream_options").is_none());
    assert_eq!(transformed["messages"][0]["role"], json!("system"));
}
