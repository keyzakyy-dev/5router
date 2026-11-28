// Unit tests for the decision logic. The projections and summary math are the
// pieces parity matters on; the HTTP call is exercised end-to-end in
// `tests/chat_route.rs`.

use super::*;
use serde_json::json;

// ------------------------------------------------------- flags_from_settings

#[test]
fn flags_default_to_the_source_call_site_fallbacks() {
    let flags = flags_from_settings(&json!({}), &std::collections::HashMap::new());
    assert!(flags.token_saver_enabled); // no opt-out header
    assert!(!flags.rtk_enabled);
    assert!(!flags.headroom_enabled);
    assert_eq!(flags.headroom_url, "http://localhost:8787");
    assert_eq!(flags.caveman_level.as_deref(), Some("full"));
    assert_eq!(flags.ponytail_level.as_deref(), Some("full"));
    assert!(!flags.custom_prompt_enabled);
    assert!(flags.custom_prompt.is_none());
    assert!(!flags.pxpipe_enabled);
}

#[test]
fn the_token_saver_header_opts_out_of_everything() {
    let mut headers = std::collections::HashMap::new();
    headers.insert("x-5router-token-saver".to_string(), "Off".to_string());
    let settings = json!({ "rtkEnabled": true, "cavemanEnabled": true });
    let flags = flags_from_settings(&settings, &headers);
    assert!(!flags.token_saver_enabled);
    assert!(flags.rtk_enabled); // settings still true — the gate is the conjunction
}

// ------------------------------------------------------------------- RTK

#[test]
fn rtk_stage_gates_on_the_conjunction() {
    let mut body = json!({ "messages": [{ "role": "tool", "content": "x".repeat(1000) }] });
    let mut xf = Vec::new();
    let flags = TokenSaverFlags { token_saver_enabled: true, rtk_enabled: false, ..Default::default() };
    apply_rtk(&mut body, &flags, &mut xf);
    assert!(xf.is_empty());
    assert_eq!(body["messages"][0]["content"].as_str().unwrap().len(), 1000);
}

// ------------------------------------------------------- headroom helpers

#[test]
fn compress_endpoint_appends_the_path_like_the_source() {
    assert_eq!(
        build_compress_endpoint("http://localhost:8787"),
        "http://localhost:8787/v1/compress"
    );
    assert_eq!(
        build_compress_endpoint("http://localhost:8787/"),
        "http://localhost:8787/v1/compress"
    );
    assert_eq!(
        build_compress_endpoint("http://localhost:8787/base?q=1"),
        "http://localhost:8787/base/v1/compress?q=1"
    );
    // Catch branch: no scheme.
    assert_eq!(
        build_compress_endpoint("localhost:8787"),
        "localhost:8787/v1/compress"
    );
}

#[test]
fn mask_endpoint_strips_userinfo_query_and_fragment() {
    assert_eq!(
        mask_endpoint("http://user:secret@localhost:8787/v1/compress?k=1#frag"),
        "http://localhost:8787/v1/compress"
    );
    assert_eq!(mask_endpoint("http://localhost:8787/v1/compress"), "http://localhost:8787/v1/compress");
}

#[test]
fn size_snapshot_counts_match_the_source_shape() {
    let body = json!({
        "messages": [{ "role": "tool", "content": "abcd" }],
        "tools": [{ "type": "function" }],
    });
    let snap = SizeSnapshot::capture(&body);
    assert!(snap.body_bytes > snap.message_bytes);
    assert!(snap.tool_schema_bytes > 0);
    assert!(snap.tool_history_bytes > 0);
}

#[test]
fn phantom_savings_requires_a_real_shrink() {
    let stats = json!({ "tokens_saved": 100 });
    let mut diagnostics = HeadroomDiagnostics {
        before: Some(SizeSnapshot { body_bytes: 1000, message_bytes: 500, tool_schema_bytes: 0, tool_history_bytes: 0 }),
        after: Some(SizeSnapshot { body_bytes: 1000, message_bytes: 500, tool_schema_bytes: 0, tool_history_bytes: 0 }),
        ..HeadroomDiagnostics::default()
    };
    assert!(is_headroom_phantom_savings(Some(&stats), &diagnostics));
    diagnostics.after = Some(SizeSnapshot { body_bytes: 900, message_bytes: 400, tool_schema_bytes: 0, tool_history_bytes: 0 });
    assert!(!is_headroom_phantom_savings(Some(&stats), &diagnostics));
    // No reported savings → not phantom (nothing claimed).
    assert!(!is_headroom_phantom_savings(None, &diagnostics));
}

#[test]
fn headroom_log_formats_like_the_source() {
    let stats = json!({ "tokens_before": 1000, "tokens_after": 800, "tokens_saved": 200 });
    assert_eq!(
        format_headroom_log(Some(&stats)).unwrap(),
        "reported token delta=200 before=1000 after=800 (20.0%)"
    );
    assert_eq!(format_headroom_log(None), None);
}

// ------------------------------------------------------ projections

#[test]
fn claude_projection_collects_system_text_and_tool_results() {
    let body = json!({
        "system": "base",
        "messages": [
            { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
            { "role": "assistant", "content": [
                { "type": "tool_use", "id": "t1", "name": "f", "input": {"a": 1} }
            ]},
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "out" }] }
            ]},
        ],
    });
    let (messages, targets) = collect_claude_headroom_messages(&body).unwrap();
    // system + user text + assistant tool_calls + tool_result text = 4
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0], json!({ "role": "system", "content": "base" }));
    // Order per message: content text first, then the assistant tool_calls
    // projection (null target), then the tool_result text.
    assert_eq!(messages[1]["content"], json!("hi"));
    assert!(messages[2].get("tool_calls").is_some());
    assert!(targets[2].is_none());
    assert_eq!(messages[3]["tool_call_id"], json!("t1"));
    assert!(targets.iter().any(|t| t.is_some()));
}

#[test]
fn kiro_projection_walks_history_and_current_message() {
    let body = json!({
        "conversationState": {
            "history": [
                { "userInputMessage": { "content": "u1", "systemInstruction": "sys",
                    "userInputMessageContext": { "toolResults": [
                        { "toolUseId": "t1", "content": [{ "text": "res" }] }] } } },
            ],
            "currentMessage": { "userInputMessage": { "content": "u2" } },
        },
    });
    let (messages, targets) = collect_kiro_headroom_messages(&body).unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0]["role"], json!("system"));
    assert_eq!(messages[1]["content"], json!("u1"));
    assert_eq!(messages[2]["tool_call_id"], json!("t1"));
    assert_eq!(messages[3]["content"], json!("u2"));
    assert_eq!(targets.iter().filter(|t| t.is_some()).count(), 4);
}

#[test]
fn commandcode_projection_targets_only_native_text_fields() {
    let body = json!({
        "params": {
            "system": "sys",
            "messages": [
                { "role": "assistant", "content": [
                    { "type": "tool-call", "toolCallId": "t1", "toolName": "f", "input": {} },
                    { "type": "text", "text": "hi" },
                    { "type": "tool-result", "toolCallId": "t1", "toolName": "f",
                      "output": { "type": "text", "value": "out" } },
                ]},
            ],
        },
    });
    let (messages, targets) = collect_command_code_headroom_messages(&body).unwrap();
    // system + assistant tool_calls + text + tool-result output = 4
    assert_eq!(messages.len(), 4);
    assert!(targets[1].is_none()); // tool_calls context, no write-back
    assert_eq!(targets[3].as_ref().unwrap().0, "/params/messages/0/content/2/output");
}

#[test]
fn tool_output_projection_rejects_json_strings_and_blank_text() {
    let body = json!({
        "input": [
            { "type": "function_call_output", "output": "{\"structured\": true}" },
            { "type": "function_call_output", "output": "   " },
            { "type": "function_call_output", "output": "plain text result" },
        ],
    });
    let (messages, targets) = collect_tool_output_text(&body, OPENAI_RESPONSES).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["content"], json!("plain text result"));
    assert_eq!(targets.len(), 1);
}

#[test]
fn tool_output_projection_requires_unsafe_input_on_responses() {
    // All-message input → the guard fails → None (source returns null).
    let body = json!({ "input": [{ "type": "message", "role": "user", "content": "x" }] });
    assert!(collect_tool_output_text(&body, OPENAI_RESPONSES).is_none());
}

#[test]
fn verify_projection_rejects_a_count_mismatch() {
    let mut diagnostics = HeadroomDiagnostics::default();
    let messages = vec![json!({ "role": "system", "content": "a" })];
    let targets = vec![Some(("/system".to_string(), "system".to_string()))];
    let compressed = vec![
        json!({ "role": "system", "content": "a" }),
        json!({ "role": "user", "content": "b" }),
    ];
    assert!(verify_projection(&messages, &targets, &compressed, &mut diagnostics, "Claude").is_none());
    assert_eq!(diagnostics.reason.as_deref(), Some("proxy response did not match Claude message count"));
}

#[test]
fn verify_projection_collects_updates_in_order() {
    let mut diagnostics = HeadroomDiagnostics::default();
    let messages = vec![json!({ "role": "system", "content": "long text" })];
    let targets = vec![Some(("/system".to_string(), "system".to_string()))];
    let compressed = vec![json!({ "role": "system", "content": [{ "type": "text", "text": "short" }] })];
    let updates = verify_projection(&messages, &targets, &compressed, &mut diagnostics, "Claude").unwrap();
    assert_eq!(updates, vec![("/system".to_string(), "system".to_string(), "short".to_string())]);
}

// ------------------------------------------------------------- pxpipe

fn no_transform() -> Option<PxpipeTransform> {
    None
}

/// A transform that never gets called — passes the `not_installed` gate so a
/// test can reach the later gates (format, threshold).
fn unused_transform() -> Option<PxpipeTransform> {
    Some(Box::new(|_req| Box::pin(async { None })))
}

fn applied_transform(new_body: Value, info: Value) -> Option<PxpipeTransform> {
    Some(Box::new(move |_req| {
        Box::pin(async move {
            Some(json!({
                "applied": true,
                "body": serde_json::to_vec(&new_body).unwrap(),
                "info": info,
                "cache": { "ownsCacheControl": false },
            }))
        })
    }))
}

#[tokio::test]
async fn pxpipe_skips_when_disabled_or_not_installed() {
    let body = json!({ "messages": [] });
    let (new_body, summary) = compress_with_pxpipe(&body, false, CLAUDE, "m", None, None, no_transform()).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("disabled"));

    let (new_body, summary) = compress_with_pxpipe(&body, true, CLAUDE, "m", None, None, no_transform()).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("not_installed"));
}

#[tokio::test]
async fn pxpipe_only_takes_claude_format() {
    let body = json!({ "messages": [] });
    let (new_body, summary) = compress_with_pxpipe(&body, true, "openai", "m", None, None, unused_transform()).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("unsupported_format"));
    assert_eq!(summary["detail"], json!("openai"));
}

#[tokio::test]
async fn pxpipe_skips_below_the_threshold() {
    let body = json!({ "messages": ["x"] });
    let (new_body, summary) = compress_with_pxpipe(&body, true, CLAUDE, "m", None, None, unused_transform()).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("below_threshold"));
    assert_eq!(summary["threshold"], json!(25000.0));
}

#[tokio::test]
async fn pxpipe_summary_estimates_tokens_from_chars_and_pixels() {
    let body = json!({ "messages": ["x".repeat(40000)] });
    let new_summary = json!({ "messages": ["img"] });
    let info = json!({ "imageCount": 2, "imagePixels": 3000, "compressedChars": 38000, "imageBytes": 1234 });
    let (new_body, summary) =
        compress_with_pxpipe(&body, true, CLAUDE, "m", Some(1000.0), None, applied_transform(new_summary, info)).await;
    assert!(new_body.is_some());
    assert_eq!(summary["applied"], json!(true));
    // The body is `["xxx…x"]`: JSON.stringify counts the quotes and brackets,
    // so originalChars = 40018 and tokensBeforeEst = round(40018/4) = 10004.
    assert_eq!(summary["tokensBeforeEst"], json!(10004.0));
    // imageTokens = round(3000/750) = 4; after = round((40018-38000)/4) + 4 = 508
    assert_eq!(summary["tokensAfterEst"], json!(508.0));
    assert_eq!(summary["tokensSavedEst"], json!(9496.0));
    assert_eq!(summary["imageCount"], json!(2.0));
    assert_eq!(summary["imageBytes"], json!(1234.0));
    assert_eq!(summary["savedPct"], json!(94.92));
}

#[tokio::test]
async fn pxpipe_falls_back_to_the_image_count_estimate() {
    let body = json!({ "messages": ["x".repeat(40000)] });
    let info = json!({ "imageCount": 1 });
    let (_, summary) =
        compress_with_pxpipe(&body, true, CLAUDE, "m", Some(1000.0), None, applied_transform(json!({}), info)).await;
    // after = round((40018-0)/4) + 1*4761 = 10004 + 4761 = 14765
    assert_eq!(summary["tokensAfterEst"], json!(14765.0));
}

#[tokio::test]
async fn pxpipe_times_out_and_fails_open() {
    let body = json!({ "messages": ["x".repeat(40000)] });
    let transform: Option<PxpipeTransform> = Some(Box::new(|_req| {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Some(json!({ "applied": true, "body": [] }))
        })
    }));
    let (new_body, summary) =
        compress_with_pxpipe(&body, true, CLAUDE, "m", Some(1000.0), Some(50), transform).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("timeout"));
}

#[tokio::test]
async fn pxpipe_passthrough_carries_the_proxy_reason() {
    let body = json!({ "messages": ["x".repeat(40000)] });
    let transform: Option<PxpipeTransform> = Some(Box::new(|_req| {
        Box::pin(async { Some(json!({ "applied": false, "reason": "too_few_images" })) })
    }));
    let (new_body, summary) =
        compress_with_pxpipe(&body, true, CLAUDE, "m", Some(1000.0), None, transform).await;
    assert!(new_body.is_none());
    assert_eq!(summary["reason"], json!("too_few_images"));
}

#[test]
fn pxpipe_log_only_prints_for_applied() {
    assert_eq!(format_pxpipe_log(None), None);
    assert_eq!(format_pxpipe_log(Some(&json!({ "applied": false }))), None);
    let summary = json!({ "applied": true, "imagedChars": 38000, "imageCount": 2,
        "tokensBeforeEst": 10000, "tokensAfterEst": 504, "savedPct": 94.96, "durationMs": 12 });
    assert_eq!(
        format_pxpipe_log(Some(&summary)).unwrap(),
        "imaged 38000ch → 2 image(s) | est 10000→504 tokens (-94.96%) | 12ms"
    );
}

// ------------------------------------------------- system prompt stages

#[test]
fn caveman_stage_needs_the_full_conjunction() {
    let mut xf = Vec::new();
    let mut body = json!({ "instructions": "base" });
    let flags = TokenSaverFlags { caveman_enabled: true, caveman_level: Some("full".into()), ..Default::default() };
    inject_caveman_stage(&mut body, &flags, "openai-responses", &mut xf);
    assert!(xf.is_empty()); // tokenSaverEnabled off
    let flags = TokenSaverFlags { token_saver_enabled: true, caveman_enabled: true, caveman_level: Some("full".into()), ..Default::default() };
    inject_caveman_stage(&mut body, &flags, "openai-responses", &mut xf);
    assert_eq!(xf, vec!["CAVEMAN:full"]);
    assert!(body["instructions"].as_str().unwrap().contains("CAVEMAN") || body["instructions"].as_str().unwrap().len() > 5);
}

#[test]
fn custom_prompt_fragment_counts_trimmed_chars() {
    let mut xf = Vec::new();
    let mut body = json!({ "instructions": "base" });
    let flags = TokenSaverFlags {
        custom_prompt_enabled: true,
        custom_prompt: Some("  hello world  ".into()),
        ..Default::default()
    };
    inject_custom_prompt_stage(&mut body, &flags, "openai-responses", &mut xf);
    assert_eq!(xf, vec!["CUSTOMPROMPT:11c"]);
    assert_eq!(body["instructions"], json!("base\n\n  hello world  "));
}

#[test]
fn rea_allow_fragment_only_when_it_processed_the_body() {
    let mut xf = Vec::new();
    let mut body = json!({ "instructions": "base" });
    let flags = TokenSaverFlags { rea_allow_enabled: true, ..Default::default() };
    apply_rea_allow_stage(&mut body, &flags, "openai-responses", &mut xf);
    assert_eq!(xf, vec!["REAALLOW"]);
    // The REA text landed in the instructions.
    assert!(body["instructions"].as_str().unwrap().contains("reverse engineering"));
}
