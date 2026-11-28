use serde_json::{json, Map, Value};

use crate::{get_capabilities_for_model, get_thinking_levels};
use schema_translator::concerns::thinking::{
    budget_to_level, effort_to_budget, effort_to_thinking_level,
};
use schema_translator::concerns::thinking_unified::{
    extract_thinking, parse_suffix, ThinkingConfig, ThinkingMode, ThinkingOverride,
};

const NATIVE_ONLY_FORMATS: &[&str] = &[
    "gemini-level",
    "gemini-budget",
    "claude-budget",
    "claude-adaptive",
    "kiro",
];

fn provider_string(provider: Option<&str>) -> &str {
    provider.unwrap_or("")
}

fn resolve_format(target_format: &str, model: &str, provider: Option<&str>) -> String {
    if target_format == "commandcode" {
        return "commandcode".to_string();
    }
    if let Some(provider) = provider {
        if let Some(config) = provider_registry::provider_config(provider) {
            if let Some(fmt) = config
                .get("transports")
                .and_then(Value::as_array)
                .and_then(|ts| {
                    ts.iter()
                        .find(|t| t.get("format").and_then(Value::as_str) == Some(target_format))
                })
                .and_then(|t| t.get("thinkingFormat"))
                .and_then(Value::as_str)
            {
                return fmt.to_string();
            }
            if let Some(fmt) = config.get("thinkingFormat").and_then(Value::as_str) {
                return fmt.to_string();
            }
        }
    }

    let caps = get_capabilities_for_model(provider, model);
    if target_format == "antigravity" {
        match caps.thinking_format.as_deref() {
            Some("claude-adaptive") => return "gemini-level".to_string(),
            Some("claude-budget") => return "gemini-budget".to_string(),
            _ => {}
        }
    }
    let openai_wire = target_format == "openai" || target_format == "openai-responses";
    if let Some(fmt) = caps.thinking_format {
        if !(openai_wire && NATIVE_ONLY_FORMATS.contains(&fmt.as_str())) {
            return fmt;
        }
    }
    match target_format {
        "openai" | "openai-responses" | "openai-response" | "codex" => "openai".to_string(),
        "claude" => "claude-budget".to_string(),
        "gemini" | "gemini-cli" | "vertex" | "antigravity" => "gemini-budget".to_string(),
        "kiro" => "kiro".to_string(),
        "commandcode" => "commandcode".to_string(),
        _ => "openai".to_string(),
    }
}

fn config_from_override(override_: &ThinkingOverride) -> ThinkingConfig {
    match override_ {
        ThinkingOverride::None => ThinkingConfig {
            mode: ThinkingMode::None,
            budget: None,
            level: None,
            display: None,
        },
        ThinkingOverride::Auto => ThinkingConfig {
            mode: ThinkingMode::Auto,
            budget: None,
            level: None,
            display: None,
        },
        ThinkingOverride::Budget(budget) => ThinkingConfig {
            mode: ThinkingMode::Budget,
            budget: Some(*budget),
            level: None,
            display: None,
        },
        ThinkingOverride::Level(level) => ThinkingConfig {
            mode: ThinkingMode::Level,
            budget: None,
            level: Some(level.clone()),
            display: None,
        },
    }
}

fn config_level(cfg: &ThinkingConfig) -> Option<String> {
    match cfg.mode {
        ThinkingMode::Level => cfg.level.clone(),
        ThinkingMode::Budget => cfg
            .budget
            .and_then(|budget| budget_to_level(&json!(budget)).map(str::to_string))
            .or_else(|| Some("medium".to_string())),
        ThinkingMode::Auto => Some("auto".to_string()),
        ThinkingMode::None => None,
    }
}

fn to_budget(cfg: &ThinkingConfig, range: Option<(i64, i64)>) -> Option<f64> {
    let mut budget = match cfg.mode {
        ThinkingMode::Budget => cfg.budget,
        ThinkingMode::Level => cfg
            .level
            .as_ref()
            .and_then(|level| effort_to_budget(&Value::String(level.clone())))
            .map(|budget| budget as f64),
        ThinkingMode::Auto => return Some(-1.0),
        ThinkingMode::None => None,
    }?;
    if !budget.is_finite() {
        return None;
    }
    if let Some((min, max)) = range {
        if budget < min as f64 {
            budget = min as f64;
        }
        if budget > max as f64 {
            budget = max as f64;
        }
    }
    Some(budget)
}

fn normalize_openai_level(level: String, supported: Option<&[String]>) -> String {
    if level != "max" && level != "ultra" {
        return level;
    }
    if supported.is_some_and(|levels| levels.iter().any(|entry| entry == &level)) {
        return level;
    }
    if level == "ultra" && supported.is_some_and(|levels| levels.iter().any(|entry| entry == "max"))
    {
        return "max".to_string();
    }
    "xhigh".to_string()
}

fn gemini_level(cfg: &ThinkingConfig, supported: Option<&[String]>) -> String {
    let raw = match cfg.mode {
        ThinkingMode::Auto => "high".to_string(),
        _ => config_level(cfg).unwrap_or_else(|| "high".to_string()),
    }
    .to_lowercase();
    let level = if raw == "ultra" {
        "max".to_string()
    } else {
        raw
    };
    if let Some(levels) = supported.filter(|levels| !levels.is_empty()) {
        if levels.iter().any(|entry| entry == &level) {
            return level;
        }
        if level == "max" && levels.iter().any(|entry| entry == "xhigh") {
            return "xhigh".to_string();
        }
        if (level == "max" || level == "xhigh") && levels.iter().any(|entry| entry == "high") {
            return "high".to_string();
        }
    }
    effort_to_thinking_level(&Value::String(level))
}

fn kimi_effort(cfg: &ThinkingConfig) -> Option<String> {
    let level = config_level(cfg)?;
    match level.as_str() {
        "auto" => Some("high".to_string()),
        "minimal" => Some("low".to_string()),
        "xhigh" => Some("max".to_string()),
        "low" | "medium" | "high" | "max" => Some(level),
        _ => None,
    }
}

fn gemini_budget_output_floor(budget: f64) -> i64 {
    if budget == -1.0 || !budget.is_finite() {
        32_768
    } else if budget <= 1024.0 {
        8192
    } else if budget <= 8192.0 {
        16_384
    } else if budget <= 24_576.0 {
        32_768
    } else {
        65_535
    }
}

fn gemini_level_output_floor(level: &str) -> i64 {
    match level {
        "minimal" => 4096,
        "low" => 8192,
        "medium" => 16_384,
        "high" => 65_535,
        _ => 65_535,
    }
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

fn generation_config(body: &mut Map<String, Value>) -> &mut Map<String, Value> {
    let root = if body.get("request").is_some_and(Value::is_object) {
        body.get_mut("request").unwrap().as_object_mut().unwrap()
    } else {
        body
    };
    if !root.get("generationConfig").is_some_and(Value::is_object) {
        root.insert("generationConfig".to_string(), Value::Object(Map::new()));
    }
    root.get_mut("generationConfig")
        .and_then(Value::as_object_mut)
        .unwrap()
}

fn set_gemini_thinking(body: &mut Map<String, Value>, config: Map<String, Value>) {
    generation_config(body).insert("thinkingConfig".to_string(), Value::Object(config));
}

fn ensure_gemini_output_floor(body: &mut Map<String, Value>, floor: i64, max_output: i64) {
    let target = floor.min(max_output);
    let generation = generation_config(body);
    let current = generation
        .get("maxOutputTokens")
        .and_then(Value::as_f64)
        .unwrap_or(f64::NAN);
    if !current.is_finite() || current < target as f64 {
        generation.insert("maxOutputTokens".to_string(), json!(target));
    }
}

fn strip_all(body: &mut Map<String, Value>) {
    for key in [
        "thinking",
        "reasoning_effort",
        "reasoning",
        "thinkingConfig",
        "enable_thinking",
        "thinking_budget",
        "output_config",
    ] {
        body.shift_remove(key);
    }
    if let Some(generation) = body
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
    {
        generation.shift_remove("thinkingConfig");
    }
    if let Some(generation) = body
        .get_mut("request")
        .and_then(Value::as_object_mut)
        .and_then(|request| request.get_mut("generationConfig"))
        .and_then(Value::as_object_mut)
    {
        generation.shift_remove("thinkingConfig");
    }
    if let Some(params) = body.get_mut("params").and_then(Value::as_object_mut) {
        params.shift_remove("reasoning_effort");
        params.shift_remove("thinking");
    }
}

fn thinking_object(kind: &str, budget: Option<f64>, display: Option<&str>) -> Value {
    let mut map = Map::new();
    map.insert("type".into(), Value::String(kind.to_string()));
    if let Some(budget) = budget {
        map.insert("budget_tokens".into(), number(budget));
    }
    if let Some(display) = display {
        map.insert("display".into(), Value::String(display.to_string()));
    }
    Value::Object(map)
}

struct ApplyFormatOptions<'a> {
    supported: Option<&'a [String]>,
    display: Option<&'a str>,
    model: &'a str,
    budget_passthrough: bool,
}

fn apply_format(
    fmt: &str,
    body: &mut Map<String, Value>,
    cfg: &ThinkingConfig,
    caps: &crate::ModelCapabilities,
    opts: ApplyFormatOptions<'_>,
) {
    let supported = opts.supported;
    let display = opts.display;
    let model = opts.model;
    let budget_passthrough = opts.budget_passthrough;
    let none = cfg.mode == ThinkingMode::None;
    let can_disable = caps.thinking_can_disable;
    let eff = if none && !can_disable {
        ThinkingConfig {
            mode: ThinkingMode::Level,
            budget: None,
            level: Some("minimal".to_string()),
            display: None,
        }
    } else {
        cfg.clone()
    };

    match fmt {
        "openai" => {
            if none && can_disable {
                body.insert("reasoning_effort".into(), json!("none"));
            } else if let Some(level) = config_level(&eff) {
                body.insert(
                    "reasoning_effort".into(),
                    Value::String(normalize_openai_level(level, supported)),
                );
            }
        }
        "openai-responses" => {
            if none && can_disable {
                body.shift_remove("reasoning");
            } else if let Some(level) = config_level(&eff) {
                let mut reasoning = body
                    .get("reasoning")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                reasoning.insert(
                    "effort".into(),
                    Value::String(normalize_openai_level(level, supported)),
                );
                if !reasoning
                    .get("summary")
                    .is_some_and(|summary| !summary.is_null())
                {
                    reasoning.insert("summary".into(), json!("auto"));
                }
                body.insert("reasoning".into(), Value::Object(reasoning));
            }
            body.shift_remove("reasoning_effort");
        }
        "claude-adaptive" => {
            if none && can_disable {
                body.insert("thinking".into(), thinking_object("disabled", None, None));
            } else {
                let level = config_level(&eff);
                let adaptive = can_disable
                    || (display.is_some()
                        && level.as_deref() != Some("minimal")
                        && model.to_ascii_lowercase().contains("claude"));
                if adaptive {
                    body.insert(
                        "thinking".into(),
                        thinking_object("adaptive", None, display),
                    );
                } else {
                    body.shift_remove("thinking");
                }
                let effort = match level.as_deref() {
                    Some("auto") => "high",
                    Some("minimal") => "low",
                    Some("xhigh")
                        if !supported.is_some_and(|levels| levels.iter().any(|l| l == "xhigh")) =>
                    {
                        "high"
                    }
                    Some(level) => level,
                    None => "",
                };
                body.insert("output_config".into(), json!({"effort": effort}));
            }
        }
        "claude-budget" => {
            if none && can_disable {
                body.insert("thinking".into(), thinking_object("disabled", None, None));
            } else {
                let budget = to_budget(&eff, caps.thinking_range);
                let thinking = if budget == Some(-1.0) {
                    thinking_object("enabled", None, display)
                } else {
                    thinking_object("enabled", Some(budget.unwrap_or(0.0).max(8192.0)), display)
                };
                body.insert("thinking".into(), thinking);
            }
        }
        "gemini-level" => {
            let mut level = if none {
                "minimal".to_string()
            } else {
                gemini_level(&eff, supported)
            };
            if let Some(levels) = supported.filter(|levels| !levels.is_empty()) {
                if !levels.iter().any(|candidate| candidate == &level) {
                    if let Some(lowest) = levels.iter().find(|level| level.as_str() != "none") {
                        level = lowest.clone();
                    }
                }
            }
            let mut config = Map::new();
            config.insert("thinkingLevel".into(), Value::String(level.clone()));
            config.insert("includeThoughts".into(), Value::Bool(level != "minimal"));
            set_gemini_thinking(body, config);
            ensure_gemini_output_floor(body, gemini_level_output_floor(&level), caps.max_output);
        }
        "gemini-budget" => {
            if none && can_disable {
                let mut config = Map::new();
                config.insert("thinkingBudget".into(), json!(0));
                config.insert("includeThoughts".into(), Value::Bool(false));
                set_gemini_thinking(body, config);
            } else {
                let budget = to_budget(&eff, caps.thinking_range).unwrap_or(-1.0);
                let mut config = Map::new();
                config.insert("thinkingBudget".into(), number(budget));
                config.insert("includeThoughts".into(), Value::Bool(true));
                set_gemini_thinking(body, config);
                ensure_gemini_output_floor(
                    body,
                    gemini_budget_output_floor(budget),
                    caps.max_output,
                );
            }
        }
        "zai" => {
            if none && can_disable {
                body.insert("enable_thinking".into(), Value::Bool(false));
                body.shift_remove("thinking");
            } else {
                body.insert("thinking".into(), thinking_object("enabled", None, None));
                if caps.thinking_effort_supported {
                    let level = config_level(&eff).unwrap_or_default();
                    let wire = if level == "low" || level == "minimal" {
                        "low"
                    } else if level == "high" || level == "medium" {
                        "high"
                    } else {
                        "max"
                    };
                    body.insert("reasoning_effort".into(), json!(wire));
                }
            }
        }
        "qwen" => {
            if none && can_disable {
                body.insert("enable_thinking".into(), Value::Bool(false));
            } else {
                body.insert("enable_thinking".into(), Value::Bool(true));
                if let Some(budget) =
                    to_budget(&eff, caps.thinking_range).filter(|budget| *budget > 0.0)
                {
                    body.insert("thinking_budget".into(), number(budget));
                }
            }
        }
        "deepseek" => {
            if none && can_disable {
                body.insert("thinking".into(), thinking_object("disabled", None, None));
            } else {
                let budget = (budget_passthrough
                    && cfg.mode == ThinkingMode::Budget
                    && cfg
                        .budget
                        .is_some_and(|budget| budget.is_finite() && budget > 0.0))
                .then(|| cfg.budget.unwrap());
                body.insert("thinking".into(), thinking_object("enabled", budget, None));
                let level = config_level(&eff);
                let mut wire = if matches!(level.as_deref(), Some("xhigh" | "max")) {
                    "max"
                } else if matches!(level.as_deref(), Some("low" | "minimal"))
                    && supported.is_some_and(|levels| levels.iter().any(|level| level == "low"))
                {
                    "low"
                } else {
                    "high"
                };
                if wire == "max"
                    && supported.is_some_and(|levels| !levels.iter().any(|level| level == "max"))
                {
                    wire = "high";
                }
                body.insert("reasoning_effort".into(), json!(wire));
            }
        }
        "kimi" => {
            if none && can_disable {
                body.insert("thinking".into(), thinking_object("disabled", None, None));
            } else if let Some(effort) = kimi_effort(&eff) {
                body.insert("reasoning_effort".into(), Value::String(effort));
            }
        }
        "minimax" => {
            body.insert(
                "thinking".into(),
                thinking_object(
                    if none && can_disable {
                        "disabled"
                    } else {
                        "adaptive"
                    },
                    None,
                    None,
                ),
            );
        }
        "hunyuan" => {
            if none && can_disable {
                body.insert("thinking".into(), thinking_object("disabled", None, None));
            } else {
                let budget = to_budget(&eff, caps.thinking_range);
                let thinking = if budget == Some(-1.0) {
                    thinking_object("enabled", None, None)
                } else {
                    thinking_object("enabled", Some(budget.unwrap_or(0.0).max(8192.0)), None)
                };
                body.insert("thinking".into(), thinking);
            }
        }
        "step" => {
            if !(none && can_disable) {
                if let Some(level) = config_level(&eff) {
                    let wire = if level == "xhigh" || level == "max" {
                        "high"
                    } else {
                        &level
                    };
                    body.insert("reasoning_effort".into(), Value::String(wire.to_string()));
                }
            }
        }
        "nous" => {
            if !(none && can_disable) {
                let level = if eff.mode == ThinkingMode::Auto {
                    Some("medium".to_string())
                } else {
                    config_level(&eff)
                };
                let mut reasoning = Map::new();
                reasoning.insert("enabled".into(), Value::Bool(true));
                if let Some(level) = level {
                    reasoning.insert("effort".into(), Value::String(level));
                }
                body.insert("reasoning".into(), Value::Object(reasoning));
            }
        }
        "tokenrouter" => {
            if !none && eff.mode != ThinkingMode::Auto {
                if let Some(level) = config_level(&eff) {
                    body.insert("reasoning_effort".into(), Value::String(level));
                }
            }
        }
        "kiro" => {}
        "commandcode" => {
            if !body.get("params").is_some_and(Value::is_object) {
                body.insert("params".into(), Value::Object(Map::new()));
            }
            let params = body
                .get_mut("params")
                .and_then(Value::as_object_mut)
                .unwrap();
            if none && can_disable {
                params.shift_remove("reasoning_effort");
            } else if let Some(raw) = config_level(&eff) {
                let level = match raw.as_str() {
                    "auto" => "high",
                    "minimal" => "low",
                    _ => raw.as_str(),
                };
                if ["off", "low", "medium", "high", "xhigh", "max"].contains(&level) {
                    params.insert("reasoning_effort".into(), Value::String(level.to_string()));
                }
            }
        }
        _ => {}
    }
}

/// Apply unified thinking configuration in place. Returns same mutable body.
pub fn apply_thinking<'a>(
    target_format: &str,
    model: &Value,
    body: &'a mut Value,
    provider: Option<&str>,
    intent: Option<&ThinkingConfig>,
) -> &'a mut Value {
    let Some(map) = body.as_object_mut() else {
        return body;
    };
    let parsed = parse_suffix(model);
    let clean_model = parsed.clean_model.as_str().unwrap_or("");
    let cfg = parsed
        .override_
        .as_ref()
        .map(config_from_override)
        .or_else(|| intent.cloned())
        .or_else(|| extract_thinking(&Value::Object(map.clone())));
    let caps = get_capabilities_for_model(provider, clean_model);
    if !caps.reasoning {
        strip_all(map);
        return body;
    }
    let Some(cfg) = cfg else {
        return body;
    };

    let fmt = resolve_format(target_format, clean_model, provider);
    let supported = get_thinking_levels(provider, clean_model);
    let display = map
        .get("thinking")
        .and_then(|thinking| thinking.get("display"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| intent.and_then(|config| config.display.clone()));
    strip_all(map);
    apply_format(
        &fmt,
        map,
        &cfg,
        &caps,
        ApplyFormatOptions {
            supported: supported.as_deref(),
            display: display.as_deref(),
            model: clean_model,
            budget_passthrough: provider_string(provider).starts_with("openai-compatible-"),
        },
    );
    body
}

/// Expose source's private `resolveFormat` for parity tests and callers selecting a transport.
pub fn resolve_thinking_format(target_format: &str, model: &str, provider: Option<&str>) -> String {
    resolve_format(target_format, model, provider)
}
