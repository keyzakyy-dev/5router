//! Port of the pure half of `open-sse/services/combo.js` and
//! `open-sse/services/accountFallback.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `detectRequiredCapabilities(body)` | [`detect_required_capabilities`] |
//! | `reorderByCapabilities(models, required)` | [`reorder_by_capabilities`] |
//! | `getRotatedModels` + `comboRotationState` | [`ComboRotation::rotate`] |
//! | `normalizeStickyLimit` | [`normalize_sticky_limit`] |
//! | `isZeroContentResponse` | `utils_core::combo_helpers::is_zero_content_response` |
//! | `flattenToolHistory` | [`flatten_tool_history`] |
//! | `extractPanelText` | [`extract_panel_text`] |
//! | `appendUserTurn` | [`append_user_turn`] |
//! | `buildJudgePrompt` | [`build_judge_prompt`] |
//! | `FUSION_DEFAULTS` | [`FusionTuning`] |
//! | `buildChoiceCriteria` / `parseSystemOneRouteAnswer` / `orderModelsByChoice` | [`build_choice_criteria`], [`parse_system_one_route_answer`], [`order_models_by_choice`] |
//! | `extractPromptState` | [`extract_prompt_state`] |
//! | `comboSessionModelStore` (+TTL, prune) | [`StickyComboStore`] |
//! | `getQuotaCooldown`, `checkFallbackError` | `config_core::error_rules` |
//! | `formatRetryAfter`, `getUnavailableUntil`, model locks | [`format_retry_after`], [`get_unavailable_until`], [`ModelLocks`] |
//!
//! Orchestration (`handleComboChat`, `handleFusionChat`) is **not** here: it drives
//! HTTP responses, so it lives with the server's chat route. This crate holds only
//! what a crosscheck can compare against Node without a network.

use std::collections::{BTreeMap, VecDeque};

use capabilities_core::get_capabilities_for_model;
use serde_json::{json, Value};

pub mod account;
pub mod empty_failover;
pub mod rotation;
pub mod sticky;

pub use account::{
    apply_error_state, build_clear_model_locks_update, build_model_lock_update,
    filter_available_accounts, format_retry_after, get_earliest_model_lock_until,
    get_earliest_rate_limited_until, get_model_lock_key, get_unavailable_until,
    is_account_unavailable, is_model_lock_active, reset_account_state, MODEL_LOCK_ALL,
    MODEL_LOCK_PREFIX,
};
pub use rotation::{
    detect_required_capabilities, normalize_sticky_limit, reorder_by_capabilities, ComboRotation,
    RotationDecision, HARD_CAPS,
};
pub use sticky::{
    build_choice_criteria, extract_prompt_state, order_models_by_choice,
    parse_system_one_route_answer, StickyComboStore, StickyEntry, MAX_STICKY_SESSIONS,
    STICKY_SESSION_TTL_MS,
};

/// `TOOL_CALL_PREFIX` / `TOOL_RESULT_PREFIX`.
const TOOL_CALL_PREFIX: &str = "[Called tools: ";
const TOOL_RESULT_PREFIX: &str = "[Tool result: ";

/// `FUSION_DEFAULTS`, overridable per combo by `fusionTuning`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FusionTuning {
    pub min_panel: usize,
    pub straggler_grace_ms: u64,
    pub panel_hard_timeout_ms: u64,
}

impl Default for FusionTuning {
    fn default() -> Self {
        FusionTuning {
            min_panel: 2,
            straggler_grace_ms: 8_000,
            panel_hard_timeout_ms: 90_000,
        }
    }
}

impl FusionTuning {
    /// `{ ...FUSION_DEFAULTS, ...(tuning || {}) }` for the three tunable fields.
    pub fn merge(tuning: Option<&Value>) -> Self {
        let mut out = FusionTuning::default();
        let Some(t) = tuning.filter(|t| t.is_object()) else {
            return out;
        };
        if let Some(v) = t.get("minPanel").and_then(js_usize) {
            out.min_panel = v;
        }
        if let Some(v) = t.get("stragglerGraceMs").and_then(js_u64) {
            out.straggler_grace_ms = v;
        }
        if let Some(v) = t.get("panelHardTimeoutMs").and_then(js_u64) {
            out.panel_hard_timeout_ms = v;
        }
        out
    }
}

fn js_u64(v: &Value) -> Option<u64> {
    let n = v.as_f64()?;
    if !n.is_finite() || n < 0.0 {
        return None;
    }
    Some(n as u64)
}

fn js_usize(v: &Value) -> Option<usize> {
    js_u64(v).map(|n| n as usize)
}

/// `extractTextContent(msg.content)` from `translator/formats/gemini.js`, which
/// joins text blocks with `""`.
pub fn extract_text(content: &Value) -> String {
    schema_translator::concerns::gemini_format::extract_text_content(content, "")
}

/// `flattenToolHistory(messages)` — tool turns become prose so panel models keep
/// the context without emitting tool calls.
pub fn flatten_tool_history(messages: &Value) -> Value {
    let Some(items) = messages.as_array() else {
        return messages.clone();
    };
    let out: Vec<Value> = items
        .iter()
        .filter(|m| !m.is_null())
        .map(flatten_one)
        .collect();
    Value::Array(out)
}

fn flatten_one(msg: &Value) -> Value {
    let Some(obj) = msg.as_object() else {
        return msg.clone();
    };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("");

    if role == "tool" || role == "function" {
        let text = extract_text(obj.get("content").unwrap_or(&Value::Null));
        let text = if text.is_empty() {
            // `String(msg.content ?? "")` — JS `String()` of a non-string value.
            js_string(obj.get("content").unwrap_or(&Value::Null))
        } else {
            text
        };
        return json!({"role": "assistant", "content": format!("{TOOL_RESULT_PREFIX}{text}]")});
    }

    if role == "assistant" {
        if let Some(calls) = obj.get("tool_calls").and_then(Value::as_array) {
            let names: Vec<&str> = calls
                .iter()
                .map(|c| {
                    c.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(Value::as_str)
                        .or_else(|| c.get("name").and_then(Value::as_str))
                        .unwrap_or("tool")
                })
                .collect();
            let mut rest = obj.clone();
            rest.remove("tool_calls");
            let base = {
                let t = extract_text(rest.get("content").unwrap_or(&Value::Null));
                if t.is_empty() {
                    rest.get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                } else {
                    t
                }
            };
            let sep = if base.is_empty() { "" } else { "\n" };
            rest.insert(
                "content".into(),
                Value::String(format!(
                    "{base}{sep}{TOOL_CALL_PREFIX}{}]",
                    names.join(", ")
                )),
            );
            return Value::Object(rest);
        }
    }

    if let Some(blocks) = obj.get("content").and_then(Value::as_array) {
        let has_tool_use = blocks
            .iter()
            .any(|c| c.get("type").and_then(Value::as_str) == Some("tool_use"));
        let has_tool_result = blocks
            .iter()
            .any(|c| c.get("type").and_then(Value::as_str) == Some("tool_result"));
        if has_tool_use || has_tool_result {
            let mut text_parts: Vec<String> = Vec::new();
            let mut tool_names: Vec<String> = Vec::new();
            let mut tool_results: Vec<String> = Vec::new();
            for block in blocks {
                let ty = block.get("type").and_then(Value::as_str).unwrap_or("");
                match ty {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(Value::as_str) {
                            if !t.is_empty() {
                                text_parts.push(t.to_string());
                            }
                        }
                    }
                    "tool_use" => tool_names.push(
                        block
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("tool")
                            .to_string(),
                    ),
                    "tool_result" => {
                        let inner = block.get("content").unwrap_or(&Value::Null);
                        let t = extract_text(inner);
                        tool_results.push(if t.is_empty() { js_string(inner) } else { t });
                    }
                    _ => {}
                }
            }
            let mut rest = obj.clone();
            rest.remove("content");
            let mut new_content = text_parts.join("\n");
            if !tool_names.is_empty() {
                let sep = if new_content.is_empty() { "" } else { "\n" };
                new_content = format!(
                    "{new_content}{sep}{TOOL_CALL_PREFIX}{}]",
                    tool_names.join(", ")
                );
            }
            if !tool_results.is_empty() {
                let sep = if new_content.is_empty() { "" } else { "\n" };
                new_content = format!(
                    "{new_content}{sep}{TOOL_RESULT_PREFIX}{}]",
                    tool_results.join("\n")
                );
            }
            rest.insert("content".into(), Value::String(new_content));
            return Value::Object(rest);
        }
    }

    msg.clone()
}

/// `String(value)` for the shapes a message body holds.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// `extractPanelText(json)` — assistant text from any of the four completion
/// shapes the panel models may return.
pub fn extract_panel_text(json: &Value) -> String {
    if !json.is_object() {
        return String::new();
    }

    if let Some(choice) = json
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    {
        let msg = choice
            .get("message")
            .or_else(|| choice.get("delta"))
            .unwrap_or(&Value::Null);
        let t = extract_text(msg.get("content").unwrap_or(&Value::Null));
        if !t.trim().is_empty() {
            return t;
        }
        if let Some(t) = choice.get("text").and_then(Value::as_str) {
            if !t.trim().is_empty() {
                return t.to_string();
            }
        }
    }

    let claude = extract_text(json.get("content").unwrap_or(&Value::Null));
    if !claude.trim().is_empty() {
        return claude;
    }

    if let Some(parts) = json
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
        .and_then(|c| c.get("content"))
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        let t: String = parts
            .iter()
            .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
            .collect();
        if !t.trim().is_empty() {
            return t;
        }
    }

    if let Some(output) = json.get("output").and_then(Value::as_array) {
        let t: String = output
            .iter()
            .flat_map(|o| {
                o.get("content")
                    .and_then(Value::as_array)
                    .map(|c| {
                        c.iter()
                            .map(|c| c.get("text").and_then(Value::as_str).unwrap_or(""))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
            })
            .collect();
        if !t.trim().is_empty() {
            return t;
        }
    }

    String::new()
}

/// `appendUserTurn(body, text)` — appends to whichever message array the request
/// format uses, preserving everything else.
pub fn append_user_turn(body: &Value, text: &str) -> Value {
    let mut next = body.as_object().cloned().unwrap_or_default();
    if let Some(messages) = body.get("messages").and_then(Value::as_array) {
        let mut list = messages.clone();
        list.push(json!({"role": "user", "content": text}));
        next.insert("messages".into(), Value::Array(list));
    } else if let Some(input) = body.get("input").and_then(Value::as_array) {
        let mut list = input.clone();
        list.push(json!({"role": "user", "content": text}));
        next.insert("input".into(), Value::Array(list));
    } else if let Some(contents) = body.get("contents").and_then(Value::as_array) {
        let mut list = contents.clone();
        list.push(json!({"role": "user", "parts": [{"text": text}]}));
        next.insert("contents".into(), Value::Array(list));
    } else {
        next.insert(
            "messages".into(),
            json!([{"role": "user", "content": text}]),
        );
    }
    Value::Object(next)
}

/// `buildJudgePrompt(answers)` — sources anonymized so the judge weighs substance.
pub fn build_judge_prompt(answers: &[(String, String)]) -> String {
    let panel = answers
        .iter()
        .enumerate()
        .map(|(i, (_, text))| format!("[Source {}]\n{}", i + 1, text))
        .collect::<Vec<_>>()
        .join("\n\n");

    [
        format!(
            "You are the JUDGE in a model-fusion panel. {} expert models independently answered the user's most recent request. Their responses are below, anonymized by source.",
            answers.len()
        ),
        String::new(),
        "Do NOT mention that multiple models were used, and do NOT refer to the sources. Produce ONE authoritative final answer addressed directly to the user.".to_string(),
        String::new(),
        "First, internally analyze the panel along these dimensions: consensus (points most sources agree on — treat as higher-confidence), contradictions (where they disagree — resolve with your own judgment), partial coverage, unique insights only one source surfaced, and blind spots every source missed. Then write the best possible final answer grounded in that analysis — more complete and correct than any single response, with no filler.".to_string(),
        String::new(),
        "=== PANEL RESPONSES ===".to_string(),
        panel,
        "=== END PANEL RESPONSES ===".to_string(),
        String::new(),
        "Now write the final answer to the user's original request.".to_string(),
    ]
    .join("\n")
}

/// `isNoRetryFinish(reason)` — `NO_RETRY_EMPTY_FINISH` is exactly
/// `{content_filter}`; a legitimately-empty generation must not be retried.
pub fn is_no_retry_finish(finish_reason: Option<&str>) -> bool {
    match finish_reason {
        Some(reason) => reason.to_lowercase() == schema_translator::OPENAI_FINISH_CONTENT_FILTER,
        None => false,
    }
}

/// Unknown provider/model keys survive as `""` provider, as `split("/")` allows.
pub(crate) fn split_model(model_str: &str) -> (String, String) {
    match model_str.find('/') {
        Some(0) | None => (String::new(), model_str.to_string()),
        Some(idx) => (
            model_str[..idx].to_string(),
            model_str[idx + 1..].to_string(),
        ),
    }
}

pub(crate) fn caps_for(model_str: &str) -> capabilities_core::ModelCapabilities {
    let (provider, model) = split_model(model_str);
    get_capabilities_for_model(Some(provider.as_str()), &model)
}

/// Keeps `BTreeMap` in the public surface for callers assembling criteria.
pub type CriteriaMap = BTreeMap<String, Value>;

/// Ordered model list used by every rotation helper.
pub type Models = VecDeque<String>;

#[cfg(test)]
mod tests;
