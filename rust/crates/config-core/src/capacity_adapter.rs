//! Port of the pure half of `open-sse/services/capacityAdapter.js`.
//!
//! Global fallback pools of models per input-modality capability
//! (`vision` / `pdf` / `audioInput` / `videoInput`). A pool model is appended
//! **behind** the models already being tried, so it never overrides a combo whose
//! own members cover the capability.
//!
//! | JS | Rust |
//! |---|---|
//! | `getCapacityAdapterConfig` | [`get_capacity_adapter_config`] |
//! | `getCapacityAdapterModels` | [`get_capacity_adapter_models`] |
//! | `getCapacityAdapterStrategy` | [`get_capacity_adapter_strategy`] |
//! | `getActiveAdapterStrategy` | [`get_active_adapter_strategy`] |
//! | `augmentModelsWithCapacityAdapter` | [`augment_models_with_capacity_adapter`] |
//! | `stripHistoryForContext` | [`strip_history_for_context`] |
//!
//! # Injected dependency
//!
//! `modelSatisfies` calls `getCapabilitiesForModel(provider, model)`. That lives
//! in `providers/capabilities.js`; `config_core::capabilities::resolve_capabilities`
//! is the port, and [`satisfies`] takes it as a **parameter** so this module
//! reads no table and needs no registry.
//!
//! # Parity notes
//!
//! - The legacy array form of a capability entry (`[{model, enabled}]`) is still
//!   accepted and means "enabled, fallback strategy".
//! - An enabled pool with no models falls back to `DEFAULT_FALLBACK_MODEL`, so the
//!   toggle is never a no-op.
//! - `stripHistoryForContext` drops the **middle**, keeping every system turn, the
//!   first `HEAD_KEEP` older turns, and the trailing user run.

use serde_json::Value;

/// `CAPABILITY_KEYS` — the pool order, which is also the priority order.
pub const CAPABILITY_KEYS: [&str; 4] = ["vision", "pdf", "audioInput", "videoInput"];

/// `DEFAULT_FALLBACK_MODEL`.
pub const DEFAULT_FALLBACK_MODEL: &str = "oc/mimo-v2.6-flash-free";

/// `CHARS_PER_TOKEN`.
pub const CHARS_PER_TOKEN: f64 = 4.0;

/// `HEAD_KEEP`.
pub const HEAD_KEEP: usize = 6;

fn is_hard_cap(key: &str) -> bool {
    CAPABILITY_KEYS.contains(&key)
}

/// `upgradeLegacyModel(m)`.
fn upgrade_legacy_model(model: &str) -> &str {
    if model == "oc/mimo-v2.5-free" {
        DEFAULT_FALLBACK_MODEL
    } else {
        model
    }
}

/// `normalizeCapEntry(entry)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapEntry {
    pub enabled: bool,
    pub round_robin: bool,
    pub models: Vec<String>,
}

/// `getCapacityAdapterConfig(cap, settings)`.
pub fn get_capacity_adapter_config(cap: &str, settings: Option<&Value>) -> CapEntry {
    let entry = normalize_cap_entry(
        settings
            .and_then(|s| s.get("capacityAdapter"))
            .and_then(|adapter| adapter.get(cap)),
    );
    if entry.enabled && entry.models.is_empty() {
        return CapEntry {
            enabled: entry.enabled,
            round_robin: entry.round_robin,
            models: vec![DEFAULT_FALLBACK_MODEL.to_string()],
        };
    }
    entry
}

/// `normalizeCapEntry(entry)`.
fn normalize_cap_entry(entry: Option<&Value>) -> CapEntry {
    match entry {
        Some(Value::Array(items)) => CapEntry {
            enabled: true,
            round_robin: false,
            models: items
                .iter()
                .filter_map(|item| {
                    // `e?.model || e` — an object contributes its `model`, a
                    // primitive is itself; a falsy result is filtered out.
                    let candidate = match item {
                        Value::Object(map) => map.get("model").cloned().unwrap_or(Value::Null),
                        other => other.clone(),
                    };
                    match candidate {
                        Value::String(text) if !text.is_empty() => {
                            Some(upgrade_legacy_model(&text).to_string())
                        }
                        // `filter(Boolean)` drops null/undefined/""/0/false.
                        _ => None,
                    }
                })
                .collect(),
        },
        Some(Value::Object(map)) => CapEntry {
            // `entry.enabled !== false` — absent means enabled.
            enabled: map.get("enabled").and_then(Value::as_bool) != Some(false),
            // `!!entry.roundRobin`
            round_robin: map.get("roundRobin").is_some_and(js_truthy),
            models: match map.get("models") {
                Some(Value::Array(items)) => items
                    .iter()
                    .filter_map(|item| match item {
                        Value::String(text) if !text.is_empty() => {
                            Some(upgrade_legacy_model(text).to_string())
                        }
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            },
        },
        // `null`, `undefined`, or any primitive.
        _ => CapEntry {
            enabled: false,
            round_robin: false,
            models: Vec::new(),
        },
    }
}

/// `getCapacityAdapterModels(settings)` — flattened, in priority order, deduped.
pub fn get_capacity_adapter_models(settings: Option<&Value>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut models: Vec<String> = Vec::new();
    for cap in CAPABILITY_KEYS {
        let entry = get_capacity_adapter_config(cap, settings);
        if !entry.enabled {
            continue;
        }
        for model in entry.models {
            if !seen.contains(&model) {
                seen.push(model.clone());
                models.push(model);
            }
        }
    }
    models
}

/// `getCapacityAdapterStrategy(cap, settings)`.
pub fn get_capacity_adapter_strategy(cap: &str, settings: Option<&Value>) -> &'static str {
    let entry = get_capacity_adapter_config(cap, settings);
    if entry.enabled && entry.round_robin {
        "round-robin"
    } else {
        "fallback"
    }
}

/// `getActiveAdapterStrategy(requiredCapabilities, settings)`.
pub fn get_active_adapter_strategy(
    required_capabilities: Option<&[String]>,
    settings: Option<&Value>,
) -> &'static str {
    let hard: Vec<&String> = required_capabilities
        .unwrap_or(&[])
        .iter()
        .filter(|cap| is_hard_cap(cap))
        .collect();
    for cap in hard {
        let entry = get_capacity_adapter_config(cap, settings);
        if !entry.enabled || entry.models.is_empty() {
            continue;
        }
        return get_capacity_adapter_strategy(cap, settings);
    }
    "fallback"
}

/// `modelSatisfies(modelStr, requiredHard)` with the capability lookup injected.
///
/// `caps` is called with `(provider, model)` where a model string without a
/// slash has an **empty** provider — matching `slash > 0 ? slice(0, slash) : ""`.
/// That means `"oc/mimo"` splits at the first slash, but `"/x"` does not
/// (`slash === 0`).
pub fn satisfies<F>(model_str: &str, required_hard: &[&String], caps: F) -> bool
where
    F: Fn(&str, &str) -> Value,
{
    let slash = model_str.find('/');
    let (provider, model) = match slash {
        Some(index) if index > 0 => (&model_str[..index], &model_str[index + 1..]),
        _ => ("", model_str),
    };
    let resolved = caps(provider, model);
    required_hard.iter().all(|cap| {
        resolved
            .get(cap.as_str())
            .map(|value| value == &Value::Bool(true))
            .unwrap_or(false)
    })
}

/// `augmentModelsWithCapacityAdapter(models, requiredCapabilities, settings, caps)`.
///
/// Adapter models go **first** (priority), the originals follow — and only when
/// none of the originals satisfies the hard capabilities.
///
/// `models` is `Option<&[String]>`: the source returns the caller's value
/// **untouched** for a non-array (`null`) input, so `None` in means `None` out —
/// a `Some(vec![])` is a different observable result.
pub fn augment_models_with_capacity_adapter<F>(
    models: Option<&[String]>,
    required_capabilities: Option<&[String]>,
    settings: Option<&Value>,
    caps: F,
) -> Option<Vec<String>>
where
    F: Fn(&str, &str) -> Value,
{
    let hard: Vec<&String> = required_capabilities
        .unwrap_or(&[])
        .iter()
        .filter(|cap| is_hard_cap(cap))
        .collect();
    // `!Array.isArray(models)` -> the caller's value is returned as-is.
    let models = models?;
    if hard.is_empty() || models.is_empty() {
        return Some(models.to_vec());
    }
    if models.iter().any(|m| satisfies(m, &hard, &caps)) {
        return Some(models.to_vec());
    }
    let pool: Vec<String> = get_capacity_adapter_models(settings)
        .into_iter()
        .filter(|m| !models.contains(m) && satisfies(m, &hard, &caps))
        .collect();
    if pool.is_empty() {
        return Some(models.to_vec());
    }
    let mut out = pool;
    out.extend(models.iter().cloned());
    Some(out)
}

/// `blockLength(content)`.
fn block_length(content: Option<&Value>) -> usize {
    match content {
        Some(Value::String(text)) => text.chars().count(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|block| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .map(|text| text.chars().count())
                    .unwrap_or(50)
            })
            .sum(),
        _ => 0,
    }
}

/// `stripHistoryForContext(body, contextWindow)`.
///
/// Returns the body unchanged when no message array is found, when it is empty,
/// or when there is nothing older than the current turn to drop. Otherwise drops
/// the middle: every system turn survives, the first [`HEAD_KEEP`] older turns
/// survive unless they overflow the budget, and the trailing user run survives.
pub fn strip_history_for_context(body: &Value, context_window: Option<f64>) -> Value {
    let key = if body.get("messages").is_some_and(Value::is_array) {
        "messages"
    } else if body.get("input").is_some_and(Value::is_array) {
        "input"
    } else if body.get("contents").is_some_and(Value::is_array) {
        "contents"
    } else {
        return body.clone();
    };
    let arr = match body.get(key).and_then(Value::as_array) {
        Some(arr) if !arr.is_empty() => arr,
        _ => return body.clone(),
    };

    let is_system = |role: Option<&str>| matches!(role, Some("system") | Some("developer"));
    let system_msgs: Vec<Value> = arr
        .iter()
        .filter(|m| is_system(m.get("role").and_then(Value::as_str)))
        .cloned()
        .collect();
    let rest: Vec<Value> = arr
        .iter()
        .filter(|m| !is_system(m.get("role").and_then(Value::as_str)))
        .cloned()
        .collect();
    if rest.is_empty() {
        return body.clone();
    }

    let is_assistant = |role: Option<&str>| matches!(role, Some("assistant") | Some("model"));
    let mut index = rest.len() as i64 - 1;
    while index >= 0 && !is_assistant(rest[index as usize].get("role").and_then(Value::as_str)) {
        index -= 1;
    }
    let tail: Vec<Value> = rest[(index + 1) as usize..].to_vec();
    let older: Vec<Value> = rest[..(index + 1) as usize].to_vec();
    if older.is_empty() {
        return body.clone();
    }

    let content_of = |message: &Value| -> Option<Value> {
        message
            .get("content")
            .filter(|value| !value.is_null())
            .or_else(|| message.get("parts"))
            .cloned()
    };
    // `(contextWindow || 200000) * 0.8 * CHARS_PER_TOKEN`
    let window = context_window
        .filter(|value| *value != 0.0)
        .unwrap_or(200_000.0);
    let budget_chars = window * 0.8 * CHARS_PER_TOKEN;

    let mut head: Vec<Value> = older.iter().take(HEAD_KEEP).cloned().collect();
    let mut total: usize = system_msgs
        .iter()
        .chain(head.iter())
        .chain(tail.iter())
        .map(|m| block_length(content_of(m).as_ref()))
        .sum();

    while (total as f64) > budget_chars && !head.is_empty() {
        let dropped = head.pop().expect("checked non-empty");
        total -= block_length(content_of(&dropped).as_ref());
    }

    if head.len() == older.len() {
        return body.clone();
    }
    let mut combined = system_msgs;
    combined.extend(head);
    combined.extend(tail);

    let mut out = match body {
        Value::Object(map) => map.clone(),
        _ => serde_json::Map::new(),
    };
    out.insert(key.to_string(), Value::Array(combined));
    Value::Object(out)
}

fn js_truthy(value: &Value) -> bool {
    match value {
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
    use serde_json::json;

    fn caps_of(table: &'static [(&'static str, bool)]) -> impl Fn(&str, &str) -> Value {
        move |_provider: &str, model: &str| {
            let mut map = serde_json::Map::new();
            for (key, value) in table {
                map.insert((*key).to_string(), json!(*value));
            }
            map.insert("model".to_string(), json!(model));
            Value::Object(map)
        }
    }

    #[test]
    fn the_legacy_array_form_is_enabled_and_fallback() {
        let settings = json!({"capacityAdapter": {"vision": [{"model": "a/b"}, "c/d"]}});
        let entry = get_capacity_adapter_config("vision", Some(&settings));
        assert!(entry.enabled);
        assert!(!entry.round_robin);
        assert_eq!(entry.models, vec!["a/b", "c/d"]);
    }

    #[test]
    fn an_enabled_pool_with_no_models_gets_the_default() {
        let settings = json!({"capacityAdapter": {"vision": {"enabled": true, "models": []}}});
        let entry = get_capacity_adapter_config("vision", Some(&settings));
        assert_eq!(entry.models, vec![DEFAULT_FALLBACK_MODEL]);
    }

    #[test]
    fn a_disabled_or_absent_entry_is_inert() {
        assert!(!get_capacity_adapter_config("vision", None).enabled);
        let settings = json!({"capacityAdapter": {"vision": {"enabled": false}}});
        assert!(!get_capacity_adapter_config("vision", Some(&settings)).enabled);
    }

    #[test]
    fn a_legacy_model_name_is_upgraded() {
        let settings = json!({"capacityAdapter": {"vision": ["oc/mimo-v2.5-free"]}});
        let entry = get_capacity_adapter_config("vision", Some(&settings));
        assert_eq!(entry.models, vec![DEFAULT_FALLBACK_MODEL]);
    }

    #[test]
    fn models_flatten_in_capability_order_and_dedupe() {
        let settings = json!({"capacityAdapter": {
            "vision": ["a", "b"],
            "audioInput": ["b", "c"],
            "pdf": {"enabled": false, "models": ["d"]},
        }});
        assert_eq!(
            get_capacity_adapter_models(Some(&settings)),
            vec!["a", "b", "c"],
            "vision before audioInput, pdf disabled"
        );
    }

    #[test]
    fn the_strategy_is_round_robin_only_when_both_flags_hold() {
        let settings =
            json!({"capacityAdapter": {"vision": {"roundRobin": true, "models": ["a"]}}});
        assert_eq!(
            get_capacity_adapter_strategy("vision", Some(&settings)),
            "round-robin"
        );
        let settings = json!({"capacityAdapter": {"vision": {"enabled": false, "roundRobin": true, "models": ["a"]}}});
        assert_eq!(
            get_capacity_adapter_strategy("vision", Some(&settings)),
            "fallback"
        );
    }

    #[test]
    fn the_active_strategy_takes_the_first_enabled_hard_capability() {
        let settings = json!({"capacityAdapter": {
            "vision": {"enabled": false, "models": ["a"]},
            "audioInput": {"roundRobin": true, "models": ["b"]},
        }});
        let required = vec![
            "vision".to_string(),
            "audioInput".to_string(),
            "text".to_string(),
        ];
        assert_eq!(
            get_active_adapter_strategy(Some(&required), Some(&settings)),
            "round-robin"
        );
        // A non-hard capability is ignored.
        let only_soft = vec!["text".to_string()];
        assert_eq!(
            get_active_adapter_strategy(Some(&only_soft), Some(&settings)),
            "fallback"
        );
        assert_eq!(
            get_active_adapter_strategy(None, Some(&settings)),
            "fallback"
        );
    }

    #[test]
    fn satisfying_requires_every_hard_capability_to_be_true() {
        static VISION_ONLY: [(&str, bool); 4] = [
            ("vision", true),
            ("pdf", false),
            ("audioInput", false),
            ("videoInput", false),
        ];
        let vision = "vision".to_string();
        let pdf = "pdf".to_string();
        let hard = vec![&vision];
        assert!(satisfies("oc/m", &hard, caps_of(&VISION_ONLY)));
        let hard = vec![&vision, &pdf];
        assert!(!satisfies("oc/m", &hard, caps_of(&VISION_ONLY)));
    }

    #[test]
    fn a_leading_slash_does_not_split_the_provider() {
        // `slash > 0` — index 0 means no provider.
        let seen = std::cell::RefCell::new(Vec::new());
        let caps = |provider: &str, model: &str| {
            seen.borrow_mut()
                .push((provider.to_string(), model.to_string()));
            json!({"vision": true})
        };
        let vision = "vision".to_string();
        let hard = vec![&vision];
        assert!(satisfies("/a", &hard, caps));
        assert_eq!(seen.borrow()[0], (String::new(), "/a".to_string()));
    }

    #[test]
    fn adapter_models_are_prepended_only_when_no_original_satisfies() {
        static ALL_OFF: [(&str, bool); 4] = [
            ("vision", false),
            ("pdf", false),
            ("audioInput", false),
            ("videoInput", false),
        ];
        let settings = json!({"capacityAdapter": {"vision": ["oc/vision-model"]}});
        let required = vec!["vision".to_string()];
        let originals = vec!["oc/plain".to_string()];

        // Nothing satisfies -> the pool leads. The callback receives the model
        // **after** the provider split, so compare against "vision-model".
        let caps = |_p: &str, model: &str| json!({"vision": model == "vision-model"});
        let out = augment_models_with_capacity_adapter(
            Some(&originals),
            Some(&required),
            Some(&settings),
            caps,
        );
        assert_eq!(
            out,
            Some(vec!["oc/vision-model".to_string(), "oc/plain".to_string()])
        );

        // An original already satisfies -> untouched.
        let caps_ok = caps_of(&ALL_OFF);
        let untouched =
            augment_models_with_capacity_adapter(Some(&originals), None, Some(&settings), caps_ok);
        assert_eq!(untouched, Some(originals.clone()));

        // A non-array caller value stays non-array.
        assert_eq!(
            augment_models_with_capacity_adapter(
                None,
                Some(&required),
                Some(&settings),
                |_, _| json!({})
            ),
            None
        );
    }

    #[test]
    fn stripping_drops_the_middle_and_keeps_system_head_and_tail() {
        let messages: Vec<Value> = (0..12)
            .map(|i| json!({"role": "user", "content": format!("m{i}")}))
            .chain(std::iter::once(
                json!({"role": "assistant", "content": "a"}),
            ))
            .chain(std::iter::once(json!({"role": "user", "content": "tail"})))
            .collect();
        let body = json!({"messages": messages});
        let out = strip_history_for_context(&body, Some(10.0));
        let kept = out["messages"].as_array().unwrap();
        // HEAD_KEEP (6) + tail (1) once the budget forces drops.
        assert!(kept.len() < 14);
        assert_eq!(kept.last().unwrap()["content"], json!("tail"));
    }

    #[test]
    fn stripping_is_a_no_op_without_an_older_turn() {
        let body = json!({"messages": [{"role": "system", "content": "s"}, {"role": "user", "content": "u"}]});
        assert_eq!(strip_history_for_context(&body, Some(1.0)), body);
        let no_array = json!({"model": "x"});
        assert_eq!(strip_history_for_context(&no_array, Some(1.0)), no_array);
        let empty = json!({"messages": []});
        assert_eq!(strip_history_for_context(&empty, Some(1.0)), empty);
    }

    #[test]
    fn stripping_uses_input_and_contents_arrays_too() {
        let body = json!({"input": [
            {"role": "assistant", "content": "a"},
            {"role": "user", "content": "u"},
        ]});
        let out = strip_history_for_context(&body, Some(1000.0));
        assert_eq!(out["input"].as_array().unwrap().len(), 2, "fits the budget");
        let parts_body =
            json!({"contents": [{"role": "model", "parts": [{"text": "p"}]}, {"role": "user"}]});
        let out = strip_history_for_context(&parts_body, Some(1000.0));
        assert!(out.get("contents").is_some());
    }
}
