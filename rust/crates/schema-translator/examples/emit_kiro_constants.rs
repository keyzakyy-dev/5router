//! Emits `kiroConstants` results for `tests/compat/kiro-constants-crosscheck.mjs`.

use schema_translator::concerns::kiro_constants::*;
use serde_json::{json, Value};

fn main() {
    // A wide spread of model ids: every keyword branch, snapshot suffixes,
    // unknown ids, non-strings, and the suffix combinations.
    let models: Vec<Value> = vec![
        json!("claude-sonnet-4-5-20250929"),
        json!("claude-sonnet-5-5"),
        json!("claude-sonnet-5"),
        json!("claude-sonnet-4.6"),
        json!("claude-sonnet-4"),
        json!("claude-sonnet"),
        json!("claude-fable-5"),
        json!("claude-opus-4-5"),
        json!("claude-opus-5-5"),
        json!("claude-opus-5"),
        json!("claude-opus-4.8"),
        json!("claude-opus-4.7"),
        json!("claude-opus-4.5"),
        json!("claude-opus"),
        json!("claude-haiku-5-5"),
        json!("claude-haiku"),
        json!("auto"),
        json!("AUTO"),
        json!("deepseek-v4"),
        json!("glm-5"),
        json!("minimax-m2.5"),
        json!("minimax-m2"),
        json!("qwen3-coder"),
        json!("kimi-k3"),
        json!("gpt-5.6-terra"),
        json!("gpt-5.6-luna"),
        json!("gpt-5.6-sol"),
        json!("gpt-5.6"),
        json!("GPT-5.5"),
        json!("unknown-model"),
        json!(""),
        json!(5),
        json!(null),
        json!("claude-sonnet-4.5-agentic"),
        json!("claude-sonnet-4.5-thinking"),
        json!("claude-sonnet-4.5-thinking-agentic"),
        json!("claude-sonnet-4.5(max)"),
        json!("claude-sonnet-4.5(4096)"),
        json!("claude-sonnet-4.5(unknown)"),
        json!("gpt-5.6(high)"),
        json!("gpt-5.6-thinking"),
        json!("Claude-Sonnet-4-5-agentic"),
    ];

    let normalized: Vec<Value> = models
        .iter()
        .map(normalize_kiro_upstream_model_id)
        .collect();
    let resolved: Vec<Value> = models.iter().map(resolve_kiro_model).collect();
    let intents: Vec<Value> = models.iter().map(resolve_kiro_model_intent).collect();
    let agentic: Vec<Value> = models
        .iter()
        .map(|m| {
            json!({
                "isAgentic": is_agentic_model(m),
                "stripped": strip_agentic_suffix(m),
                "isThinking": is_thinking_model(m),
                "thinkingStripped": strip_thinking_suffix(m),
            })
        })
        .collect();

    // Effort paths and native fields, on the ids that matter.
    let effort_models = [
        "gpt-5.6",
        "openai/gpt-5.6-sol",
        "gpt-5.6-terra",
        "claude-opus-4.5",
        "claude-opus-4.6",
        "claude-opus-4.7",
        "claude-sonnet-4-5-20250929",
        "claude-sonnet-5",
        "claude-sonnet-5-5",
        "claude-3-5-sonnet",
        "claude",
        "claude-opus",
        "unknown",
        "",
    ];
    let fields: Vec<Value> = effort_models
        .iter()
        .map(|model| {
            let model = json!(model);
            let bodies = [
                json!({"output_config": {"effort": "xhigh"}}),
                json!({"output_config": {"effort": "max"}}),
                json!({"reasoning_effort": "high"}),
                json!({"reasoning": {"effort": "none"}}),
                json!({"reasoning": {"effort": "low"}}),
                json!({"output_config": {"effort": "bogus"}}),
                json!({}),
            ];
            json!({
                "effortPath": resolve_kiro_effort_path(&model),
                "supports": supports_kiro_additional_model_request_fields(&model),
                "effortLevel": extract_kiro_effort_level(&json!({"output_config": {"effort": "xhigh"}}), Some(&model)),
                // `fields` is omitted rather than `null`: the source returns
                // `undefined`, which drops out of the payload entirely.
                "cases": bodies.iter().map(|body| {
                    let mut entry = json!({"native": uses_kiro_native_gpt_effort(body, &model)});
                    if let Some(fields) =
                        build_kiro_additional_model_request_fields_for_model(body, &model)
                    {
                        entry.as_object_mut().expect("object").insert("fields".into(), fields);
                    }
                    entry
                }).collect::<Vec<_>>(),
            })
        })
        .collect();

    // Thinking budget across every client shape.
    let budget_bodies: Vec<Value> = vec![
        json!({"output_config": {"effort": "none"}}),
        json!({"output_config": {"effort": "high"}}),
        json!({"output_config": {"effort": "disabled"}}),
        json!({"output_config": {"effort": "ultra"}}),
        json!({"reasoning_effort": "medium"}),
        json!({"thinking": {"type": "enabled", "budget_tokens": 4096}}),
        json!({"thinking": {"type": "adaptive"}}),
        json!({"enable_thinking": true, "thinking_budget": 2000}),
        json!({}),
        json!({"messages": [{"role": "system", "content": "x <thinking_mode>enabled</thinking_mode> y"}]}),
        json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "<thinking_mode>interleaved</thinking_mode>"}]}]}),
        json!({"system": "<thinking_mode>enabled</thinking_mode>"}),
        json!({"messages": [{"role": "assistant", "content": "<thinking_mode>enabled</thinking_mode>"}]}),
        json!({"thinking": {"budget_tokens": 0}}),
        json!({"reasoning_effort": ""}),
    ];
    let budgets: Vec<Value> = budget_bodies
        .iter()
        .map(|body| {
            json!({
                "budget": resolve_kiro_thinking_budget(body, None, None),
                "withBeta": resolve_kiro_thinking_budget(
                    body,
                    Some(&json!({"Anthropic-Beta": "interleaved-thinking-2025"})),
                    None,
                ),
                "withModel": resolve_kiro_thinking_budget(body, None, Some(&json!("claude-sonnet-4.5-thinking"))),
                "enabled": is_thinking_enabled(body, None, Some(&json!("claude-sonnet-4.5"))),
            })
        })
        .collect();

    // `applyKiroThinkingOverride` in all four override shapes.
    let override_bodies = [
        json!({"model": "m", "output_config": {"effort": "low"}, "reasoning_effort": "high"}),
        json!({"model": "m"}),
    ];
    let override_intents = [
        json!("m(max)"),
        json!("m(4096)"),
        json!("m(none)"),
        json!("m(auto)"),
        json!("m"),
    ];
    let overrides: Vec<Value> = override_intents
        .iter()
        .map(|intent| {
            let parsed = schema_translator::concerns::thinking_unified::parse_suffix(intent);
            Value::Array(
                override_bodies
                    .iter()
                    .map(|body| apply_kiro_thinking_override(body, parsed.override_.as_ref()))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();

    // `buildThinkingSystemPrefix` clamps.
    let prefixes: Vec<String> = [
        json!(0),
        json!(1),
        json!(16000),
        json!(32000),
        json!(99999),
        json!(-5),
        json!("5000"),
        json!("abc"),
        json!(null),
        json!(2.7),
    ]
    .iter()
    .map(|budget| build_thinking_system_prefix(Some(budget)))
    .collect();
    let default_prefix = build_thinking_system_prefix(None);

    let out = json!({
        "normalized": normalized,
        "resolved": resolved,
        "intents": intents,
        "suffixFlags": agentic,
        "effortFields": fields,
        "budgets": budgets,
        "overrides": overrides,
        "prefixes": prefixes,
        "defaultPrefix": default_prefix,
        "profileArns": [
            resolve_default_profile_arn(Some("google")),
            resolve_default_profile_arn(Some("github")),
            resolve_default_profile_arn(Some("builder-id")),
            resolve_default_profile_arn(None),
            KIRO_DEFAULT_PROFILE_ARN,
            KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID,
            KIRO_DEFAULT_PROFILE_ARN_SOCIAL,
            KIRO_CODEWHISPERER_TARGET,
            KIRO_AGENTIC_SYSTEM_PROMPT.len(),
        ],
        "consts": [
            KIRO_AGENTIC_SUFFIX,
            KIRO_THINKING_SUFFIX,
            KIRO_TOOL_NAME_MAX_LENGTH,
            KIRO_TOOL_DESCRIPTION_MAX_LENGTH,
            KIRO_TOOL_ID_MAX_LENGTH,
            KIRO_THINKING_BUDGET_DEFAULT,
        ],
        "statuses": KIRO_ENDPOINT_FALLBACK_STATUSES,
        "regions": KIRO_RUNTIME_REGIONS,
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
