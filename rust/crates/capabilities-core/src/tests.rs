use serde_json::{json, Value};

use crate::*;

#[test]
fn capabilities_known_unknown_pattern_and_special_fields() {
    let known = get_capabilities_for_model(None, "claude-sonnet-5-5");
    assert!(known.reasoning);
    assert_eq!(known.max_output, 128_000);
    assert_eq!(known.thinking_off_type.as_deref(), Some("between_tools"));
    assert_eq!(known.forced_tool_choice, Some(false));

    let unknown = get_capabilities_for_model(None, "not-a-real-model");
    assert!(!unknown.reasoning);
    assert!(unknown.tools);
    assert_eq!(unknown.context_window, 200_000);

    let pattern = get_capabilities_for_model(None, "gemini-4-hydrogen-preview");
    assert!(pattern.reasoning);
    assert_eq!(pattern.thinking_format.as_deref(), Some("gemini-level"));
    assert!(!pattern.thinking_can_disable);
    assert_eq!(pattern.max_output, 65_536);
}

#[test]
fn capabilities_json_preserves_source_key_order() {
    let value = get_capabilities_for_model(None, "claude-sonnet-5-5").to_json();
    let keys: Vec<_> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        vec![
            "vision",
            "pdf",
            "audioInput",
            "videoInput",
            "imageOutput",
            "audioOutput",
            "search",
            "tools",
            "reasoning",
            "thinkingFormat",
            "thinkingCanDisable",
            "thinkingRange",
            "thinkingEffortSupported",
            "contextWindow",
            "maxOutput",
            "thinkingOffType",
            "forcedToolChoice"
        ]
    );
}

#[test]
fn apply_thinking_strips_unsupported_and_writes_native_formats() {
    let mut body = json!({
        "model": "plain-model",
        "reasoning_effort": "high",
        "thinking": {"type": "enabled"},
        "generationConfig": {"thinkingConfig": {"thinkingBudget": 1000}},
        "params": {"reasoning_effort": "high", "thinking": true}
    });
    apply_thinking("openai", &json!("plain-model"), &mut body, None, None);
    // Measured on the JS: `stripAll` deletes the thinking keys but keeps the
    // now-empty containers (`generationConfig: {}`, `params: {}`).
    assert_eq!(
        body,
        json!({"model": "plain-model", "generationConfig": {}, "params": {}})
    );

    let mut openai = json!({"reasoning_effort": "high"});
    apply_thinking("openai", &json!("gpt-5.5"), &mut openai, None, None);
    assert_eq!(openai["reasoning_effort"], "high");

    // Measured on the JS: `gpt-5.5` declares `thinkingFormat: "openai"`, so a
    // responses target still resolves to the `openai` branch.
    let mut responses = json!({"reasoning_effort": "high"});
    apply_thinking(
        "openai-responses",
        &json!("gpt-5.5"),
        &mut responses,
        None,
        None,
    );
    assert_eq!(responses, json!({"reasoning_effort": "high"}));

    let mut claude = json!({"reasoning_effort": "high"});
    apply_thinking(
        "claude",
        &json!("claude-sonnet-5-5"),
        &mut claude,
        None,
        None,
    );
    assert_eq!(claude["thinking"]["type"], "adaptive");
    assert_eq!(claude["output_config"]["effort"], "high");

    // `gemini-3-pro` declares `thinkingFormat: "gemini-level"`, so the output is a
    // discrete level (measured on the JS), not a budget.
    let mut gemini = json!({"reasoning_effort": "high"});
    apply_thinking("gemini", &json!("gemini-3-pro"), &mut gemini, None, None);
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "high"
    );
    assert_eq!(
        gemini["generationConfig"]["thinkingConfig"]["includeThoughts"],
        true
    );

    let mut qwen = json!({"reasoning_effort": "low"});
    apply_thinking("openai", &json!("qwen3-coder"), &mut qwen, None, None);
    assert_eq!(qwen["enable_thinking"], true);
    assert_eq!(qwen["thinking_budget"], 1024);
}

#[test]
fn resolve_format_uses_transport_provider_and_target_defaults() {
    assert_eq!(resolve_thinking_format("openai", "gpt-5", None), "openai");
    assert_eq!(
        resolve_thinking_format("claude", "claude-haiku-4-5", None),
        "claude-budget"
    );
    assert_eq!(
        resolve_thinking_format("gemini", "gemini-3-pro", None),
        "gemini-level"
    );
    assert_eq!(
        resolve_thinking_format("openai", "glm-5.3-flash", Some("codebuddy-cn")),
        "openai"
    );
    assert_eq!(
        resolve_thinking_format("claude", "claude-sonnet-5-5", Some("opencode-go")),
        "claude-adaptive"
    );
    assert_eq!(
        resolve_thinking_format("commandcode", "anything", None),
        "commandcode"
    );
}

#[test]
fn filter_to_openai_format_cleans_messages_tools_and_choice() {
    let mut body = json!({
        "messages": [
            {"role": "developer", "content": "system text"},
            {"role": "user", "content": [
                {"type": "thinking", "thinking": "secret"},
                {"type": "text", "text": "hello", "signature": "bad"}
            ]},
            {"role": "user", "content": [{"type": "thinking", "thinking": "only"}]},
            {"role": "user", "content": "   "},
            {"role": "tool", "content": "result"},
            {"role": "assistant", "tool_calls": [{"id": "1"}], "content": ""}
        ],
        "tools": [
            {"name": "claude_tool", "description": "desc", "input_schema": {"type": "object"}},
            {"functionDeclarations": [{"name": "gemini_tool", "parameters": {"type": "object"}}]}
        ],
        "tool_choice": {"type": "any"}
    });
    filter_to_openai_format(&mut body, FilterOptions::default());

    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"].as_array().unwrap().len(), 4);
    assert_eq!(body["messages"][1]["content"][0]["type"], "text");
    assert!(body["messages"][1]["content"][0].get("signature").is_none());
    // The thinking-only message is dropped entirely, so index 2 is the tool message.
    assert_eq!(body["messages"][2]["role"], "tool");
    assert_eq!(body["messages"][2]["content"], json!("result"));
    assert_eq!(body["tool_choice"], "required");
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["name"], "claude_tool");
    assert_eq!(body["tools"][1]["function"]["name"], "gemini_tool");

    let mut empty_tools = json!({"messages": [], "tools": []});
    filter_to_openai_format(&mut empty_tools, FilterOptions::default());
    assert!(empty_tools.get("tools").is_none());
}

#[test]
fn filter_to_openai_format_keeps_cache_when_requested_and_tool_messages() {
    let mut body = json!({
        "messages": [
            {"role": "tool", "content": ""},
            {"role": "assistant", "tool_calls": [], "content": ""}
        ],
        "tools": [{"type": "function", "function": {"name": "f"}}],
        "tool_choice": {"type": "tool", "name": "f"}
    });
    filter_to_openai_format(
        &mut body,
        FilterOptions {
            preserve_cache_control: true,
        },
    );
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    assert_eq!(body["tool_choice"]["function"]["name"], "f");
}

#[test]
fn trailing_user_turn_handles_each_role_case() {
    let assistant = vec![json!({"role": "assistant", "content": []})];
    assert_eq!(ensure_trailing_user_turn(&assistant, Some("user")).len(), 2);
    assert_eq!(
        ensure_trailing_user_turn(&assistant, Some("assistant")).len(),
        1
    );
    let user = vec![json!({"role": "user", "content": "x"})];
    assert_eq!(ensure_trailing_user_turn(&user, Some("user")).len(), 1);
    let empty: Vec<Value> = Vec::new();
    assert_eq!(ensure_trailing_user_turn(&empty, None).len(), 0);
}

#[test]
fn prepare_claude_request_applies_quirks_clamps_and_cache_anchor() {
    let mut body = json!({
        "model": "claude-sonnet-5.5",
        "output_config": {"effort": "max"},
        "thinking": {"type": "disabled"},
        "tool_choice": {"type": "any", "disable_parallel_tool_use": true},
        "max_tokens": 200000,
        "context_management": {"edits": []},
        "system": [
            {"type": "text", "text": "one", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "two"}
        ],
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "hi"}]}
        ]
    });
    prepare_claude_request(&mut body, Some("minimax"), None, None, None, None);
    assert!(body.get("context_management").is_none());
    assert_eq!(body["thinking"]["type"], "between_tools");
    // `dropOutputConfig` is a MiniMax quirk: the whole block is deleted.
    assert!(body.get("output_config").is_none());
    assert_eq!(body["tool_choice"]["type"], "auto");
    assert_eq!(body["max_tokens"], 128000);
    assert_eq!(body["system"][0].get("cache_control"), None);
    assert_eq!(body["system"][1]["cache_control"]["ttl"], "1h");
}

#[test]
fn prepare_claude_request_reconciles_budget_and_drops_output_config() {
    let mut body = json!({
        "model": "claude-haiku-4-5",
        "output_config": {"effort": "high"},
        "thinking": {"type": "enabled", "budget_tokens": 64000},
        "max_tokens": 64000,
        "messages": [{"role": "user", "content": "hello"}]
    });
    prepare_claude_request(&mut body, Some("minimax"), None, None, None, None);
    assert!(body.get("output_config").is_none());
    assert!(
        body["max_tokens"].as_i64().unwrap() > body["thinking"]["budget_tokens"].as_i64().unwrap()
    );
}

#[test]
fn normalize_thinking_config_matches_role_rule() {
    let mut user = json!({
        "thinking": {"type": "enabled"},
        "messages": [{"role": "user", "content": "x"}]
    });
    normalize_thinking_config(&mut user);
    assert!(user.get("thinking").is_some());

    let mut tool = json!({
        "thinking": {"type": "enabled"},
        "messages": [{"role": "tool", "content": "x"}]
    });
    normalize_thinking_config(&mut tool);
    assert!(tool.get("thinking").is_some());

    let mut assistant = json!({
        "thinking": {"type": "enabled"},
        "messages": [{"role": "assistant", "content": "x"}]
    });
    normalize_thinking_config(&mut assistant);
    assert!(assistant.get("thinking").is_none());
}

#[test]
fn get_thinking_levels_filters_non_disable() {
    let levels = get_thinking_levels(None, "gemini-4-carbon").unwrap();
    assert_eq!(levels, vec!["low", "medium", "high"]);
    let levels = get_thinking_levels(None, "claude-sonnet-5-5").unwrap();
    assert!(levels.contains(&"none".to_string()));
}
