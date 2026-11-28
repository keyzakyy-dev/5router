//! Emits `providerModels.js` / `services/provider.js` lookups for
//! `tests/compat/provider-models-crosscheck.mjs`.
//!
//! Every provider id and model id is re-derived by the crosscheck from the live
//! JS registry, so this table only names the ids — never the expected answers.

use provider_models_core::*;
use serde_json::{json, Value};

fn row(alias: &str, model: &str) -> Value {
    let id = json!(model);
    json!({
        "targetFormat": model_target_format(alias, &id),
        "supportedFormats": model_supported_formats(alias, &id),
        "type": model_type(alias, &id),
        "params": model_params(alias, &id),
        "strip": model_strip(alias, &id),
        "quotaFamily": model_quota_family(alias, &id),
        "valid": is_valid_model(alias, &id, &[]),
        "name": find_model_name(alias, &id),
    })
}

fn main() {
    let aliases = ["cc", "kr", "oc", "ocg", "ocz", "cx", "ag", "gc", "if", "qd"];
    let models = [
        "claude-sonnet-4.5",
        "claude-sonnet-4-5",
        "gpt-5.4",
        "gemini-3-pro",
        "grok-4",
        "deepseek-v4-pro",
        "qwen3-max",
        "minimax-m3",
        "muse-spark-1",
        "claude-3(high)",
        "unknown-model",
    ];

    let mut lookups = Vec::new();
    for alias in aliases {
        for model in models {
            lookups.push(json!({
                "alias": alias,
                "model": model,
                "row": row(alias, model),
            }));
        }
    }

    // Upstream-id resolution, including tier and suffix plumbing.
    let upstream: Vec<Value> = [
        ("cc", "claude-sonnet-4.5", None),
        ("cx", "gpt-5.4-review", None),
        ("ag", "gemini-4-hydrogen(high)", None),
        (
            "ag",
            "gemini-4-hydrogen",
            Some(json!({"thinking": {"budget_tokens": 20000}})),
        ),
        (
            "ag",
            "gemini-4-hydrogen",
            Some(json!({"thinking": {"budget_tokens": 1000}})),
        ),
        (
            "ag",
            "gemini-4-hydrogen",
            Some(json!({"reasoning_effort": "xhigh"})),
        ),
        (
            "gc",
            "unknown",
            Some(json!({"output_config": {"effort": "max"}})),
        ),
    ]
    .iter()
    .map(|(alias, model, body)| {
        json!({
            "alias": alias,
            "model": model,
            "body": body,
            "upstreamId": model_upstream_id(alias, &json!(model), body.as_ref()),
        })
    })
    .collect();

    // Provider-level rules.
    let providers: Vec<Value> = [
        "cc",
        "kr",
        "oc",
        "ocg",
        "cx",
        "ag",
        "gemini",
        "kiro",
        "claude",
        "openai-compatible-chat-abc",
        "openai-compatible-responses-abc",
        "anthropic-compatible-xyz",
        "opencode-go",
        "unknown-provider",
    ]
    .iter()
    .map(|p| {
        json!({
            "id": p,
            "alias": provider_id_to_alias(p),
            "targetFormat": target_format(p, None),
            "targetFormatResponses": target_format(
                p,
                Some(&json!({"providerSpecificData": {"apiType": "responses"}})),
            ),
            "transportClaude": resolve_transport(p, "claude"),
            "transportOpenAI": resolve_transport(p, "openai"),
            "defaultModel": default_model(p),
        })
    })
    .collect();

    let bodies: Vec<Value> = [
        json!({"messages": []}),
        json!({"messages": [{"role": "user"}]}),
        json!({"messages": [{"role": "assistant"}]}),
        json!({"contents": [{"role": "user"}]}),
        json!({"messages": [{"role": "user"}], "reasoning_effort": "high"}),
        json!({"messages": [{"role": "user"}], "thinking": {"type": "enabled"}}),
        json!({"messages": [{"role": "user"}], "thinking": {"type": "disabled"}}),
    ]
    .iter()
    .map(|b| {
        json!({
            "lastUser": is_last_message_from_user(b),
            "hasThinking": has_thinking_config(b),
        })
    })
    .collect();

    let out = json!({
        "lookups": lookups,
        "upstreamIds": upstream,
        "providers": providers,
        "bodyRules": bodies,
    });
    println!("{}", serde_json::to_string(&out).expect("serialisable"));
}
