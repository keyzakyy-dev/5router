//! Emits provider-custom-models-core results for
//! `tests/compat/provider-custom-models-crosscheck.mjs`. Each row carries the
//! input next to the output so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p provider-custom-models-core --example emit

use provider_custom_models_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    // --- applyQoderModelNames ----------------------------------------------
    // `sameRef` is true when the JS returns the original array identity; the
    // Rust `None` means exactly that.
    let cases: Vec<(&str, Value, Value, &str)> = vec![
        (
            "savedName",
            json!([{"id":"qmodel_latest","name":"Qwen3.7-Max","contextLength":200000}]),
            json!([{"providerAlias":"qdcn","id":"qmodel_latest","name":"Qwen4-Max-Preview","type":"llm"}]),
            "qdcn",
        ),
        (
            "kindField",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qd","id":"m","name":"new","kind":"llm"}]),
            "qd",
        ),
        (
            "wrongProvider",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"other","id":"m","name":"new"}]),
            "qd",
        ),
        (
            "wrongModality",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qdcn","id":"m","name":"new","type":"tts"}]),
            "qdcn",
        ),
        (
            "otherAlias",
            json!([{"id":"m","name":"orig"}]),
            json!([]),
            "other",
        ),
        (
            "otherAliasWithMatch",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qd","id":"m","name":"new"}]),
            "other",
        ),
        (
            "sameNameAsId",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qdcn","id":"m","name":"m"}]),
            "qdcn",
        ),
        (
            "emptyName",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qdcn","id":"m","name":""}]),
            "qdcn",
        ),
        (
            "noName",
            json!([{"id":"m","name":"orig"}]),
            json!([{"providerAlias":"qdcn","id":"m"}]),
            "qdcn",
        ),
        (
            "lastWins",
            json!([{"id":"m","name":"orig"}]),
            json!([
                {"providerAlias":"qdcn","id":"m","name":"first"},
                {"providerAlias":"qdcn","id":"m","name":"second"}
            ]),
            "qdcn",
        ),
        (
            "unmatchedModelKept",
            json!([{"id":"a","name":"A"},{"id":"b","name":"B","extra":1}]),
            json!([{"providerAlias":"qdcn","id":"a","name":"A2"}]),
            "qdcn",
        ),
        (
            "emptyModels",
            json!([]),
            json!([{"providerAlias":"qdcn","id":"m","name":"x"}]),
            "qdcn",
        ),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|(name, models, custom, alias)| {
            let list = models.as_array().cloned().unwrap_or_default();
            let custom_list = custom.as_array().cloned().unwrap_or_default();
            match apply_qoder_model_names(&list, &custom_list, alias) {
                None => json!({
                    "name": name, "models": models, "customModels": custom,
                    "providerAlias": alias, "sameRef": true, "out": null
                }),
                Some(result) => json!({
                    "name": name, "models": models, "customModels": custom,
                    "providerAlias": alias, "sameRef": false, "out": result
                }),
            }
        })
        .collect();
    out.insert("applyQoderModelNames".into(), Value::Array(rows));

    // --- getProviderCustomModelRows ----------------------------------------
    let option_sets = [
        json!({}),
        json!({ "providerAlias": "ollama" }),
        json!({
            "customModels": [
                {"providerAlias": "ollama", "id": "minimax-m2.5", "type": "llm", "name": "MiniMax M2.5"},
                {"providerAlias": "opencode-go", "id": "minimax-m2.5", "type": "llm", "name": "MiniMax M2.5"}
            ],
            "providerAlias": "ollama"
        }),
        json!({
            "customModels": [
                {"providerAlias": "ollama", "id": "minimax-m2.5", "type": "llm", "name": "MiniMax M2.5"}
            ],
            "providerAlias": "opencode-go"
        }),
        json!({
            "customModels": [
                {"providerAlias": "ollama", "id": "minimax-m2.5", "type": "llm", "name": "MiniMax M2.5"},
                {"providerAlias": "opencode-go", "id": "minimax-m2.5", "type": "llm", "name": "MiniMax M2.5"}
            ],
            "providerAlias": "opencode-go"
        }),
        // The source test's "the saved Qoder record names a built-in model" case.
        json!({
            "customModels": [{"providerAlias": "qdcn", "id": "qmodel_latest", "name": "Qwen4-Max-Preview", "type": "llm"}],
            "providerAlias": "qdcn",
            "builtInModels": [{"id": "qmodel_latest", "name": "Qwen3.7-Max", "contextLength": 200000}]
        }),
        json!({ "customModels": [], "modelAliases": {"b": "p/b", "1": "p/one", "0": "p/zero"}, "providerAlias": "p" }),
        json!({
            "customModels": [{"providerAlias": "ollama", "id": "custom-a", "type": "llm", "name": "Custom A"}],
            "modelAliases": {
                "custom-a": "ollama/custom-a",
                "legacy-b": "ollama/legacy-b",
                "other-provider": "opencode-go/legacy-b"
            },
            "providerAlias": "ollama"
        }),
        json!({
            "customModels": [
                {"providerAlias": "ollama", "id": "llama3", "type": "llm", "name": "Llama 3"},
                {"providerAlias": "ollama", "id": "custom-image", "type": "image", "name": "Custom Image"},
                {"providerAlias": "ollama", "id": "custom-llm", "type": "llm", "name": "Custom LLM"}
            ],
            "providerAlias": "ollama",
            "builtInModels": [{"id": "llama3"}],
            "type": "llm"
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "x"}],
            "modelAliases": {"x": "p/x"},
            "providerAlias": "p",
            "includeLegacyAliases": false
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "x"}],
            "modelAliases": {"x": "p/x"},
            "providerAlias": "p",
            "includeLegacyAliases": 0
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "x", "type": "image"}],
            "modelAliases": {"x": "p/x"},
            "providerAlias": "p",
            "type": ""
        }),
        json!({
            "customModels": [
                {"providerAlias": "p", "id": "noName"},
                {"providerAlias": "p", "id": "nullName", "name": null},
                {"providerAlias": "p", "id": "emptyName", "name": ""},
                {"providerAlias": "p", "id": "zeroKind", "kind": 0, "type": "tts"},
                {"providerAlias": "p", "id": "falseKind", "kind": false},
                {"providerAlias": "p", "id": "numKind", "kind": 7}
            ],
            "providerAlias": "p",
            "type": ""
        }),
        json!({
            "customModels": [
                {"providerAlias": "p", "id": "dup", "name": "first"},
                {"providerAlias": "p", "id": "dup", "name": "second"},
                {"providerAlias": "p", "name": "no id"},
                {"providerAlias": "p", "id": ""}
            ],
            "providerAlias": "p"
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "x"}],
            "modelAliases": {"1": "p/one", "b": "p/b", "0": "p/zero", "a": "p/a", "2": "q/two"}
        , "providerAlias": "p"}),
        json!({
            "customModels": [],
            "modelAliases": {"a": "p/a", "b": 5, "c": "p/c", "nested": {"d": "p/d"}},
            "providerAlias": "p"
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "x"}],
            "modelAliases": {"x": "p/x", "y": "p/"},
            "providerAlias": "p"
        }),
        json!({
            "customModels": [{"providerAlias": "p", "id": 3}],
            "modelAliases": {"3": "p/3"},
            "providerAlias": "p"
        }),
        json!({ "customModels": [], "providerAlias": "p" }),
        // No providerAlias at all: an alias-less model still matches, and the
        // full model comes out "undefined/…" as the template literal does.
        json!({ "customModels": [{"id": "m"}] }),
        json!({
            "customModels": [{"providerAlias": "p", "id": "inbuilt"}],
            "modelAliases": {"inbuilt": "p/inbuilt"},
            "providerAlias": "p",
            "builtInModels": [{"id": "inbuilt"}]
        }),
    ];
    let rows: Vec<Value> = option_sets
        .iter()
        .map(|o| json!({ "options": o, "out": get_provider_custom_model_rows(o) }))
        .collect();
    out.insert("getProviderCustomModelRows".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
