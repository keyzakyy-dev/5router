//! Emits model-schema-core results for `tests/compat/model-schema-crosscheck.mjs`.
//! Each row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p model-schema-core --example emit

use model_schema_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    out.insert("MODEL_DEFAULTS".into(), model_defaults());

    // --- normalizeModelId ---------------------------------------------------
    let ids = [
        "claude-sonnet-4-5",
        "minimax-m2-5",
        "deepseek-3-2",
        "claude-sonnet-4-5-thinking",
        "claude-sonnet-4-5-thinking-agentic",
        "qwen3-coder-next",
        "claude-sonnet-5",
        "glm-5",
        "a1-2b",
        "1-2",
        "1-2-3",
        "12-34-56",
        "1-2-3-4",
        "a-1-2",
        "-1-2",
        "1-2-",
        "1--2",
        "1.2-3",
        "a\u{663}-\u{664}b",
        "\u{663}-5",
        "",
        "no-digits",
        "9-9-9-9-9",
    ];
    let rows: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "id": id, "out": normalize_model_id(&json!(id)) }))
        .collect();
    out.insert("normalizeModelId".into(), Value::Array(rows));

    let nonstrings = [
        ("number", json!(5)),
        ("null", Value::Null),
        ("bool", json!(true)),
        ("array", json!(["1-2"])),
        ("object", json!({"id": "1-2"})),
    ];
    let rows: Vec<Value> = nonstrings
        .iter()
        .map(|(kind, v)| json!({ "kind": kind, "input": v, "out": normalize_model_id(v) }))
        .collect();
    out.insert("normalizeModelIdNonString".into(), Value::Array(rows));

    // --- getters ------------------------------------------------------------
    let models = [
        ("emptyObject", json!({})),
        ("nullModel", Value::Null),
        ("stringModel", json!("abc")),
        ("arrayModel", json!(["x"])),
        // modelKind
        ("kindX", json!({"kind": "x"})),
        ("kindEmpty", json!({"kind": ""})),
        ("kindZero", json!({"kind": 0})),
        ("kindFalseType", json!({"kind": false, "type": "tts"})),
        ("kindNullType", json!({"kind": null, "type": "tts"})),
        ("typeOnly", json!({"type": "tts"})),
        ("kindArray", json!({"kind": []})),
        // modelParams
        ("paramsArray", json!({"params": ["a"]})),
        ("paramsEmptyArray", json!({"params": []})),
        ("paramsString", json!({"params": "a"})),
        ("paramsObject", json!({"params": {"a": 1}})),
        ("paramsFalse", json!({"params": false})),
        // modelQuotaFamily
        ("quotaMissing", json!({"kind": "llm"})),
        ("quotaEmpty", json!({"quotaFamily": ""})),
        ("quotaZero", json!({"quotaFamily": 0})),
        ("quotaValue", json!({"quotaFamily": "review"})),
        ("quotaArray", json!({"quotaFamily": []})),
        // modelStrip
        ("stripMissing", json!({"kind": "llm"})),
        ("stripArray", json!({"strip": ["image"]})),
        ("stripEmptyArray", json!({"strip": []})),
        ("stripFalse", json!({"strip": false})),
        ("stripString", json!({"strip": ""})),
        ("stripObject", json!({"strip": {"a": 1}})),
        // modelTargetFormat
        ("targetMissing", json!({})),
        ("targetValue", json!({"targetFormat": "claude"})),
        ("targetEmpty", json!({"targetFormat": ""})),
        ("targetFalse", json!({"targetFormat": false})),
        ("targetZero", json!({"targetFormat": 0})),
        // modelSupportedFormats
        ("supportedMissing", json!({})),
        ("supportedEmptyArray", json!({"supportedFormats": []})),
        ("supportedArray", json!({"supportedFormats": ["openai"]})),
        ("supportedFalse", json!({"supportedFormats": false})),
        ("supportedString", json!({"supportedFormats": "openai"})),
        ("supportedNull", json!({"supportedFormats": null})),
    ];

    let mut kinds = Vec::new();
    let mut params = Vec::new();
    let mut quotas = Vec::new();
    let mut strips = Vec::new();
    let mut targets = Vec::new();
    let mut supported = Vec::new();
    for (name, model) in &models {
        kinds.push(json!({ "name": name, "model": model, "out": model_kind(model) }));
        params.push(json!({ "name": name, "model": model, "out": model_params(model) }));
        quotas.push(json!({ "name": name, "model": model, "out": model_quota_family(model) }));
        strips.push(json!({ "name": name, "model": model, "out": model_strip(model) }));
        targets.push(json!({ "name": name, "model": model, "out": model_target_format(model) }));
        supported.push(json!({
            "name": name,
            "model": model,
            "out": model_supported_formats(model),
        }));
    }
    out.insert("modelKind".into(), Value::Array(kinds));
    out.insert("modelParams".into(), Value::Array(params));
    out.insert("modelQuotaFamily".into(), Value::Array(quotas));
    out.insert("modelStrip".into(), Value::Array(strips));
    out.insert("modelTargetFormat".into(), Value::Array(targets));
    out.insert("modelSupportedFormats".into(), Value::Array(supported));

    println!("{}", Value::Object(out));
}
