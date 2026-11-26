//! Port of `open-sse/config/kiroConstants.js` (ADR-080).
//!
//! The Kiro-specific model/thinking layer: synthetic `-agentic` / `-thinking`
//! suffixes, the Anthropic-id → Kiro-alias fold, the thinking budget a request
//! asks for, and the native effort fields GPT/Claude models accept.
//!
//! Lives in `schema-translator::concerns` rather than `config-core` because it
//! calls [`super::thinking_unified::extract_thinking`] and
//! [`super::thinking_unified::parse_suffix`], and `schema-translator` already
//! depends on `config-core` — the reverse edge would be a cycle. The two large
//! literals are read from the generated file, per ADR-029/ADR-062: a literal
//! enters Rust only by being read out of the JS module Node actually runs.

use serde_json::{json, Map, Value};

use super::thinking::effort_to_budget;
use super::thinking_unified::{extract_thinking, parse_suffix, ThinkingMode, ThinkingOverride};

/// `KIRO_AGENTIC_SUFFIX`.
pub const KIRO_AGENTIC_SUFFIX: &str = "-agentic";
/// `KIRO_THINKING_SUFFIX`.
pub const KIRO_THINKING_SUFFIX: &str = "-thinking";
/// `KIRO_TOOL_NAME_MAX_LENGTH`.
pub const KIRO_TOOL_NAME_MAX_LENGTH: usize = 64;
/// `KIRO_TOOL_DESCRIPTION_MAX_LENGTH`.
pub const KIRO_TOOL_DESCRIPTION_MAX_LENGTH: usize = 10237;
/// `KIRO_TOOL_ID_MAX_LENGTH`.
pub const KIRO_TOOL_ID_MAX_LENGTH: usize = 64;
/// `KIRO_ENDPOINT_FALLBACK_STATUSES` — `{401, 403, 404}`.
pub const KIRO_ENDPOINT_FALLBACK_STATUSES: [i64; 3] = [401, 403, 404];
/// `KIRO_RUNTIME_REGIONS` — `{"us-east-1", "eu-central-1"}`.
pub const KIRO_RUNTIME_REGIONS: [&str; 2] = ["us-east-1", "eu-central-1"];
/// `KIRO_THINKING_BUDGET_DEFAULT`.
pub const KIRO_THINKING_BUDGET_DEFAULT: i64 = 16000;

pub use config_core::literals_generated::{
    KIRO_AGENTIC_SYSTEM_PROMPT, KIRO_CODEWHISPERER_TARGET, KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID,
    KIRO_DEFAULT_PROFILE_ARN_SOCIAL,
};

/// `KIRO_DEFAULT_PROFILE_ARN` — the back-compat alias for the Builder ID entry.
pub const KIRO_DEFAULT_PROFILE_ARN: &str = KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID;

/// `resolveDefaultProfileArn(authMethod)`.
pub fn resolve_default_profile_arn(auth_method: Option<&str>) -> &'static str {
    let social = matches!(auth_method, Some("google") | Some("github"));
    if social {
        KIRO_DEFAULT_PROFILE_ARN_SOCIAL
    } else {
        KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID
    }
}

/// `normalizeKiroUpstreamModelId(model)`.
///
/// A non-string or empty model comes back **unchanged**. Otherwise the id is
/// lowercased and any `-\d{8}$` snapshot suffix is stripped before the
/// keyword lookup; an id none of the keywords match also comes back unchanged
/// (the original, not the lowercased form).
pub fn normalize_kiro_upstream_model_id(model: &Value) -> Value {
    let Some(model) = model.as_str() else {
        return model.clone();
    };
    if model.is_empty() {
        return Value::String(model.to_string());
    }

    let lowered = strip_snapshot_suffix(&model.to_lowercase());
    let id = lowered.as_str();

    if id.contains("sonnet") {
        return alias(if id.contains("5.5") || id.contains("5-5") {
            "claude-sonnet-5.5"
        } else if id.contains("4.6") || id.contains("4-6") {
            "claude-sonnet-4.6"
        } else if id.contains("sonnet-5") || id.contains("sonnet.5") {
            "claude-sonnet-5"
        } else if id.contains("4.5") || id.contains("4-5") {
            "claude-sonnet-4.5"
        } else if id.contains("sonnet-4") || id.contains("sonnet.4") {
            "claude-sonnet-4"
        } else {
            "claude-sonnet-4.5"
        });
    }
    if id.contains("fable") {
        return alias("claude-fable-5");
    }
    if id.contains("opus") {
        return alias(if id.contains("5.5") || id.contains("5-5") {
            "claude-opus-5.5"
        } else if id.contains("opus-5") || id.contains("opus.5") || id.contains("opus 5") {
            "claude-opus-5"
        } else if id.contains("4.8") || id.contains("4-8") {
            "claude-opus-4.8"
        } else if id.contains("4.7") || id.contains("4-7") {
            "claude-opus-4.7"
        } else if id.contains("4.5") || id.contains("4-5") {
            "claude-opus-4.5"
        } else {
            "claude-opus-4.6"
        });
    }
    if id.contains("haiku") {
        return alias(if id.contains("5.5") || id.contains("5-5") {
            "claude-haiku-5.5"
        } else {
            "claude-haiku-4.5"
        });
    }
    if id == "auto" {
        return alias("auto");
    }
    if id.contains("deepseek") {
        return alias("deepseek-3.2");
    }
    if id.contains("glm") {
        return alias("glm-5");
    }
    if id.contains("minimax") {
        return alias(if id.contains("2.5") || id.contains("2-5") {
            "minimax-m2.5"
        } else {
            "minimax-m2.1"
        });
    }
    if id.contains("qwen") {
        return alias("qwen3-coder-next");
    }
    if id.contains("kimi") {
        return alias("kimi-k3");
    }
    if id.contains("gpt") {
        if id.contains("terra") {
            return alias("gpt-5.6-terra");
        }
        if id.contains("luna") {
            return alias("gpt-5.6-luna");
        }
        if id.contains("sol") || id.contains("5.6") || id.contains("5-6") {
            return alias("gpt-5.6-sol");
        }
        // A `gpt` id with no tier keyword keeps the **original** spelling.
        return Value::String(model.to_string());
    }
    Value::String(model.to_string())
}

fn alias(value: &str) -> Value {
    Value::String(value.to_string())
}

/// `model.toLowerCase().replace(/-\d{8}$/, "")`.
fn strip_snapshot_suffix(lowered: &str) -> String {
    let bytes = lowered.as_bytes();
    if lowered.len() >= 9 && bytes[bytes.len() - 9] == b'-' {
        let digits = &lowered[lowered.len() - 8..];
        if digits.bytes().all(|b| b.is_ascii_digit()) {
            return lowered[..lowered.len() - 9].to_string();
        }
    }
    lowered.to_string()
}

/// `resolveKiroModelIntent(model)` — `{ model, upstream, agentic, thinking,
/// thinkingOverride }`, in that key order.
pub fn resolve_kiro_model_intent(model: &Value) -> Value {
    let parsed = parse_suffix(model);
    let resolved = resolve_kiro_model(&parsed.clean_model);
    let mut out = Map::new();
    out.insert("model".into(), parsed.clean_model);
    for (key, value) in resolved.as_object().expect("object").clone() {
        out.insert(key, value);
    }
    out.insert(
        "thinkingOverride".into(),
        override_to_json(parsed.override_.as_ref()),
    );
    Value::Object(out)
}

/// `{mode: …}` / `{mode: "level", level}` / `{mode: "budget", budget}`.
fn override_to_json(override_: Option<&ThinkingOverride>) -> Value {
    match override_ {
        None => Value::Null,
        Some(ThinkingOverride::None) => json!({"mode": "none"}),
        Some(ThinkingOverride::Auto) => json!({"mode": "auto"}),
        Some(ThinkingOverride::Level(level)) => json!({"mode": "level", "level": level}),
        Some(ThinkingOverride::Budget(budget)) => json!({"mode": "budget", "budget": budget}),
    }
}

/// `applyKiroThinkingOverride(body, override)` — never mutates the caller's body.
pub fn apply_kiro_thinking_override(body: &Value, override_: Option<&ThinkingOverride>) -> Value {
    let Some(override_) = override_ else {
        return body.clone();
    };

    let mut next = match body {
        Value::Object(map) => map.clone(),
        // `{ ...body }` on a non-object spreads nothing, so the result is `{}`
        // plus whatever the branch writes.
        _ => Map::new(),
    };

    if *override_ == ThinkingOverride::Budget(0.0) {
        // handled below; this arm only exists to keep the match exhaustive
    }

    match override_ {
        ThinkingOverride::Budget(budget) => {
            // `delete` keeps the remaining keys in place; `Map::remove` would not.
            next.shift_remove("output_config");
            next.shift_remove("reasoning_effort");
            next.shift_remove("reasoning");
            next.insert(
                "thinking".into(),
                json!({"type": "enabled", "budget_tokens": budget}),
            );
            Value::Object(next)
        }
        other => {
            let effort = match other {
                ThinkingOverride::Level(level) => Value::String(level.clone()),
                ThinkingOverride::None => json!("none"),
                ThinkingOverride::Auto => json!("auto"),
                ThinkingOverride::Budget(_) => unreachable!("handled above"),
            };
            let mut output_config = match body.get("output_config") {
                Some(Value::Object(map)) if js_truthy(&Value::Object(map.clone())) => map.clone(),
                Some(value) if js_truthy(value) => match value {
                    Value::Object(map) => map.clone(),
                    _ => Map::new(),
                },
                _ => Map::new(),
            };
            output_config.insert("effort".into(), effort);
            next.insert("output_config".into(), Value::Object(output_config));
            Value::Object(next)
        }
    }
}

/// `resolveKiroThinkingBudget(body, headers, model)` — `None` is the source's
/// `null` ("thinking disabled, inject nothing").
pub fn resolve_kiro_thinking_budget(
    body: &Value,
    headers: Option<&Value>,
    model: Option<&Value>,
) -> Option<i64> {
    if let Some(cfg) = extract_thinking(body) {
        return match cfg.mode {
            ThinkingMode::None => None,
            ThinkingMode::Level => match cfg.level.as_deref() {
                Some("disabled") => None,
                Some(level) => Some(
                    effort_to_budget(&Value::String(level.to_string()))
                        .unwrap_or(KIRO_THINKING_BUDGET_DEFAULT),
                ),
                // A level mode always carries a level from `extract_thinking`.
                None => Some(KIRO_THINKING_BUDGET_DEFAULT),
            },
            ThinkingMode::Budget => Some(cfg.budget.unwrap_or(0.0) as i64),
            ThinkingMode::Auto => Some(KIRO_THINKING_BUDGET_DEFAULT),
        };
    }

    if let Some(headers) = headers {
        if let Some(beta) = pick_header(Some(headers), "anthropic-beta") {
            if beta.to_lowercase().contains("interleaved-thinking") {
                return Some(KIRO_THINKING_BUDGET_DEFAULT);
            }
        }
    }

    if contains_thinking_mode_tag(body) {
        return Some(KIRO_THINKING_BUDGET_DEFAULT);
    }

    if let Some(model) = model.and_then(Value::as_str).filter(|m| !m.is_empty()) {
        let lowered = model.to_lowercase();
        if lowered.contains("thinking") || lowered.contains("-reason") {
            return Some(KIRO_THINKING_BUDGET_DEFAULT);
        }
    }

    None
}

/// `isThinkingEnabled(body, headers, model)`.
pub fn is_thinking_enabled(body: &Value, headers: Option<&Value>, model: Option<&Value>) -> bool {
    resolve_kiro_thinking_budget(body, headers, model).is_some()
}

/// `{ major, minor }`, `minor: None` for a missing second number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaudeVersion {
    pub major: u32,
    pub minor: Option<u32>,
}

/// `parseClaudeVersion(model)`.
///
/// `/(?:^|[/.])claude(?:[/.][a-z]+)*[/.](\d+)(?:[/.](\d+))?(?:[/.]|$)/` after
/// `-` → `.` and lowercasing. Hand-rolled rather than pulled in as a regex
/// because the shape is a fixed sequence of segments.
pub fn parse_claude_version(model: &Value) -> Option<ClaudeVersion> {
    let model = model.as_str()?;
    let normalized = model.to_lowercase().replace('-', ".");
    let segments: Vec<&str> = normalized.split('/').collect();

    for (index, segment) in segments.iter().enumerate() {
        // The segment must start with `claude`, either at the very beginning of
        // its dotted run or after a `.`.
        for (pos, candidate) in split_dotted(segment) {
            if candidate != "claude" {
                continue;
            }
            // Skip any run of alphabetic `.`-separated words after `claude`.
            let mut cursor = pos + 1;
            while segments
                .get(index)
                .map(|s| s.split('.').nth(cursor).is_some_and(is_ascii_words))
                .unwrap_or(false)
            {
                cursor += 1;
            }
            let words: Vec<&str> = segment.split('.').collect();
            let Some(major_text) = words.get(cursor) else {
                continue;
            };
            let Ok(major) = major_text.parse::<u32>() else {
                continue;
            };
            let minor = words
                .get(cursor + 1)
                .filter(|text| text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u32>().ok());
            return Some(ClaudeVersion { major, minor });
        }
    }
    None
}

fn split_dotted(segment: &str) -> Vec<(usize, &str)> {
    segment.split('.').enumerate().collect()
}

fn is_ascii_words(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_alphabetic())
}

/// `kiroModelLacksXhigh(model)` — 4.x up to 4.6 caps at `high`; anything
/// unparseable is conservative too.
fn kiro_model_lacks_xhigh(model: Option<&Value>) -> bool {
    match model.and_then(parse_claude_version) {
        None => true,
        Some(v) => v.major == 4 && v.minor.is_some_and(|minor| minor <= 6),
    }
}

/// The `output_config.effort ?? reasoning_effort ?? reasoning.effort` triple,
/// then the string-only guard.
fn raw_effort(body: &Value) -> Option<String> {
    let effort = body
        .get("output_config")
        .and_then(|c| c.get("effort"))
        .filter(|v| *v != &Value::Null)
        .or_else(|| body.get("reasoning_effort").filter(|v| *v != &Value::Null))
        .or_else(|| match body.get("reasoning") {
            Some(Value::Object(reasoning)) => reasoning.get("effort"),
            _ => None,
        });
    effort.and_then(Value::as_str).map(str::to_string)
}

/// `extractKiroEffortLevel(body, model)`.
pub fn extract_kiro_effort_level(body: &Value, model: Option<&Value>) -> Option<String> {
    let normalized = raw_effort(body)?.to_lowercase();
    if normalized == "none" || normalized == "off" || normalized == "disabled" {
        return None;
    }
    if normalized == "xhigh" {
        return Some(if kiro_model_lacks_xhigh(model) {
            "high".to_string()
        } else {
            "xhigh".to_string()
        });
    }
    if normalized == "max" {
        return Some("max".to_string());
    }
    if matches!(normalized.as_str(), "low" | "medium" | "high") {
        return Some(normalized);
    }
    None
}

/// `extractKiroGptEffortLevel(body)` — `max` becomes `xhigh`, `none` is dropped.
fn extract_kiro_gpt_effort_level(body: &Value) -> Option<String> {
    let normalized = raw_effort(body)?.to_lowercase();
    if normalized == "max" {
        return Some("xhigh".to_string());
    }
    if matches!(normalized.as_str(), "low" | "medium" | "high" | "xhigh") {
        return Some(normalized);
    }
    None
}

/// `buildKiroAdditionalModelRequestFields(body, effortPath, model)`.
pub fn build_kiro_additional_model_request_fields(
    body: &Value,
    effort_path: &str,
    model: Option<&Value>,
) -> Option<Value> {
    let effort = if effort_path == "reasoning" {
        extract_kiro_gpt_effort_level(body)
    } else {
        extract_kiro_effort_level(body, model)
    }?;
    if effort_path == "reasoning" {
        return Some(json!({"reasoning": {"effort": effort}}));
    }
    Some(json!({
        "thinking": {"type": "adaptive", "display": "summarized"},
        "output_config": {"effort": effort},
    }))
}

/// `resolveKiroEffortPath(model)`.
pub fn resolve_kiro_effort_path(model: &Value) -> Option<&'static str> {
    let model = model.as_str()?;
    let normalized = model.to_lowercase().replace('-', ".");
    if is_gpt_5_6(&normalized) {
        return Some("reasoning");
    }
    if !normalized.contains("claude") {
        return None;
    }
    let v = parse_claude_version(&Value::String(model.to_string()))?;
    // The source returns `null` when this predicate is TRUE — legacy ids
    // (3.x, 4.5 and earlier, and date-suffixed 4.5 snapshots) reject
    // `additionalModelRequestFields`. Everything newer opts in.
    let legacy = v.major < 4
        || (v.major == 4
            && (v.minor.is_none()
                || v.minor.is_some_and(|minor| minor <= 5)
                || v.minor.is_some_and(|minor| minor >= 1000)));
    if legacy {
        None
    } else {
        Some("output_config")
    }
}

/// `/(?:^|[/.])gpt[/.]5[/.]6(?:[/.]|$)/` on a `-`→`.` normalized id.
fn is_gpt_5_6(normalized: &str) -> bool {
    let bytes = normalized.as_bytes();
    let needle = "gpt.5.6";
    let mut start = 0;
    while let Some(found) = normalized[start..].find(needle) {
        let at = start + found;
        let boundary_before = at == 0 || matches!(bytes[at - 1], b'/' | b'.');
        let after = at + needle.len();
        let boundary_after = after == bytes.len() || matches!(bytes[after], b'/' | b'.');
        if boundary_before && boundary_after {
            return true;
        }
        start = at + 1;
    }
    false
}

/// `supportsKiroAdditionalModelRequestFields(model)`.
pub fn supports_kiro_additional_model_request_fields(model: &Value) -> bool {
    resolve_kiro_effort_path(model).is_some()
}

/// `usesKiroNativeGptEffort(body, model)`.
pub fn uses_kiro_native_gpt_effort(body: &Value, model: &Value) -> bool {
    resolve_kiro_effort_path(model) == Some("reasoning")
        && extract_kiro_gpt_effort_level(body).is_some()
}

/// `buildKiroAdditionalModelRequestFieldsForModel(body, model)`.
pub fn build_kiro_additional_model_request_fields_for_model(
    body: &Value,
    model: &Value,
) -> Option<Value> {
    let path = resolve_kiro_effort_path(model)?;
    build_kiro_additional_model_request_fields(body, path, Some(model))
}

/// `isAgenticModel(model)`.
pub fn is_agentic_model(model: &Value) -> bool {
    model
        .as_str()
        .is_some_and(|m| m.ends_with(KIRO_AGENTIC_SUFFIX))
}

/// `stripAgenticSuffix(model)`.
pub fn strip_agentic_suffix(model: &Value) -> Value {
    if !is_agentic_model(model) {
        return model.clone();
    }
    let text = model.as_str().expect("checked by is_agentic_model");
    Value::String(text[..text.len() - KIRO_AGENTIC_SUFFIX.len()].to_string())
}

/// `isThinkingModel(model)`.
pub fn is_thinking_model(model: &Value) -> bool {
    model
        .as_str()
        .is_some_and(|m| m.ends_with(KIRO_THINKING_SUFFIX))
}

/// `stripThinkingSuffix(model)`.
pub fn strip_thinking_suffix(model: &Value) -> Value {
    if !is_thinking_model(model) {
        return model.clone();
    }
    let text = model.as_str().expect("checked by is_thinking_model");
    Value::String(text[..text.len() - KIRO_THINKING_SUFFIX.len()].to_string())
}

/// `resolveKiroModel(model)` — `{ upstream, agentic, thinking }`.
pub fn resolve_kiro_model(model: &Value) -> Value {
    let mut upstream = model.clone();
    let mut agentic = false;
    let mut thinking = false;
    if is_agentic_model(&upstream) {
        agentic = true;
        upstream = strip_agentic_suffix(&upstream);
    }
    if is_thinking_model(&upstream) {
        thinking = true;
        upstream = strip_thinking_suffix(&upstream);
    }
    json!({
        "upstream": normalize_kiro_upstream_model_id(&upstream),
        "agentic": agentic,
        "thinking": thinking,
    })
}

/// `buildThinkingSystemPrefix(budget)`.
///
/// `Math.max(1, Math.min(32000, Number(budget) || DEFAULT))` — a falsy or NaN
/// budget takes the default; the result is always inside `1..=32000`.
pub fn build_thinking_system_prefix(budget: Option<&Value>) -> String {
    let parsed = match budget {
        Some(value) => js_to_number(value),
        None => f64::NAN,
    };
    let effective = if parsed.is_nan() || parsed == 0.0 {
        KIRO_THINKING_BUDGET_DEFAULT as f64
    } else {
        parsed
    };
    let clamped = effective.clamp(1.0, 32000.0);
    // A template literal renders the number with JS `Number#toString`, so a
    // fractional budget keeps its fraction (`2.7` stays `"2.7"`) — truncating
    // to an integer here would silently change the prompt.
    let rendered = serde_json::Number::from_f64(clamped)
        .map(|number| js_number_core::js_number_to_string(&number))
        .unwrap_or_else(|| clamped.to_string());
    format!(
        "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>{rendered}</max_thinking_length>"
    )
}

/// `pickHeader(headers, name)` — case-insensitive, and a `Headers` object's
/// `get` is honoured when present (a JSON value cannot be one, so only the
/// plain-object walk applies here).
fn pick_header(headers: Option<&Value>, name: &str) -> Option<String> {
    let headers = headers?;
    let lowered = name.to_lowercase();
    let map = headers.as_object()?;
    for (key, value) in map {
        if key.to_lowercase() == lowered {
            return value.as_str().map(str::to_string);
        }
    }
    None
}

/// `containsThinkingModeTag(body)`.
fn contains_thinking_mode_tag(body: &Value) -> bool {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for msg in messages {
        if !js_truthy(msg) {
            continue;
        }
        let role = msg.get("role").and_then(Value::as_str);
        if role != Some("system") && role != Some("user") {
            continue;
        }
        match msg.get("content") {
            Some(Value::String(text)) => {
                if contains_tag_in_text(text) {
                    return true;
                }
            }
            Some(Value::Array(parts)) => {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        if contains_tag_in_text(text) {
                            return true;
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(system) = body.get("system").and_then(Value::as_str) {
        if contains_tag_in_text(system) {
            return true;
        }
    }
    false
}

fn contains_tag_in_text(text: &str) -> bool {
    if text.is_empty() || !text.contains("<thinking_mode>") {
        return false;
    }
    text.contains("<thinking_mode>enabled</thinking_mode>")
        || text.contains("<thinking_mode>interleaved</thinking_mode>")
}

/// `Number(value)` for the values a request body can carry.
fn js_to_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else {
                trimmed.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_anthropic_fold_is_keyword_based_and_keeps_unknown_ids() {
        let cases = [
            ("claude-sonnet-4-5-20250929", "claude-sonnet-4.5"),
            ("claude-sonnet-5-5", "claude-sonnet-5.5"),
            ("claude-opus-4-8", "claude-opus-4.8"),
            ("claude-opus", "claude-opus-4.6"),
            ("claude-haiku", "claude-haiku-4.5"),
            ("AUTO", "auto"),
            ("deepseek-v4", "deepseek-3.2"),
            ("minimax-m2", "minimax-m2.1"),
            ("gpt-5.6-sol", "gpt-5.6-sol"),
            // A `gpt` id with no tier keyword keeps its ORIGINAL spelling.
            ("GPT-5.5", "GPT-5.5"),
            // No keyword at all: unchanged, original spelling.
            ("My-Model", "My-Model"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                normalize_kiro_upstream_model_id(&json!(input)),
                json!(expected),
                "{input}"
            );
        }
        assert_eq!(normalize_kiro_upstream_model_id(&json!(5)), json!(5));
        assert_eq!(normalize_kiro_upstream_model_id(&Value::Null), Value::Null);
    }

    #[test]
    fn a_snapshot_suffix_is_stripped_before_the_lookup() {
        // Without the strip this would still hit the `4.5` branch; the real
        // test is that the digits never reach a `4-5`-style match by accident.
        assert_eq!(
            strip_snapshot_suffix("claude-opus-4-6-20250101"),
            "claude-opus-4-6"
        );
        assert_eq!(
            strip_snapshot_suffix("claude-opus-4-6-2025"),
            "claude-opus-4-6-2025"
        );
        assert_eq!(strip_snapshot_suffix("a-12345678"), "a");
    }

    #[test]
    fn version_parsing_handles_the_sources_shapes() {
        let v = |m: &str| parse_claude_version(&json!(m));
        assert_eq!(
            v("claude-opus-4.6"),
            Some(ClaudeVersion {
                major: 4,
                minor: Some(6)
            })
        );
        assert_eq!(
            v("claude-sonnet-5"),
            Some(ClaudeVersion {
                major: 5,
                minor: None
            })
        );
        assert_eq!(
            v("openai/claude-opus-4.7"),
            Some(ClaudeVersion {
                major: 4,
                minor: Some(7)
            })
        );
        assert_eq!(
            v("claude-3-5-sonnet"),
            Some(ClaudeVersion {
                major: 3,
                minor: Some(5)
            })
        );
        assert_eq!(v("claude"), None);
        assert_eq!(v("gemini-3"), None);
        assert_eq!(parse_claude_version(&json!(5)), None);
    }

    #[test]
    fn the_effort_path_is_null_for_legacy_ids_and_set_for_current_ones() {
        let path = |m: &str| resolve_kiro_effort_path(&json!(m));
        // GPT 5.6 uses the reasoning path; other GPTs have none.
        assert_eq!(path("gpt-5.6"), Some("reasoning"));
        assert_eq!(path("openai/gpt-5.6-sol"), Some("reasoning"));
        assert_eq!(path("gpt-5.5"), None);
        // Legacy Claude rejects the fields; 4.6 onward accepts them.
        assert_eq!(path("claude-3-5-sonnet"), None);
        assert_eq!(path("claude-opus-4.5"), None);
        assert_eq!(path("claude-opus-4.6"), Some("output_config"));
        assert_eq!(path("claude-sonnet-5"), Some("output_config"));
        // A date-suffixed 4.5 snapshot is treated as legacy via the minor>=1000
        // rule even after the 8-digit strip.
        assert_eq!(path("claude-sonnet-4-5-20250929"), None);
        assert_eq!(path("unknown"), None);
    }

    #[test]
    fn xhigh_is_downgraded_only_for_models_that_lack_it() {
        let level =
            |body: Value, model: &str| extract_kiro_effort_level(&body, Some(&json!(model)));
        assert_eq!(
            level(
                json!({"output_config": {"effort": "xhigh"}}),
                "claude-opus-4.6"
            ),
            Some("high".into())
        );
        assert_eq!(
            level(
                json!({"output_config": {"effort": "xhigh"}}),
                "claude-opus-4.7"
            ),
            Some("xhigh".into())
        );
        // An unparseable model is conservative.
        assert_eq!(
            level(json!({"output_config": {"effort": "xhigh"}}), "unknown"),
            Some("high".into())
        );
        // `max` passes through; the disabling words and unknown levels do not.
        assert_eq!(
            level(json!({"output_config": {"effort": "MAX"}}), "m"),
            Some("max".into())
        );
        for off in ["none", "off", "disabled", "bogus"] {
            assert_eq!(
                level(json!({"output_config": {"effort": off}}), "m"),
                None,
                "{off}"
            );
        }
    }

    #[test]
    fn the_gpt_path_maps_max_to_xhigh_and_drops_none() {
        let fields = |body: Value| {
            build_kiro_additional_model_request_fields_for_model(&body, &json!("gpt-5.6"))
        };
        assert_eq!(
            fields(json!({"output_config": {"effort": "max"}})),
            Some(json!({"reasoning": {"effort": "xhigh"}}))
        );
        assert_eq!(fields(json!({"output_config": {"effort": "none"}})), None);
        assert_eq!(fields(json!({})), None);
    }

    #[test]
    fn the_claude_path_emits_both_thinking_and_output_config() {
        let fields = |body: Value| {
            build_kiro_additional_model_request_fields_for_model(&body, &json!("claude-opus-4.7"))
        };
        assert_eq!(
            fields(json!({"reasoning_effort": "high"})),
            Some(json!({
                "thinking": {"type": "adaptive", "display": "summarized"},
                "output_config": {"effort": "high"},
            }))
        );
    }

    #[test]
    fn suffixes_strip_in_agentic_then_thinking_order() {
        let resolved = resolve_kiro_model(&json!("claude-sonnet-4.5-thinking-agentic"));
        assert_eq!(resolved["upstream"], json!("claude-sonnet-4.5"));
        assert_eq!(resolved["agentic"], json!(true));
        assert_eq!(resolved["thinking"], json!(true));

        // A non-string is passed through by every suffix helper.
        for helper in [is_agentic_model(&json!(5)), is_thinking_model(&Value::Null)] {
            assert!(!helper);
        }
        assert_eq!(strip_agentic_suffix(&json!("plain")), json!("plain"));
    }

    #[test]
    fn the_thinking_prefix_clamps_and_keeps_fractions() {
        let prefix = |budget: Value| build_thinking_system_prefix(Some(&budget));
        assert_eq!(
            prefix(json!(0)),
            "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>16000</max_thinking_length>"
        );
        assert_eq!(
            prefix(json!(-5)),
            "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>1</max_thinking_length>"
        );
        assert_eq!(
            prefix(json!(99999)),
            "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>32000</max_thinking_length>"
        );
        // A template literal renders 2.7 with its fraction.
        assert_eq!(
            prefix(json!(2.7)),
            "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>2.7</max_thinking_length>"
        );
        assert_eq!(
            prefix(json!("abc")),
            "<thinking_mode>enabled</thinking_mode>\n<max_thinking_length>16000</max_thinking_length>"
        );
    }

    #[test]
    fn the_thinking_budget_reads_every_client_shape() {
        let budget = |body: Value| resolve_kiro_thinking_budget(&body, None, None);
        assert_eq!(budget(json!({"output_config": {"effort": "none"}})), None);
        assert_eq!(
            budget(json!({"output_config": {"effort": "high"}})),
            Some(24_576)
        );
        assert_eq!(
            budget(json!({"thinking": {"type": "enabled", "budget_tokens": 4096}})),
            Some(4096)
        );
        assert_eq!(
            budget(json!({"thinking": {"type": "adaptive"}})),
            Some(KIRO_THINKING_BUDGET_DEFAULT)
        );
        assert_eq!(
            budget(json!({"enable_thinking": true, "thinking_budget": 2000})),
            Some(2000)
        );
        // An empty `reasoning_effort` is nullish-wins and then fails the string
        // guard, so nothing is detected.
        assert_eq!(budget(json!({"reasoning_effort": ""})), None);
    }

    #[test]
    fn thinking_tags_only_count_in_system_and_user_turns() {
        let budget = |body: Value| resolve_kiro_thinking_budget(&body, None, None);
        let tag = "<thinking_mode>enabled</thinking_mode>";
        assert_eq!(
            budget(json!({"messages": [{"role": "system", "content": tag}]})),
            Some(KIRO_THINKING_BUDGET_DEFAULT)
        );
        assert_eq!(
            budget(json!({"messages": [{"role": "assistant", "content": tag}]})),
            None
        );
        assert_eq!(
            budget(json!({"system": "<thinking_mode>interleaved</thinking_mode>"})),
            Some(KIRO_THINKING_BUDGET_DEFAULT)
        );
        // A bare opening tag is not enough.
        assert_eq!(budget(json!({"system": "<thinking_mode>"})), None);
    }

    #[test]
    fn the_beta_header_and_model_suffix_also_enable_thinking() {
        let with_beta = resolve_kiro_thinking_budget(
            &json!({}),
            Some(&json!({"Anthropic-Beta": "interleaved-thinking-2025"})),
            None,
        );
        assert_eq!(with_beta, Some(KIRO_THINKING_BUDGET_DEFAULT));

        let by_model = resolve_kiro_thinking_budget(
            &json!({}),
            None,
            Some(&json!("claude-sonnet-4.5-thinking")),
        );
        assert_eq!(by_model, Some(KIRO_THINKING_BUDGET_DEFAULT));
    }

    #[test]
    fn the_budget_override_replaces_thinking_and_drops_the_effort_keys() {
        let out = apply_kiro_thinking_override(
            &json!({"model": "m", "output_config": {"effort": "low"}, "reasoning_effort": "high"}),
            Some(&ThinkingOverride::Budget(4096.0)),
        );
        assert_eq!(
            out,
            json!({"model": "m", "thinking": {"type": "enabled", "budget_tokens": 4096.0}})
        );
    }

    #[test]
    fn the_level_override_merges_into_output_config() {
        let out = apply_kiro_thinking_override(
            &json!({"output_config": {"display": "x"}}),
            Some(&ThinkingOverride::Level("max".into())),
        );
        assert_eq!(
            out["output_config"],
            json!({"display": "x", "effort": "max"})
        );

        // No override at all leaves the body untouched.
        let body = json!({"a": 1});
        assert_eq!(apply_kiro_thinking_override(&body, None), body);
    }

    #[test]
    fn profile_arns_split_between_social_and_builder_id() {
        assert_eq!(
            resolve_default_profile_arn(Some("google")),
            KIRO_DEFAULT_PROFILE_ARN_SOCIAL
        );
        assert_eq!(
            resolve_default_profile_arn(Some("github")),
            KIRO_DEFAULT_PROFILE_ARN_SOCIAL
        );
        assert_eq!(
            resolve_default_profile_arn(Some("builder-id")),
            KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID
        );
        assert_eq!(
            resolve_default_profile_arn(None),
            KIRO_DEFAULT_PROFILE_ARN_BUILDER_ID
        );
    }
}
