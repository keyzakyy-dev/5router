//! Emits `capacityAdapter.js` results for
//! `tests/compat/capacity-adapter-crosscheck.mjs`.
//!
//! Capability lookups are injected from the case (`caps` table), so this example
//! never reads a real registry.

use std::io::Read;

use config_core::capacity_adapter::{
    augment_models_with_capacity_adapter, get_active_adapter_strategy, get_capacity_adapter_config,
    get_capacity_adapter_models, get_capacity_adapter_strategy, strip_history_for_context,
};
use serde_json::{json, Value};

fn caps_from(case: &Value) -> impl Fn(&str, &str) -> Value {
    let table = case.get("caps").cloned().unwrap_or_else(|| json!({}));
    move |provider: &str, model: &str| {
        let full = if provider.is_empty() {
            model.to_string()
        } else {
            format!("{provider}/{model}")
        };
        table.get(&full).cloned().unwrap_or_else(|| json!({}))
    }
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let results: Vec<Value> = cases
        .iter()
        .map(|case| match case.get("kind").and_then(Value::as_str) {
            Some("config") => {
                let entry = get_capacity_adapter_config(
                    case["cap"].as_str().unwrap_or(""),
                    case.get("settings"),
                );
                json!({
                    "enabled": entry.enabled,
                    "roundRobin": entry.round_robin,
                    "models": entry.models,
                })
            }
            Some("models") => json!({"result": get_capacity_adapter_models(case.get("settings"))}),
            Some("strategy") => json!({
                "result": get_capacity_adapter_strategy(case["cap"].as_str().unwrap_or(""), case.get("settings")),
            }),
            Some("activeStrategy") => {
                let required: Option<Vec<String>> = case.get("required").and_then(|value| {
                    value.as_array().map(|items| {
                        items.iter().filter_map(|i| i.as_str().map(str::to_string)).collect()
                    })
                });
                json!({
                    "result": get_active_adapter_strategy(required.as_deref(), case.get("settings")),
                })
            }
            Some("augment") => {
                // `null` differs from `[]`: the source returns the caller's value.
                let models: Option<Vec<String>> = case.get("models").and_then(Value::as_array).map(|items| {
                    items.iter().filter_map(|i| i.as_str().map(str::to_string)).collect()
                });
                let required: Option<Vec<String>> = case.get("required").and_then(|value| {
                    value.as_array().map(|items| {
                        items.iter().filter_map(|i| i.as_str().map(str::to_string)).collect()
                    })
                });
                json!({
                    "result": augment_models_with_capacity_adapter(
                        models.as_deref(),
                        required.as_deref(),
                        case.get("settings"),
                        caps_from(case),
                    ),
                })
            }
            Some("strip") => json!({
                "body": strip_history_for_context(&case["body"], case.get("contextWindow").and_then(Value::as_f64)),
            }),
            _ => json!(null),
        })
        .collect();

    println!(
        "{}",
        serde_json::to_string(&json!({ "results": results })).expect("json")
    );
}
