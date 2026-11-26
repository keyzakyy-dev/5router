//! Port of `src/shared/utils/providerCustomModels.js` (Cluster 1b, stage 3).
//!
//! The module is pure: both exports transform arrays the caller already holds
//! and touch no filesystem, environment, network or module state. Both are
//! ported; nothing is excluded.
//!
//! # Shape of the API
//!
//! * [`apply_qoder_model_names`] returns `None` when the JS returns the **same
//!   array reference** (a provider other than `qd`/`qdcn`). Any other call
//!   builds a new array, so it returns `Some`. This mirrors ADR-010's identity
//!   signal: the source test asserts `toBe(models)`, and a plain `Vec` would
//!   lose that distinction.
//! * [`get_provider_custom_model_rows`] takes the options object as a
//!   `serde_json::Value`, because JS destructures it with defaults and never
//!   validates its shape. A typed struct would reject options the source
//!   accepts.
//!
//! # JS behaviour reproduced deliberately
//!
//! * `modelType` is `model?.kind || model?.type || "llm"`: a **falsy** kind
//!   (`""`, `0`, `false`, `null`) falls through to `type`, and the result is
//!   whatever truthy value it found — not necessarily a string.
//! * Row key order is `id`, `name`, `fullModel`, `source`, `type` for custom
//!   rows and `id`, `alias`, `fullModel`, `source`, `type` for legacy ones.
//!   `serde_json` is built with `preserve_order` workspace-wide, so it holds.
//! * `Object.entries(modelAliases)` iterates array-index keys first in ascending
//!   order, then the rest in insertion order. Reproduced by
//!   [`js_object_entries`]; without it a numeric alias would be emitted in the
//!   wrong position.
//! * `type` is a filter only when truthy, but the legacy row writes
//!   `type || "llm"` — so `type: ""` filters nothing and still labels legacy
//!   rows `"llm"`.
//!
//! # Known deviations
//!
//! * `===` on two equal **objects** is reference identity in JS but structural
//!   equality in `serde_json`. Reachable only if both `type` and `model.kind`
//!   are objects, which no caller does; the crosscheck does not feed it.
//! * `builtInModels`/`customModels`/`models` entries that are not objects: JS
//!   throws (`model.id` on `null`), Rust skips them. Not reachable from the
//!   callers, which pass API-shaped arrays.

use serde_json::{Map, Value};

/// JS truthiness (`if (x)`, `a || b`).
pub fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` for a JSON value (arrays join with `,`; objects are
/// `[object Object]`).
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            if x == 0.0 {
                "0".to_string()
            } else {
                n.to_string()
            }
        }
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `a === b` for the values that can appear here (SameValueZero for numbers).
fn js_same(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        let (x, y) = (
            x.as_f64().unwrap_or(f64::NAN),
            y.as_f64().unwrap_or(f64::NAN),
        );
        return x == y || (x.is_nan() && y.is_nan());
    }
    a == b
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

/// True for a canonical array-index property name (`"0"`, `"1"`, ... `2^32-2`).
fn is_array_index(key: &str) -> bool {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return false;
    }
    if !key.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    key.parse::<u64>().is_ok_and(|n| n < u32::MAX as u64)
}

/// `Object.entries(obj)` in JS property order: array indices ascending, then
/// the remaining keys in insertion order.
pub fn js_object_entries(map: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut indices: Vec<(u64, String)> = Vec::new();
    let mut others: Vec<(String, Value)> = Vec::new();
    for (key, value) in map {
        if is_array_index(key) {
            indices.push((key.parse().expect("checked digits"), key.clone()));
        } else {
            others.push((key.clone(), value.clone()));
        }
    }
    indices.sort_by_key(|(n, _)| *n);
    let mut out: Vec<(String, Value)> = indices
        .into_iter()
        .map(|(n, key)| {
            let value = map.get(&key).cloned().unwrap_or(Value::Null);
            (n.to_string(), value)
        })
        .collect();
    out.extend(others);
    out
}

/// `modelType(model)` — `model?.kind || model?.type || "llm"`.
pub fn model_type(model: &Value) -> Value {
    for key in ["kind", "type"] {
        if let Some(v) = get(model, key) {
            if js_truthy(v) {
                return v.clone();
            }
        }
    }
    Value::String("llm".into())
}

/// `applyQoderModelNames(models, customModels, providerAlias)`.
///
/// `None` means JS returned the **same array reference** (the alias is neither
/// `qd` nor `qdcn`). `Some` means a new array was built, even when no name
/// changed.
pub fn apply_qoder_model_names(
    models: &[Value],
    custom_models: &[Value],
    provider_alias: &str,
) -> Option<Vec<Value>> {
    if provider_alias != "qd" && provider_alias != "qdcn" {
        return None;
    }

    // `new Map(...)`: a later record for the same id wins.
    let mut names: Vec<(Value, Value)> = Vec::new();
    for model in custom_models {
        if get(model, "providerAlias").and_then(Value::as_str) != Some(provider_alias) {
            continue;
        }
        if model_type(model) != Value::String("llm".into()) {
            continue;
        }
        let Some(name) = get(model, "name") else {
            continue;
        };
        if !js_truthy(name) {
            continue;
        }
        let Some(id) = get(model, "id") else {
            continue;
        };
        if js_same(name, id) {
            continue;
        }
        match names.iter_mut().find(|(k, _)| js_same(k, id)) {
            Some(slot) => slot.1 = name.clone(),
            None => names.push((id.clone(), name.clone())),
        }
    }

    let out = models
        .iter()
        .map(|model| {
            let id = get(model, "id");
            let hit = id.and_then(|id| {
                names
                    .iter()
                    .find(|(k, _)| js_same(k, id))
                    .map(|(_, v)| v.clone())
            });
            match (hit, model.as_object()) {
                (Some(name), _) => {
                    let mut copy = match model {
                        Value::Object(o) => o.clone(),
                        _ => Map::new(), // `{...model}` on a primitive: no keys
                    };
                    copy.insert("name".into(), name);
                    Value::Object(copy)
                }
                (None, _) => model.clone(),
            }
        })
        .collect();
    Some(out)
}

/// `getProviderCustomModelRows(options)`.
///
/// Options are read with the source's defaults: `customModels: []`,
/// `modelAliases: {}`, `builtInModels: []`, `type: "llm"`,
/// `includeLegacyAliases: true`. A missing `providerAlias` is `null`, which
/// matches no model.
pub fn get_provider_custom_model_rows(options: &Value) -> Vec<Value> {
    let empty: Vec<Value> = Vec::new();
    let custom_models = get(options, "customModels")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let built_in_models = get(options, "builtInModels")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let row_type_filter: Value = get(options, "type")
        .cloned()
        .unwrap_or_else(|| Value::String("llm".into()));
    let include_legacy = get(options, "includeLegacyAliases").is_none_or(js_truthy);
    // Absent stays absent: `model.providerAlias !== providerAlias` is false when
    // both are `undefined`, so a model without an alias matches an options
    // object without one.
    let provider_alias: Option<Value> = get(options, "providerAlias").cloned();

    let built_in_ids: Vec<&Value> = built_in_models
        .iter()
        .filter_map(|m| get(m, "id"))
        .collect();

    let mut seen_full: Vec<String> = Vec::new();
    let mut rows: Vec<Value> = Vec::new();
    // Template literals stringify; `undefined` writes "undefined".
    let alias_text = match &provider_alias {
        Some(Value::String(s)) => s.clone(),
        Some(other) => js_string(other),
        None => "undefined".to_string(),
    };

    for model in custom_models {
        let Some(id) = get(model, "id") else { continue };
        if !js_truthy(id) {
            continue;
        }
        if get(model, "providerAlias") != provider_alias.as_ref() {
            continue;
        }
        let row_type = model_type(model);
        if js_truthy(&row_type_filter) && row_type != row_type_filter {
            continue;
        }
        if built_in_ids.iter().any(|b| js_same(b, id)) {
            continue;
        }

        let full_model = format!("{alias_text}/{}", js_string(id));
        if seen_full.contains(&full_model) {
            continue;
        }
        seen_full.push(full_model.clone());

        let name = get(model, "name").filter(|n| js_truthy(n));
        let mut row = Map::new();
        row.insert("id".into(), id.clone());
        row.insert("name".into(), name.cloned().unwrap_or_else(|| id.clone()));
        row.insert("fullModel".into(), Value::String(full_model));
        row.insert("source".into(), Value::String("custom".into()));
        row.insert("type".into(), row_type);
        rows.push(Value::Object(row));
    }

    if !include_legacy {
        return rows;
    }

    let prefix = format!("{alias_text}/");
    let aliases = get(options, "modelAliases")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (alias, full_model) in js_object_entries(&aliases) {
        let Value::String(full) = &full_model else {
            continue;
        };
        let Some(id) = full.strip_prefix(&prefix) else {
            continue;
        };
        if id.is_empty()
            || built_in_ids.iter().any(|b| b.as_str() == Some(id))
            || seen_full.iter().any(|s| s == full)
        {
            continue;
        }
        seen_full.push(full.clone());

        let legacy_type = if js_truthy(&row_type_filter) {
            row_type_filter.clone()
        } else {
            Value::String("llm".into())
        };
        let mut row = Map::new();
        row.insert("id".into(), Value::String(id.to_string()));
        row.insert("alias".into(), Value::String(alias));
        row.insert("fullModel".into(), Value::String(full.clone()));
        row.insert("source".into(), Value::String("legacyAlias".into()));
        row.insert("type".into(), legacy_type);
        rows.push(Value::Object(row));
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn qoder_names_use_saved_upstream_name() {
        let models =
            vec![json!({"id": "qmodel_latest", "name": "Qwen3.7-Max", "contextLength": 200000})];
        let saved = vec![
            json!({"providerAlias": "qdcn", "id": "qmodel_latest", "name": "Qwen4-Max-Preview", "type": "llm"}),
        ];
        let out =
            apply_qoder_model_names(&models, &saved, "qdcn").expect("alias builds a new array");
        assert_eq!(
            out,
            vec![
                json!({"id": "qmodel_latest", "name": "Qwen4-Max-Preview", "contextLength": 200000})
            ]
        );
    }

    #[test]
    fn qoder_names_return_none_for_other_aliases() {
        let models = vec![json!({"id": "m", "name": "n"})];
        assert!(apply_qoder_model_names(&models, &[], "other").is_none());
        assert!(apply_qoder_model_names(&models, &[], "qd").is_some());
    }

    #[test]
    fn rows_keep_legacy_alias_backed_models() {
        let rows = get_provider_custom_model_rows(&json!({
            "customModels": [{"providerAlias": "ollama", "id": "custom-a", "type": "llm", "name": "Custom A"}],
            "modelAliases": {
                "custom-a": "ollama/custom-a",
                "legacy-b": "ollama/legacy-b",
                "other-provider": "opencode-go/legacy-b"
            },
            "providerAlias": "ollama"
        }));
        assert_eq!(
            rows,
            vec![
                json!({"id": "custom-a", "name": "Custom A", "fullModel": "ollama/custom-a", "source": "custom", "type": "llm"}),
                json!({"id": "legacy-b", "alias": "legacy-b", "fullModel": "ollama/legacy-b", "source": "legacyAlias", "type": "llm"}),
            ]
        );
    }

    #[test]
    fn rows_filter_built_ins_and_other_types() {
        let rows = get_provider_custom_model_rows(&json!({
            "customModels": [
                {"providerAlias": "ollama", "id": "llama3", "type": "llm", "name": "Llama 3"},
                {"providerAlias": "ollama", "id": "custom-image", "type": "image", "name": "Custom Image"},
                {"providerAlias": "ollama", "id": "custom-llm", "type": "llm", "name": "Custom LLM"}
            ],
            "providerAlias": "ollama",
            "builtInModels": [{"id": "llama3"}],
            "type": "llm"
        }));
        assert_eq!(
            rows,
            vec![
                json!({"id": "custom-llm", "name": "Custom LLM", "fullModel": "ollama/custom-llm", "source": "custom", "type": "llm"})
            ]
        );
    }

    #[test]
    fn object_entries_put_indices_first() {
        let map: Map<String, Value> = serde_json::from_str(r#"{"b":1,"1":2,"0":3}"#).unwrap();
        let keys: Vec<String> = js_object_entries(&map)
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(keys, vec!["0", "1", "b"]);
    }

    #[test]
    fn empty_type_does_not_filter() {
        let rows = get_provider_custom_model_rows(&json!({
            "customModels": [{"providerAlias": "p", "id": "x", "type": "image"}],
            "modelAliases": {"legacy": "p/legacy"},
            "providerAlias": "p",
            "type": ""
        }));
        assert_eq!(rows[0]["type"], json!("image"));
        assert_eq!(rows[1]["type"], json!("llm"));
    }
}
