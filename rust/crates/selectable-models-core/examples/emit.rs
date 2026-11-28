//! Emits `selectable-models-core` results for
//! `tests/compat/selectable-models-crosscheck.mjs`. Every row carries its input
//! so the crosscheck replays the same call against the live JS module.
//!
//!   cargo run -q -p selectable-models-core --example emit

use selectable_models_core::*;
use serde_json::{json, Map, Value};

fn input_from(v: &Value) -> BuildInput {
    let obj = v.as_object().cloned().unwrap_or_default();
    let array = |k: &str| {
        obj.get(k)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let map = |k: &str| {
        obj.get(k)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default()
    };
    BuildInput {
        connections: array("connections"),
        all_connections: obj.get("allConnections").and_then(Value::as_array).cloned(),
        kind_filter: obj
            .get("kindFilter")
            .and_then(Value::as_str)
            .map(String::from),
        model_aliases: map("modelAliases"),
        provider_nodes: array("providerNodes"),
        custom_models: array("customModels"),
        disabled_models: map("disabledModels"),
        live_models: map("liveModels"),
        providers: obj.get("providers").and_then(Value::as_object).cloned(),
    }
}

fn main() {
    let mut out = Map::new();
    out.insert("PROVIDER_ORDER".into(), json!(provider_order()));
    out.insert("NO_AUTH_PROVIDER_IDS".into(), json!(no_auth_provider_ids()));
    out.insert(
        "LIVE_CATALOG_PROVIDERS".into(),
        json!(LIVE_CATALOG_PROVIDERS),
    );

    let caps_cases: Vec<Value> = vec![
        Value::Null,
        json!({}),
        json!({ "id": "m", "name": "M" }),
        json!({ "isVL": true }),
        json!({ "isVL": false, "isReasoning": true }),
        json!({ "contextLength": 1000, "maxTokens": 500 }),
        json!({ "thinking_levels": ["low", "high"] }),
        json!({ "thinking_levels": [] }),
        json!({ "isVL": "yes", "isReasoning": 1 }),
        json!({ "isVL": true, "thinking_levels": ["a"] }),
    ];
    out.insert(
        "liveModelCaps".into(),
        Value::Array(
            caps_cases
                .iter()
                .map(|c| {
                    json!({
                        "in": c,
                        "out": match live_model_caps(Some(c)) { Some(v) => v, None => Value::Null },
                    })
                })
                .collect(),
        ),
    );

    // `buildModelGroups` — each case is replayed in JS.
    let cases: Vec<Value> = vec![
        json!({}),
        json!({ "kindFilter": "webSearch", "connections": [] }),
        json!({ "kindFilter": "webFetch", "connections": [] }),
        json!({
            "kindFilter": "webSearch",
            "connections": [{"provider": "tavily", "isActive": true}]
        }),
        json!({
            "kindFilter": "webSearch",
            "connections": [],
            "allConnections": [{"provider": "searxng", "isActive": false}]
        }),
        json!({ "kindFilter": "tts", "connections": [] }),
        json!({ "kindFilter": null, "connections": [] }),
        json!({
            "connections": [],
            "allConnections": [],
            "modelAliases": {},
            "customModels": [],
            "disabledModels": {}
        }),
        json!({
            "connections": [],
            "customModels": [
                {"providerAlias": "oc", "id": "big-pickle", "type": "llm", "name": "big-pickle"},
                {"providerAlias": "oc", "id": "glm-5.3-flash-free", "type": "llm", "name": "glm-5.3-flash-free"}
            ]
        }),
        json!({
            "connections": [],
            "modelAliases": { "oc/beam-free": "oc/beam-free" }
        }),
        json!({
            "connections": [],
            "customModels": [{ "providerAlias": "oc", "id": "big-pickle", "type": "llm" }],
            "disabledModels": { "oc": ["big-pickle", "union-alpha"] }
        }),
        json!({
            "connections": [{ "id": "c1", "provider": "opencode", "isActive": true }],
            "allConnections": [{ "id": "c1", "provider": "opencode", "isActive": true }]
        }),
        json!({
            "connections": [],
            "allConnections": [{ "id": "c1", "provider": "gemini", "isActive": false }]
        }),
        json!({
            "connections": [{ "id": "conn-1", "provider": "commandcode", "isActive": true }],
            "allConnections": [{ "id": "conn-1", "provider": "commandcode", "isActive": true }],
            "liveModels": {
                "commandcode": [{
                    "id": "deepseek/deepseek-v4.1-flash-fast",
                    "name": "DeepSeek V4.1 Flash Fast (latest)",
                    "contextLength": 1000000,
                    "isVL": true,
                    "isReasoning": true
                }]
            }
        }),
        json!({
            "connections": [{ "id": "conn-2", "provider": "zed", "isActive": true }],
            "allConnections": [{ "id": "conn-2", "provider": "zed", "isActive": true }],
            "liveModels": { "zed": [{ "id": "zed-model", "name": "Zed Model" }] }
        }),
        json!({
            "connections": [{ "id": "c1", "provider": "commandcode", "isActive": true }],
            "allConnections": [{ "id": "c1", "provider": "commandcode", "isActive": true }],
            "liveModels": {
                "commandcode": [{
                    "id": "deepseek/deepseek-v4.1-flash-fast",
                    "name": "DeepSeek V4.1 Flash Fast",
                    "contextLength": 1000000,
                    "isVL": true,
                    "isReasoning": true,
                    "thinking_levels": ["none", "low", "high", "max"]
                }]
            }
        }),
        // Compatible node with no models → placeholder.
        json!({
            "connections": [
                { "provider": "openai-compatible-chat-1", "isActive": true },
                { "id": "n1", "provider": "openai-compatible-chat-1", "name": "My Node", "isActive": true }
            ],
            "providerNodes": [{ "id": "openai-compatible-chat-1", "name": "My Node" }]
        }),
        // Compatible node with a custom model + alias.
        json!({
            "connections": [
                { "provider": "openai-compatible-chat-2", "isActive": true,
                  "providerSpecificData": { "prefix": "my" } }
            ],
            "providerNodes": [{ "id": "openai-compatible-chat-2", "name": "Node2", "prefix": "my" }],
            "modelAliases": { "my/glm": "openai-compatible-chat-2/glm" },
            "customModels": [{ "providerAlias": "openai-compatible-chat-2", "id": "k2", "name": "K2" }]
        }),
        // Typed kinds: image fallback + no fallback for embedding.
        json!({ "kindFilter": "image", "connections": [{ "provider": "ollama", "isActive": true }] }),
        json!({ "kindFilter": "embedding", "connections": [] }),
        // enabledModels narrowing.
        json!({
            "kindFilter": "webSearch",
            "connections": [{ "provider": "tavily", "isActive": true,
                              "providerSpecificData": { "enabledModels": [] } }]
        }),
        // Unknown kind passes every model through untyped-filtered.
        json!({ "kindFilter": "video", "connections": [] }),
        // A provider absent from PROVIDER_ORDER sorts last.
        json!({ "connections": [{ "provider": "not-a-provider", "isActive": true }] }),
        // Non-array disabled value (deviation: JS spreads a string).
        json!({ "kindFilter": "webSearch", "disabledModels": { "searxng": [] } }),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|c| {
            let groups = build_model_groups(&input_from(c));
            let values = collect_model_values(&groups);
            json!({
                "in": c,
                "groups": Value::Object(groups),
                "values": values,
            })
        })
        .collect();
    out.insert("buildModelGroups".into(), Value::Array(rows));

    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
