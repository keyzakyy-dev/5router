use serde_json::Value;

use crate::{get_capabilities_for_model, match_pattern};

const BASE: &[&str] = &["none", "low", "medium", "high"];
const OPENAI: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];
const BUDGET_X: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
const GEMINI: &[&str] = &["minimal", "low", "medium", "high"];
const ON_OFF: &[&str] = &["none", "thinking"];
const LEVEL_MAX: &[&str] = &["none", "low", "medium", "high", "max"];
const HI_MAX: &[&str] = &["none", "high", "max"];
const CODEX_56: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
const CLAUDE_NO_XHIGH: &[&str] = &["none", "low", "medium", "high", "max"];
const AG_CLAUDE_55: &[&str] = &["low", "medium", "high", "max"];
const COMMANDCODE: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];

const PATTERNS: &[(&str, Option<&str>, &[&str])] = &[
    ("*gemini-4-neon*", None, &["low", "medium", "high", "xhigh"]),
    (
        "*gemini-4-hydrogen*",
        None,
        &["low", "medium", "high", "xhigh"],
    ),
    ("*gemini-4*", None, &["low", "medium", "high"]),
    ("*claude*sonnet-5-5*", Some("antigravity"), AG_CLAUDE_55),
    ("*claude*sonnet-5.5*", Some("antigravity"), AG_CLAUDE_55),
    ("*claude*opus-5-5*", Some("antigravity"), AG_CLAUDE_55),
    ("*claude*opus-5.5*", Some("antigravity"), AG_CLAUDE_55),
    ("*claude*4.6*", None, CLAUDE_NO_XHIGH),
    ("*claude*4-6*", None, CLAUDE_NO_XHIGH),
    ("*gpt-6*", Some("codex"), CODEX_56),
    (
        "*gpt-5.6-sol*",
        Some("codex"),
        &[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ],
    ),
    (
        "*gpt-5.6-terra*",
        Some("codex"),
        &[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ],
    ),
    ("*gpt-5.6-luna*", Some("codex"), CODEX_56),
    ("*codex*", None, &["low", "medium", "high", "xhigh"]),
    (
        "*mimo*v2.6*",
        Some("opencode"),
        &["none", "minimal", "low", "medium", "high", "xhigh", "max"],
    ),
    (
        "*mimo*v2.6*",
        None,
        &["none", "low", "medium", "high", "xhigh"],
    ),
    (
        "*mimo*v2.5-pro*",
        None,
        &["none", "low", "medium", "high", "xhigh"],
    ),
    (
        "deepseek-v4-pro",
        Some("codebuddy-cn"),
        &["low", "high", "xhigh"],
    ),
    (
        "deepseek-v4.1-flash",
        Some("codebuddy-cn"),
        &["low", "high", "max"],
    ),
    ("*deepseek-v4.1-flash-free*", None, &["low", "high", "max"]),
    (
        "*deepseek-v4.*",
        None,
        &["none", "low", "medium", "high", "xhigh", "max"],
    ),
    ("glm-5.3", Some("codebuddy-cn"), &["low", "high", "max"]),
    (
        "glm-5.3-flash",
        Some("codebuddy-cn"),
        &["low", "high", "max"],
    ),
    ("glm-5.2", Some("codebuddy-cn"), &["high", "xhigh"]),
    (
        "kimi-k2.8-preview",
        Some("codebuddy-cn"),
        &["low", "medium", "high"],
    ),
    ("hy3", Some("codebuddy-cn"), &["low", "high"]),
    ("hy4-preview", Some("codebuddy-cn"), &["high"]),
    (
        "deepseek-v4*",
        Some("codebuddy-intl"),
        &["low", "high", "xhigh"],
    ),
    (
        "MiniMax-M3.1*",
        Some("minimax-code"),
        &["low", "medium", "high", "xhigh", "max"],
    ),
    ("MiniMax-M3", Some("minimax-code"), &["none", "high"]),
    (
        "MiniMax-M3.1*",
        Some("minimax-code-global"),
        &["low", "medium", "high", "xhigh", "max"],
    ),
    ("MiniMax-M3", Some("minimax-code-global"), &["none", "high"]),
];

fn kiro_effort_path(model: &str) -> Option<&'static str> {
    schema_translator::concerns::kiro_constants::resolve_kiro_effort_path(&Value::String(
        model.to_string(),
    ))
}

fn format_levels(fmt: Option<&str>) -> &'static [&'static str] {
    match fmt {
        Some("openai") => OPENAI,
        Some("claude-adaptive" | "claude-budget") => BUDGET_X,
        Some("gemini-level") => GEMINI,
        Some("gemini-budget" | "qwen" | "hunyuan" | "step" | "nous") => BASE,
        Some("zai" | "minimax") => ON_OFF,
        Some("kimi") => LEVEL_MAX,
        Some("deepseek") => HI_MAX,
        Some("commandcode") => COMMANDCODE,
        _ => BASE,
    }
}

fn is_openai_compatible(provider: &str) -> bool {
    provider.starts_with("openai-compatible-")
}

fn openai_max_effort_model(model: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"(?i)(?:^|/)gpt-(?:5\.6|6)(?:[.-]|$)").unwrap())
        .is_match(model)
}

/// Return valid thinking levels for model, or `None` when model has no reasoning.
pub fn get_thinking_levels(provider: Option<&str>, model: &str) -> Option<Vec<String>> {
    let normalized_provider = if provider == Some("ag") {
        Some("antigravity")
    } else {
        provider
    };
    if normalized_provider == Some("kiro") && kiro_effort_path(model).is_none() {
        return None;
    }

    let caps = get_capabilities_for_model(normalized_provider, model);
    if !caps.reasoning {
        return None;
    }

    // The JS strips only a trailing suffix; retain the remaining spelling and whitespace.
    let base_id = model
        .rfind('(')
        .filter(|&i| model.ends_with(')') && !model[i + 1..model.len() - 1].contains(['(', ')']))
        .map(|i| model[..i].trim_end().to_string())
        .unwrap_or_else(|| model.to_string());

    let model_levels = if normalized_provider == Some("codex") {
        provider_registry::models_for("cx")
            .and_then(|list| list.as_array().cloned())
            .and_then(|list| {
                list.into_iter()
                    .find(|entry| entry.get("id").and_then(Value::as_str) == Some(base_id.as_str()))
            })
            .and_then(|entry| {
                entry
                    .get("thinkingLevels")
                    .and_then(Value::as_array)
                    .cloned()
            })
            .map(|levels| {
                levels
                    .into_iter()
                    .filter_map(|level| level.as_str().map(str::to_string))
                    .collect()
            })
    } else {
        None
    };

    let hit = PATTERNS.iter().find(|(pattern, provider, _)| {
        provider.is_none_or(|p| Some(p) == normalized_provider) && match_pattern(pattern, model)
    });
    let default_levels = model_levels
        .or_else(|| hit.map(|(_, _, levels)| levels.iter().map(|s| (*s).to_string()).collect()))
        .or_else(|| {
            (normalized_provider.is_some_and(is_openai_compatible)
                && openai_max_effort_model(&base_id))
            .then(|| CODEX_56.iter().map(|s| (*s).to_string()).collect())
        })
        .unwrap_or_else(|| {
            format_levels(caps.thinking_format.as_deref())
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });

    if caps.thinking_can_disable {
        Some(default_levels)
    } else {
        Some(
            default_levels
                .into_iter()
                .filter(|level| level != "none")
                .collect(),
        )
    }
}
