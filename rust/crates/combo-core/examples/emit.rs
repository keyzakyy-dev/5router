//! Emits `combo.js` / `systemoneRouter.js` / `accountFallback.js` results for
//! `tests/compat/combo-core-crosscheck.mjs`.

use std::collections::BTreeSet;
use std::io::Read;

use combo_core::rotation::RotationDecision;
use combo_core::sticky::{
    build_choice_criteria, extract_prompt_state, order_models_by_choice,
    parse_system_one_route_answer,
};
use combo_core::{
    append_user_turn, apply_error_state, build_judge_prompt, detect_required_capabilities,
    extract_panel_text, flatten_tool_history, format_retry_after, get_earliest_model_lock_until,
    is_model_lock_active, normalize_sticky_limit, reorder_by_capabilities, ComboRotation,
    FusionTuning,
};
use serde_json::{json, Value};

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let mut rotation = ComboRotation::new();
    let mut results: Vec<Value> = Vec::with_capacity(cases.len());

    for case in &cases {
        let kind = case["kind"].as_str().unwrap_or("");
        let out = match kind {
            "requiredCaps" => {
                let caps: BTreeSet<&str> = detect_required_capabilities(&case["body"]);
                json!(caps.iter().collect::<Vec<_>>())
            }
            "reorder" => {
                let models: Vec<String> = case["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let caps: BTreeSet<&'static str> = case["required"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).map(hard_cap).collect())
                    .unwrap_or_default();
                json!(reorder_by_capabilities(&models, &caps))
            }
            "rotate" => {
                let models: Vec<String> = case["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let rotated = rotation.rotate(
                    &models,
                    case["comboName"].as_str(),
                    case["strategy"].as_str().unwrap_or("fallback"),
                    case.get("stickyLimit").unwrap_or(&json!(1)),
                );
                json!(rotated)
            }
            "stickyLimit" => json!(normalize_sticky_limit(
                case.get("value").unwrap_or(&Value::Null)
            )),
            "promptState" => json!(extract_prompt_state(
                &case["body"],
                case.get("maxChars")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
            )),
            "choiceCriteria" => {
                let models = case["models"].as_array().cloned().unwrap_or_default();
                json!(build_choice_criteria(&models))
            }
            "parseRoute" => json!(parse_system_one_route_answer(&case["json"])),
            "orderByChoice" => {
                let models = case["models"].as_array().cloned().unwrap_or_default();
                json!(order_models_by_choice(&models, &case["result"]))
            }
            "flatten" => json!(flatten_tool_history(&case["messages"])),
            "panelText" => json!(extract_panel_text(&case["json"])),
            "appendUserTurn" => json!(append_user_turn(
                &case["body"],
                case["text"].as_str().unwrap_or("")
            )),
            "judgePrompt" => {
                let answers: Vec<(String, String)> = case["answers"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|x| {
                                (
                                    x["model"].as_str().unwrap_or("").to_string(),
                                    x["text"].as_str().unwrap_or("").to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                json!(build_judge_prompt(&answers))
            }
            "fusionTuning" => {
                let tuning = FusionTuning::merge(case.get("tuning"));
                json!({
                    "minPanel": tuning.min_panel,
                    "stragglerGraceMs": tuning.straggler_grace_ms,
                    "panelHardTimeoutMs": tuning.panel_hard_timeout_ms,
                })
            }
            "retryAfter" => json!(format_retry_after(
                case.get("until"),
                case["nowMs"].as_i64().unwrap_or(0)
            )),
            "modelLockActive" => json!(is_model_lock_active(
                &case["connection"],
                case["model"].as_str(),
                case["nowMs"].as_i64().unwrap_or(0)
            )),
            "earliestLock" => json!(get_earliest_model_lock_until(
                &case["connection"],
                case["nowMs"].as_i64().unwrap_or(0)
            )),
            "applyErrorState" => json!(apply_error_state(
                &case["account"],
                case["status"].as_u64().unwrap_or(0) as u16,
                case["errorText"].as_str(),
                case["nowMs"].as_i64().unwrap_or(0)
            )),
            _ => Value::Null,
        };
        results.push(out);
    }

    let _ = RotationDecision {
        models: Vec::new(),
        next_index: 0,
        next_consecutive_use_count: 0,
    };
    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}

fn hard_cap(name: &str) -> &'static str {
    match name {
        "vision" => "vision",
        "pdf" => "pdf",
        "audioInput" => "audioInput",
        "videoInput" => "videoInput",
        _ => "vision",
    }
}
