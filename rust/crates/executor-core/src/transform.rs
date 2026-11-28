//! `DefaultExecutor.transformRequest` and its three helpers
//! (`open-sse/executors/default.js:111-172`).
//!
//! The source mutates the caller's body in two places (`delete
//! transformed.stream_options` when no copy was made, and
//! `stripUnsupportedParams` in place). Here the body is taken by reference and a
//! new value is returned; the observable request bytes are identical.

use crate::headers::is_nous_url;
use crate::url::build_url;
use crate::{js_truthy, ExecutorConfig, NOUS_TAGS};
use serde_json::{Map, Value};

/// `{ ...value }` for the shapes JSON can hold.
fn spread_object(value: &Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map.clone(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v.clone()))
            .collect(),
        Value::String(s) => s
            .chars()
            .enumerate()
            .map(|(i, c)| (i.to_string(), Value::String(c.to_string())))
            .collect(),
        _ => Map::new(),
    }
}

/// `[...new Set(tags)]` under SameValueZero: primitives dedupe by value,
/// objects and arrays never do (each object is its own identity in JS).
fn dedupe_like_js_set(items: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        let seen = match item {
            Value::String(s) => out
                .iter()
                .any(|existing| matches!(existing, Value::String(e) if e == s)),
            Value::Number(n) => out.iter().any(|existing| match existing {
                Value::Number(e) => e == n,
                _ => false,
            }),
            Value::Bool(b) => out
                .iter()
                .any(|existing| matches!(existing, Value::Bool(e) if e == b)),
            Value::Null => out.iter().any(Value::is_null),
            Value::Array(_) | Value::Object(_) => false,
        };
        if !seen {
            out.push(item.clone());
        }
    }
    out
}

/// `applyNousAttribution(model, body, stream, credentials)`.
fn apply_nous_attribution(
    exec: &ExecutorConfig,
    model: &str,
    body: &Value,
    stream: bool,
    credentials: &Value,
) -> Value {
    let provider = exec.provider();
    if !provider.starts_with("openai-compatible-")
        || !js_truthy(credentials.get("apiKey").unwrap_or(&Value::Null))
        || !body.is_object()
        || body
            .get("tags")
            .is_some_and(|t| !t.is_null() && !t.is_array())
    {
        return body.clone();
    }

    let Ok(Some(url)) = build_url(exec, model, stream, 0, credentials) else {
        return body.clone();
    };
    if !is_nous_url(&url) {
        return body.clone();
    }

    let mut tags: Vec<Value> = match body.get("tags") {
        Some(Value::Array(items)) => items.clone(),
        _ => Vec::new(),
    };
    for fallback in NOUS_TAGS {
        let equals = fallback.find('=').map(|i| i + 1).unwrap_or(0);
        let prefix = &fallback[..equals];
        // Empty attribution values do not satisfy the upstream requirement.
        tags.retain(|tag| match tag {
            Value::String(s) => {
                !s.starts_with(prefix) || !utils_core::js_trim(&s[prefix.len()..]).is_empty()
            }
            _ => true,
        });
        let present = tags
            .iter()
            .any(|tag| matches!(tag, Value::String(s) if s.starts_with(prefix)));
        if !present {
            tags.push(Value::String(fallback.to_string()));
        }
    }
    let mut out = spread_object(body);
    out.insert("tags".into(), Value::Array(dedupe_like_js_set(&tags)));
    Value::Object(out)
}

/// `applyJsonSchemaFallback(body)`.
fn apply_json_schema_fallback(exec: &ExecutorConfig, body: &Value) -> Value {
    if !exec.provider().starts_with("openai-compatible-") {
        return body.clone();
    }
    let rf = body.get("response_format").unwrap_or(&Value::Null);
    if rf.get("type").and_then(Value::as_str) != Some("json_schema") {
        return body.clone();
    }
    let Some(schema) = rf
        .get("json_schema")
        .and_then(|js| js.get("schema"))
        .filter(|s| js_truthy(s))
    else {
        return body.clone();
    };

    let schema_json = js_number_core::js_json_stringify_indent(schema, 2);
    let prompt = format!(
        "You must respond with valid JSON that strictly follows this JSON schema:\n```json\n{schema_json}\n```\nRespond ONLY with the JSON object, no other text."
    );

    let mut messages: Vec<Value> = match body.get("messages") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|m| Value::Object(spread_object(m)))
            .collect(),
        _ => Vec::new(),
    };

    let sys_index = messages
        .iter()
        .position(|m| m.get("role").and_then(Value::as_str) == Some("system"));
    match sys_index {
        Some(index) => {
            let sys = messages[index]
                .as_object_mut()
                .expect("spread produced an object");
            match sys.get_mut("content") {
                Some(Value::String(content)) => {
                    content.push_str("\n\n");
                    content.push_str(&prompt);
                }
                Some(Value::Array(blocks)) => blocks.push(serde_json::json!({
                    "type": "text",
                    "text": format!("\n\n{prompt}"),
                })),
                _ => {}
            }
        }
        None => messages.insert(0, serde_json::json!({"role": "system", "content": prompt})),
    }

    let mut out = spread_object(body);
    out.insert("messages".into(), Value::Array(messages));
    out.insert(
        "response_format".into(),
        serde_json::json!({"type": "json_object"}),
    );
    Value::Object(out)
}

/// `transformRequest(model, body, stream, credentials)`.
pub fn transform_request(
    exec: &ExecutorConfig,
    model: &str,
    body: &Value,
    stream: bool,
    credentials: &Value,
) -> Value {
    let attributed = apply_nous_attribution(exec, model, body, stream, credentials);
    let mut transformed = apply_json_schema_fallback(exec, &attributed);

    if transformed.is_object() {
        // `stream !== true && … && transformed.stream !== true`
        let need_stream_options = !stream
            && transformed.get("stream_options").is_some()
            && transformed.get("stream") != Some(&Value::Bool(true));
        if need_stream_options {
            if let Some(map) = transformed.as_object_mut() {
                map.shift_remove("stream_options");
            }
        }
        if exec.quirk("dropClientMetadata") {
            if let Some(map) = transformed.as_object_mut() {
                map.shift_remove("client_metadata");
            }
        }
        schema_translator::concerns::param_support::strip_unsupported_params(
            exec.provider(),
            model,
            &mut transformed,
        );
    }

    let reasoning_inject = provider_registry::provider_config(exec.provider())
        .and_then(|c| c.get("reasoningInject").cloned());
    utils_core::reasoning_content_injector::inject_reasoning_content(
        Some(exec.provider()),
        Some(model),
        &transformed,
        reasoning_inject.as_ref(),
    )
}

/// Exposed for the integration test: `quirks.dropClientMetadata`.
#[allow(dead_code)] // part of the ported surface; callers land in Phase 6
pub(crate) fn drops_client_metadata(exec: &ExecutorConfig) -> bool {
    exec.quirk("dropClientMetadata")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutorConfig;
    use serde_json::json;

    fn nous_exec() -> ExecutorConfig {
        // A real `openai-compatible-*` node carries its URL in
        // `credentials.providerSpecificData.baseUrl`, not in the registry config;
        // the tests pass the baseUrl that way for the same reason.
        ExecutorConfig::from_config("openai-compatible-nous", json!({"format": "openai"}))
    }

    fn nous_creds() -> Value {
        json!({"apiKey": "k", "providerSpecificData": {"baseUrl": "https://inference-api.nousresearch.com/v1"}})
    }

    #[test]
    fn stream_options_are_dropped_when_not_streaming() {
        let exec = ExecutorConfig::new("groq");
        let out = transform_request(
            &exec,
            "llama-3",
            &json!({"stream_options": {"include_usage": true}, "messages": []}),
            false,
            &json!({}),
        );
        assert!(out.get("stream_options").is_none());
    }

    #[test]
    fn stream_options_survive_a_true_stream_flag() {
        for (body, stream) in [
            (json!({"stream": true, "stream_options": {"x": 1}}), false),
            (json!({"stream_options": {"x": 1}}), true),
        ] {
            let out =
                transform_request(&ExecutorConfig::new("groq"), "m", &body, stream, &json!({}));
            assert!(out.get("stream_options").is_some(), "{body} / {stream}");
        }
    }

    #[test]
    fn drop_client_metadata_follows_the_quirk() {
        let exec = ExecutorConfig::new("nvidia");
        let out = transform_request(
            &exec,
            "llama",
            &json!({"client_metadata": {"a": 1}, "x": 2}),
            false,
            &json!({}),
        );
        assert!(out.get("client_metadata").is_none());
        // Without the quirk the field stays.
        let out = transform_request(
            &ExecutorConfig::new("groq"),
            "llama",
            &json!({"client_metadata": {"a": 1}}),
            false,
            &json!({}),
        );
        assert!(out.get("client_metadata").is_some());
    }

    #[test]
    fn json_schema_falls_back_and_merges_into_the_system_message() {
        let exec = ExecutorConfig::from_config(
            "openai-compatible-x",
            json!({"baseUrl": "https://api.example/v1", "format": "openai"}),
        );
        let body = json!({
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "hi"},
            ],
            "response_format": {
                "type": "json_schema",
                "json_schema": {"name": "x", "schema": {"type": "object"}}
            }
        });
        let out = transform_request(&exec, "m", &body, false, &json!({}));
        assert_eq!(out["response_format"], json!({"type": "json_object"}));
        let content = out["messages"][0]["content"].as_str().unwrap();
        assert!(
            content.starts_with("sys\n\nYou must respond with valid JSON"),
            "{content}"
        );
        assert!(
            content.contains("{\n  \"type\": \"object\"\n}"),
            "{content}"
        );
        assert_eq!(out["messages"].as_array().unwrap().len(), 2);
        // Source body untouched.
        assert_eq!(body["messages"][0]["content"], json!("sys"));
    }

    #[test]
    fn json_schema_unshifts_a_system_message_when_none_exists() {
        let exec = ExecutorConfig::from_config(
            "openai-compatible-x",
            json!({"baseUrl": "https://api.example/v1", "format": "openai"}),
        );
        let body = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "response_format": {"type": "json_schema", "json_schema": {"schema": {"type": "string"}}}
        });
        let out = transform_request(&exec, "m", &body, false, &json!({}));
        assert_eq!(out["messages"][0]["role"], json!("system"));
        assert!(out["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("You must respond with valid JSON"));
    }

    #[test]
    fn json_schema_with_array_system_content_pushes_a_text_block() {
        let exec = ExecutorConfig::from_config(
            "openai-compatible-x",
            json!({"baseUrl": "https://api.example/v1", "format": "openai"}),
        );
        let body = json!({
            "messages": [{"role": "system", "content": [{"type": "text", "text": "sys"}]}],
            "response_format": {"type": "json_schema", "json_schema": {"schema": {}}}
        });
        let out = transform_request(&exec, "m", &body, false, &json!({}));
        let blocks = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1]["type"], json!("text"));
        assert!(blocks[1]["text"]
            .as_str()
            .unwrap()
            .starts_with("\n\nYou must"));
    }

    #[test]
    fn json_schema_fallback_is_openai_compatible_only() {
        let out = transform_request(
            &ExecutorConfig::new("anthropic"),
            "m",
            &json!({"response_format": {"type": "json_schema", "json_schema": {"schema": {}}}}),
            false,
            &json!({}),
        );
        assert_eq!(out["response_format"]["type"], json!("json_schema"));
    }

    #[test]
    fn nous_tags_are_added_for_the_nous_endpoint_only() {
        let body = json!({"messages": []});
        let out = transform_request(&nous_exec(), "m", &body, false, &nous_creds());
        assert_eq!(
            out["tags"],
            json!(["product=5router", "client=5router", "user=5router"])
        );
        // No apiKey → untouched.
        let out = transform_request(&nous_exec(), "m", &body, false, &json!({}));
        assert!(out.get("tags").is_none());
        // Different host → untouched.
        let other = ExecutorConfig::from_config(
            "openai-compatible-nous",
            json!({"baseUrl": "https://api.example/v1", "format": "openai"}),
        );
        let out = transform_request(&other, "m", &body, false, &json!({"apiKey": "k"}));
        assert!(out.get("tags").is_none());
    }

    #[test]
    fn nous_tags_replace_empty_values_keep_custom_ones_and_dedupe() {
        let body =
            json!({"messages": [], "tags": ["product=", "user=mine", "product=5router", 7, 7]});
        let out = transform_request(&nous_exec(), "m", &body, false, &nous_creds());
        assert_eq!(
            out["tags"],
            json!(["user=mine", "product=5router", 7, "client=5router"])
        );
    }

    #[test]
    fn nous_leaves_a_non_array_tags_value_alone() {
        let body = json!({"tags": "x"});
        let out = transform_request(&nous_exec(), "m", &body, false, &json!({"apiKey": "k"}));
        assert_eq!(out["tags"], json!("x"));
    }

    #[test]
    fn reasoning_content_is_injected_for_registry_providers() {
        // `minimax` carries `reasoningInject: {scope: "all"}` in the registry.
        let out = transform_request(
            &ExecutorConfig::new("minimax"),
            "minimax-m2",
            &json!({"messages": [{"role": "assistant", "content": "x"}]}),
            false,
            &json!({"apiKey": "k"}),
        );
        assert_eq!(out["messages"][0]["reasoning_content"], json!(" "));
    }
}
