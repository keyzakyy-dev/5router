use super::*;
use serde_json::json;

fn ctx() -> TransformContext {
    TransformContext::default()
}

#[test]
fn string_input_becomes_a_message_item() {
    let out = normalize_responses_input(Some(&json!("hi"))).unwrap();
    assert_eq!(out[0]["type"], "message");
    assert_eq!(out[0]["content"][0]["text"], "hi");
}

#[test]
fn blank_string_input_becomes_ellipsis() {
    let out = normalize_responses_input(Some(&json!("   "))).unwrap();
    assert_eq!(out[0]["content"][0]["text"], "...");
}

#[test]
fn empty_array_input_gets_a_placeholder() {
    let out = normalize_responses_input(Some(&json!([]))).unwrap();
    assert_eq!(out[0]["content"][0]["text"], "...");
}

#[test]
fn non_string_non_array_input_is_null() {
    assert!(normalize_responses_input(Some(&json!(5))).is_none());
    assert!(normalize_responses_input(None).is_none());
}

#[test]
fn system_messages_become_developer() {
    let mut input = json!([
        {"role": "system", "content": "s"},
        {"role": "system", "type": "message", "content": "s2"},
        {"role": "system", "type": "reasoning"},
        {"role": "user", "content": "u"}
    ]);
    convert_system_to_developer_role(&mut input);
    assert_eq!(input[0]["role"], "developer");
    assert_eq!(input[1]["role"], "developer");
    // Only `message` (or no type) converts.
    assert_eq!(input[2]["role"], "system");
    assert_eq!(input[3]["role"], "user");
}

#[test]
fn stored_item_ids_are_stripped() {
    let mut input = json!([
        "rs_123",
        {"role": "user", "content": "u", "id": "fc_1"},
        {"type": "item_reference", "id": "x"},
        {"role": "developer", "content": "d", "id": "msg_keep"},
    ]);
    strip_stored_item_references(&mut input, false);
    // `rs_123` (a bare string) and the `item_reference` are both dropped.
    assert_eq!(input.as_array().unwrap().len(), 2);
    assert!(input[1].get("id").is_none());
    // With `preserveLitePrefix`, a developer `msg_` id survives.
    let mut input = json!([{"role": "developer", "content": "d", "id": "msg_keep"}]);
    strip_stored_item_references(&mut input, true);
    assert_eq!(input[0]["id"], "msg_keep");
}

#[test]
fn chat_tools_are_flattened() {
    let mut tools = json!([
        {"type": "function", "function": {"name": "read", "description": "d",
         "parameters": {"type": "object", "properties": {}}}},
        {"type": "web_search"},
        {"type": "bogus"},
        {"type": "custom", "name": "freeform"}
    ]);
    let mut choice = json!({"type": "function", "name": "read"});
    normalize_codex_tools(&mut tools, Some(&mut choice));
    let list = tools.as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0]["name"], "read");
    assert_eq!(list[0]["type"], "function");
    assert!(list[0].get("function").is_none());
    assert_eq!(list[1]["type"], "web_search");
    assert_eq!(list[2]["type"], "custom");
    // A still-valid tool_choice survives.
    assert_eq!(choice["name"], "read");
}

#[test]
fn tool_choice_naming_a_dropped_tool_is_removed() {
    let mut tools = json!([{"type": "function", "function": {"name": "kept"}}]);
    let mut choice = json!({"type": "function", "name": "gone"});
    normalize_codex_tools(&mut tools, Some(&mut choice));
    assert_eq!(choice, Value::Null);
}

#[test]
fn a_function_tool_without_a_name_is_dropped() {
    let mut tools = json!([{"type": "function", "function": {"name": "   "}}]);
    normalize_codex_tools(&mut tools, None);
    assert!(tools.as_array().unwrap().is_empty());
}

#[test]
fn effort_suffix_is_stripped_and_defaults_apply() {
    let body = json!({"model": "gpt-5.3-codex-high", "input": [{"role": "user", "content": "x"}]});
    let out = transform_request("gpt-5.3-codex-high", &body, &ctx());
    assert_eq!(out["model"], "gpt-5.3-codex");
    assert_eq!(out["reasoning"]["effort"], "high");
    assert_eq!(out["reasoning"]["summary"], "auto");
}

#[test]
fn reasoning_defaults_to_low_without_a_suffix() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}]});
    let out = transform_request("gpt-5.3-codex", &body, &ctx());
    assert_eq!(out["reasoning"]["effort"], "low");
}

#[test]
fn explicit_reasoning_effort_wins_over_the_suffix() {
    let body = json!({
        "model": "gpt-5.3-codex-low",
        "reasoning_effort": "high",
        "input": [{"role": "user", "content": "x"}]
    });
    let out = transform_request("m", &body, &ctx());
    assert_eq!(out["reasoning"]["effort"], "high");
    // `reasoning_effort` itself never reaches the upstream.
    assert!(out.get("reasoning_effort").is_none());
}

#[test]
fn unsupported_fields_are_stripped() {
    let body = json!({
        "model": "gpt-5.3-codex",
        "input": [{"role": "user", "content": "x"}],
        "temperature": 0.5,
        "max_tokens": 10,
        "metadata": {"a": 1},
        "previous_response_id": "resp_1",
        "n": 2,
        "seed": 1
    });
    let out = transform_request("m", &body, &ctx());
    for key in [
        "temperature",
        "max_tokens",
        "metadata",
        "previous_response_id",
        "n",
        "seed",
    ] {
        assert!(out.get(key).is_none(), "{key} must be stripped");
    }
}

#[test]
fn unknown_fields_never_reach_the_upstream() {
    let body = json!({
        "model": "gpt-5.3-codex",
        "input": [{"role": "user", "content": "x"}],
        "routing_unsupported": true,
        "_compact": true
    });
    let out = transform_request("m", &body, &ctx());
    assert!(out.get("routing_unsupported").is_none());
    assert!(out.get("_compact").is_none());
}

#[test]
fn stream_is_forced_and_store_is_false() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}], "stream": false});
    let out = transform_request("m", &body, &ctx());
    assert_eq!(out["stream"], true);
    assert_eq!(out["store"], false);
}

#[test]
fn default_instructions_are_injected_when_missing() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}]});
    let out = transform_request("m", &body, &ctx());
    assert!(out["instructions"]
        .as_str()
        .unwrap()
        .starts_with("You are Codex"));
}

#[test]
fn empty_input_is_replaced_with_a_placeholder() {
    let body = json!({"model": "gpt-5.3-codex", "input": []});
    let out = transform_request("m", &body, &ctx());
    assert_eq!(out["input"].as_array().unwrap().len(), 1);
    assert_eq!(out["input"][0]["content"][0]["text"], "...");
}

#[test]
fn cache_key_comes_from_the_session_id() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}]});
    let ctx = TransformContext {
        session_id: Some("sess-1".into()),
        ..TransformContext::default()
    };
    let out = transform_request("m", &body, &ctx);
    assert_eq!(out["prompt_cache_key"], "sess-1");
}

#[test]
fn service_tier_fast_becomes_priority_and_others_go() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}], "service_tier": "fast"});
    assert_eq!(
        transform_request("m", &body, &ctx())["service_tier"],
        "priority"
    );

    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}], "service_tier": "flex"});
    assert!(transform_request("m", &body, &ctx())
        .get("service_tier")
        .is_none());
}

#[test]
fn include_encrypted_reasoning_only_when_effort_is_on() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}]});
    let out = transform_request("m", &body, &ctx());
    assert_eq!(out["include"], json!(["reasoning.encrypted_content"]));

    let body = json!({
        "model": "gpt-5.3-codex",
        "input": [{"role": "user", "content": "x"}],
        "reasoning": {"effort": "none"}
    });
    let out = transform_request("m", &body, &ctx());
    assert!(out.get("include").is_none());
}

#[test]
fn auto_web_search_adds_the_hosted_tool() {
    let body = json!({"model": "gpt-5.3-codex", "input": [{"role": "user", "content": "x"}]});
    let ctx = TransformContext {
        auto_codex_web_search: true,
        ..TransformContext::default()
    };
    let out = transform_request("m", &body, &ctx);
    assert!(out["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["type"] == "web_search"));
}

#[test]
fn usage_limit_reached_yields_the_reset_instant() {
    let now = 1_700_000_000_000;
    let body = json!({"error": {"type": "usage_limit_reached", "message": "limit",
                                "resets_in_seconds": 120}});
    let parsed = parse_error(429, &body.to_string(), now).unwrap();
    assert_eq!(parsed.resets_at_ms, Some(now + 120_000));
    assert_eq!(parsed.message, "limit");

    // An absolute `resets_at` in seconds wins when it is still in the future.
    let body = json!({"error": {"type": "usage_limit_reached", "resets_at": (now / 1000) + 60}});
    let parsed = parse_error(429, &body.to_string(), now).unwrap();
    assert_eq!(parsed.resets_at_ms, Some(((now / 1000) + 60) * 1000));

    // A past reset is ignored and there is no fallback: no parse.
    let body = json!({"error": {"type": "usage_limit_reached", "resets_at": 1}});
    assert!(parse_error(429, &body.to_string(), now).is_none());
}

#[test]
fn other_statuses_are_not_codex_specific() {
    assert!(parse_error(500, "{}", 0).is_none());
    assert!(parse_error(429, "", 0).is_none());
    assert!(parse_error(429, r#"{"error":{"type":"other"}}"#, 0).is_none());
}

#[test]
fn sse_peek_prefers_account_fallback_over_retry() {
    assert_eq!(
        peek_sse_transient("selected model is at capacity ... model_at_capacity"),
        PeekVerdict::AccountFallback("selected model is at capacity".into())
    );
    assert_eq!(
        peek_sse_transient("event: x\nserver_is_overloaded"),
        PeekVerdict::Retry("server_is_overloaded".into())
    );
    assert_eq!(
        peek_sse_transient("event: response.output_text.delta"),
        PeekVerdict::UserOutput
    );
    assert_eq!(peek_sse_transient("nothing yet"), PeekVerdict::Pending);
}

#[test]
fn nested_error_messages_are_found() {
    let body = json!({"error": {"message": "inner"}});
    assert_eq!(find_nested_message(&body).as_deref(), Some("inner"));
    let body = json!({"items": [{"deep": {"message": "found"}}]});
    assert_eq!(find_nested_message(&body).as_deref(), Some("found"));
    assert!(find_nested_message(&json!({"a": "b"})).is_none());
}

#[test]
fn capacity_message_is_extracted_from_an_sse_body() {
    assert_eq!(
        extract_sse_error_message(
            "data: {\"error\":{\"message\":\"Selected model is at capacity. Please try a different model.\"}}",
            None
        ),
        MODEL_CAPACITY_MESSAGE
    );
    assert_eq!(
        extract_sse_error_message("data: {\"error\":{\"message\":\"other\"}}", None),
        "other"
    );
    assert_eq!(
        extract_sse_error_message("nothing", None),
        MODEL_CAPACITY_MESSAGE
    );
}

#[test]
fn qualifier_strip_only_removes_a_trailing_paren_group() {
    assert_eq!(
        strip_trailing_paren_qualifier("gpt-6-sol (fast)"),
        "gpt-6-sol"
    );
    assert_eq!(strip_trailing_paren_qualifier("gpt-6-sol"), "gpt-6-sol");
    assert_eq!(strip_trailing_paren_qualifier("a(b)c"), "a(b)c");
}
