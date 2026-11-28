use super::*;
use serde_json::json;

#[test]
fn tool_results_become_assistant_prose() {
    let messages = json!([
        {"role": "user", "content": "hi"},
        {"role": "tool", "content": [{"type": "text", "text": "42"}]}
    ]);
    let out = flatten_tool_history(&messages);
    assert_eq!(out[1]["role"], "assistant");
    assert_eq!(out[1]["content"], "[Tool result: 42]");
}

#[test]
fn assistant_tool_calls_inline_their_names() {
    let messages = json!([
        {"role": "assistant", "content": "ok", "tool_calls": [
            {"function": {"name": "search"}},
            {"name": "read"}
        ]}
    ]);
    let out = flatten_tool_history(&messages);
    assert!(
        out[0].get("tool_calls").is_none(),
        "tool_calls must be dropped"
    );
    assert_eq!(out[0]["content"], "ok\n[Called tools: search, read]");
}

#[test]
fn claude_content_blocks_flatten() {
    let messages = json!([
        {"role": "assistant", "content": [
            {"type": "text", "text": "thinking"},
            {"type": "tool_use", "name": "search"},
            {"type": "tool_result", "content": [{"type": "text", "text": "res"}]}
        ]}
    ]);
    let out = flatten_tool_history(&messages);
    assert_eq!(
        out[0]["content"],
        "thinking\n[Called tools: search]\n[Tool result: res]"
    );
}

#[test]
fn plain_messages_are_untouched() {
    let messages = json!([{"role": "user", "content": "plain"}]);
    assert_eq!(flatten_tool_history(&messages), messages);
}

#[test]
fn panel_text_reads_every_format() {
    assert_eq!(
        extract_panel_text(&json!({"choices": [{"message": {"content": "a"}}]})),
        "a"
    );
    assert_eq!(
        extract_panel_text(&json!({"choices": [{"text": "b"}]})),
        "b"
    );
    assert_eq!(
        extract_panel_text(&json!({"content": [{"type": "text", "text": "c"}]})),
        "c"
    );
    assert_eq!(
        extract_panel_text(&json!({"candidates": [{"content": {"parts": [{"text": "d"}]}}]})),
        "d"
    );
    assert_eq!(
        extract_panel_text(&json!({"output": [{"content": [{"text": "e"}]}]})),
        "e"
    );
    assert_eq!(
        extract_panel_text(&json!({"choices": [{"message": {"content": ""}}]})),
        ""
    );
}

#[test]
fn user_turn_appends_to_the_right_array() {
    let out = append_user_turn(
        &json!({"messages": [{"role": "user", "content": "a"}]}),
        "judge",
    );
    assert_eq!(out["messages"].as_array().unwrap().len(), 2);
    assert_eq!(out["messages"][1]["content"], "judge");

    let out = append_user_turn(&json!({"input": [{"role": "user"}]}), "judge");
    assert_eq!(out["input"][1]["content"], "judge");

    let out = append_user_turn(&json!({"contents": [{"role": "user"}]}), "judge");
    assert_eq!(out["contents"][1]["parts"][0]["text"], "judge");

    // No array at all: a fresh `messages`.
    let out = append_user_turn(&json!({"model": "x"}), "judge");
    assert_eq!(out["messages"][0]["content"], "judge");
}

#[test]
fn judge_prompt_anonymizes_sources() {
    let prompt = build_judge_prompt(&[
        ("m1".into(), "first".into()),
        ("m2".into(), "second".into()),
    ]);
    assert!(prompt.contains("[Source 1]\nfirst"));
    assert!(prompt.contains("[Source 2]\nsecond"));
    assert!(!prompt.contains("m1"));
    assert!(prompt.contains("2 expert models independently answered"));
}

#[test]
fn no_retry_only_for_content_filter() {
    assert!(is_no_retry_finish(Some("content_filter")));
    assert!(is_no_retry_finish(Some("CONTENT_FILTER")));
    assert!(!is_no_retry_finish(Some("stop")));
    assert!(!is_no_retry_finish(Some("in_progress")));
    assert!(!is_no_retry_finish(None));
}

#[test]
fn fusion_tuning_overrides_only_known_fields() {
    let tuning = json!({"minPanel": 3, "panelHardTimeoutMs": 5000, "ignored": 1});
    let merged = FusionTuning::merge(Some(&tuning));
    assert_eq!(merged.min_panel, 3);
    assert_eq!(merged.panel_hard_timeout_ms, 5000);
    assert_eq!(merged.straggler_grace_ms, 8_000);
    assert_eq!(FusionTuning::merge(None), FusionTuning::default());
}
