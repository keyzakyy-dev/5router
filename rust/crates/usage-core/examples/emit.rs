//! Emits usage-core results for `tests/compat/usage-crosscheck.mjs`.
//! Each row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p usage-core --example emit

use serde_json::{json, Map, Value};
use usage_core::{build_usage, to_openai_usage};

/// `undefined` in the source; JSON has no such value.
const UNDEF: &str = "__undefined__";

fn arg(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or_else(|| json!(UNDEF))
}

fn main() {
    let mut out = Map::new();

    // Each case is the argument object plus the three optional token values as
    // the emitter saw them, so the crosscheck can rebuild the same call.
    let cases: Vec<Value> = vec![
        // the source callers' shape
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3}),
        json!({"promptTokens": 100, "completionTokens": 20, "totalTokens": 120, "cachedTokens": 30}),
        // cache zero / negative / null / absent
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 0}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": -1}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": null}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cacheCreationTokens": 0}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "reasoningTokens": 0}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "reasoningTokens": 9}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "reasoningTokens": -3}),
        // each cache positive, alone and together
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 4}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cacheCreationTokens": 7}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 4, "cacheCreationTokens": 7}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 4, "cacheCreationTokens": 7, "reasoningTokens": 9}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 0, "cacheCreationTokens": 7, "reasoningTokens": 0}),
        // non-number values pass through verbatim
        json!({"promptTokens": "abc", "completionTokens": 2, "totalTokens": 3}),
        json!({"promptTokens": null, "completionTokens": 2, "totalTokens": 3}),
        json!({"promptTokens": true, "completionTokens": false, "totalTokens": "3"}),
        json!({"promptTokens": 1.5, "completionTokens": 2.5, "totalTokens": 4}),
        json!({"promptTokens": [1], "completionTokens": {"a": 1}, "totalTokens": 3}),
        // cache guards with non-number values
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": "5"}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": "abc"}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": "0"}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": true}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": false}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": []}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": [3]}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": [0]}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": {}}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": 2.5}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": " 5 "}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cachedTokens": "0x10"}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "reasoningTokens": "8"}),
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "cacheCreationTokens": "3"}),
        // missing promptTokens / completionTokens / totalTokens entirely
        json!({"completionTokens": 2, "totalTokens": 3}),
        json!({"promptTokens": 1, "totalTokens": 3}),
        json!({"promptTokens": 1, "completionTokens": 2}),
        json!({}),
        // extra keys are ignored
        json!({"promptTokens": 1, "completionTokens": 2, "totalTokens": 3, "foo": 9}),
        // null everything the source touches
        json!({"promptTokens": null, "completionTokens": null, "totalTokens": null,
               "cachedTokens": null, "cacheCreationTokens": null, "reasoningTokens": null}),
    ];

    let rows: Vec<Value> = cases
        .iter()
        .map(|case| {
            let get = |k: &str| case.as_object().and_then(|o| o.get(k));
            let result = build_usage(
                get("promptTokens"),
                get("completionTokens"),
                get("totalTokens"),
                get("cachedTokens"),
                get("cacheCreationTokens"),
                get("reasoningTokens"),
            );
            json!({
                "args": case,
                // The three token arguments as the Rust API saw them, so the
                // crosscheck can tell `undefined` from a missing key.
                "promptTokens": arg(get("promptTokens")),
                "completionTokens": arg(get("completionTokens")),
                "totalTokens": arg(get("totalTokens")),
                "cachedTokens": arg(get("cachedTokens")),
                "cacheCreationTokens": arg(get("cacheCreationTokens")),
                "reasoningTokens": arg(get("reasoningTokens")),
                "out": result,
            })
        })
        .collect();
    out.insert("cases".into(), Value::Array(rows));

    // --- toOpenAIUsage ---------------------------------------------------
    let kinds = [
        "claude",
        "gemini",
        "kiro",
        "ollama",
        "commandcode",
        "unknown",
        "",
    ];
    let raws: Vec<Value> = vec![
        json!({"input_tokens":10,"output_tokens":5}),
        json!({"input_tokens":1}),
        json!({"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":3,"cache_creation_input_tokens":2}),
        json!({"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":30,"cache_creation_input_tokens":10}),
        json!({"input_tokens":0,"output_tokens":0}),
        json!({"input_tokens":-5,"output_tokens":-3}),
        json!({}),
        json!([]),
        json!([1, 2]),
        json!({"input_tokens":null,"output_tokens":null}),
        json!({"input_tokens":"10","output_tokens":"5"}),
        json!({"input_tokens":1.5,"output_tokens":2.5}),
        // gemini shapes
        json!({"promptTokenCount":10,"candidatesTokenCount":5,"totalTokenCount":15,"cachedContentTokenCount":4}),
        json!({"promptTokenCount":100,"candidatesTokenCount":0,"thoughtsTokenCount":0,"totalTokenCount":150}),
        json!({"promptTokenCount":100,"candidatesTokenCount":0,"thoughtsTokenCount":20,"totalTokenCount":150}),
        json!({"promptTokenCount":200,"candidatesTokenCount":0,"totalTokenCount":100}),
        json!({"promptTokenCount":1,"candidatesTokenCount":0,"thoughtsTokenCount":0,"totalTokenCount":0}),
        // kiro chain
        json!({"inputTokens":10,"outputTokens":5}),
        json!({"inputTokens":100,"outputTokens":50}),
        json!({"inputTokens":500,"outputTokens":100,"cache_read_input_tokens":200,"cache_creation_input_tokens":50}),
        json!({"inputTokens":10,"outputTokens":5,"cache_read_input_tokens":3}),
        json!({"inputTokens":10,"outputTokens":5,"cachedTokens":4}),
        json!({"inputTokens":10,"outputTokens":5,"cached_tokens":6}),
        json!({"inputTokens":10,"outputTokens":5,"cache_read_input_tokens":0,"cachedTokens":0,"cached_tokens":6}),
        json!({"inputTokens":10,"outputTokens":5,"cache_read_input_tokens":0,"cachedTokens":4}),
        json!({"inputTokens":10,"outputTokens":5,"cache_read_input_tokens":0}),
        json!({"inputTokens":10,"outputTokens":5,"cache_creation_input_tokens":7}),
        // ollama
        json!({"prompt_eval_count":8,"eval_count":3}),
        json!({"prompt_eval_count":8,"eval_count":3,"prompt_eval_cached_count":2}),
        // commandcode
        json!({"inputTokens":10,"outputTokens":5}),
        json!({"inputTokens":100,"outputTokens":50}),
        json!({"inputTokens":500,"outputTokens":100,"cache_read_input_tokens":200,"cache_creation_input_tokens":50}),
        json!({"inputTokens":10,"outputTokens":5,"totalTokens":99}),
        json!({"inputTokens":10,"outputTokens":5,"totalTokens":"99"}),
        json!({"inputTokens":10,"outputTokens":5,"inputTokenDetails":{"cacheReadTokens":3,"cacheWriteTokens":2}}),
        json!({"inputTokens":10,"outputTokens":5,"inputTokenDetails":null}),
        json!({"inputTokens":10,"outputTokens":5,"inputTokenDetails":"x"}),
        // raw that must answer null
        Value::Null,
        json!(5),
        json!(true),
        json!(false),
        json!("str"),
        json!(""),
        // finite inputs whose arithmetic overflows to Infinity / NaN
        json!({"input_tokens":1e308,"output_tokens":1,"cache_read_input_tokens":1e308}),
        json!({"prompt_eval_count":1e308,"eval_count":1e308}),
        json!({"promptTokenCount":1e308,"candidatesTokenCount":0,"thoughtsTokenCount":1e308,"totalTokenCount":1e308}),
        json!({"inputTokens":1e308,"outputTokens":1e308}),
        json!({"input_tokens":1e308,"output_tokens":1,"cache_creation_input_tokens":1e308}),
    ];

    let rows: Vec<Value> = kinds
        .iter()
        .flat_map(|kind| {
            raws.iter().map(move |raw| {
                json!({
                    "kind": kind,
                    "raw": raw,
                    "out": to_openai_usage(raw, kind),
                })
            })
        })
        .collect();
    out.insert("toOpenAIUsage".into(), Value::Array(rows));

    // --- usageTracking (ADR-058) -------------------------------------------
    // Each block emits its inputs and outputs in lockstep with the JS list in
    // `tests/compat/usage-tracking-crosscheck.mjs`.
    use usage_core::tracking::*;

    let buffer_cases: Vec<Value> = vec![
        json!({"prompt_tokens": 10, "completion_tokens": 5}),
        json!({"input_tokens": 10, "output_tokens": 5}),
        json!({"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}),
        json!({"input_tokens": 1, "total_tokens": 3}),
        json!({"prompt_tokens": "5"}),
        json!({"input_tokens": null}),
        json!({}),
        json!({"prompt_tokens": 1.5, "completion_tokens": 2.5}),
        json!(null),
        json!([1, 2]),
    ];
    out.insert(
        "addBuffer".into(),
        Value::Array(buffer_cases.iter().map(add_buffer_to_usage).collect()),
    );

    let normalize_cases: Vec<Value> = vec![
        json!({"prompt_tokens": "12", "completion_tokens": "x"}),
        json!({"prompt_tokens": null}),
        json!({"prompt_tokens": 1, "completion_tokens": 0, "total_tokens": 1}),
        json!({"cache_read_input_tokens": "3", "cache_creation_input_tokens": 4}),
        json!({"prompt_tokens_details": {"cached_tokens": 7}, "x": 1}),
        json!({"prompt_tokens_details": null}),
        json!({"prompt_tokens": true}),
        json!({}),
        json!(null),
        json!(5),
        json!([1]),
    ];
    out.insert(
        "normalize".into(),
        Value::Array(
            normalize_cases
                .iter()
                .map(|v| normalize_usage(v).unwrap_or(Value::Null))
                .collect(),
        ),
    );

    let canonical_cases: Vec<Value> = vec![
        json!({"prompt_tokens": 10, "completion_tokens": 4, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 2}),
        json!({"prompt_tokens": 10, "completion_tokens": 4, "cache_read_input_tokens": 3}),
        json!({"input_tokens": 10, "output_tokens": 4, "cache_read_input_tokens": 3}),
        json!({"prompt_tokens": 10, "completion_tokens": 4, "cached_tokens": 3, "cache_read_input_tokens": 9}),
        json!({"prompt_tokens": 10, "completion_tokens": 4, "prompt_tokens_details": {"cached_tokens": 3}}),
        json!({"prompt_tokens": 10, "completion_tokens": 4, "prompt_tokens_details": {"cache_creation_tokens": 3}}),
        json!({"prompt_tokens": 10, "completion_tokens": 4, "reasoning_tokens": 7}),
        json!({"prompt_tokens": "10", "completion_tokens": "x"}),
        json!({}),
        json!(null),
        json!([]),
    ];
    out.insert(
        "canonicalize".into(),
        Value::Array(
            canonical_cases
                .iter()
                .map(|v| canonicalize_usage(v).unwrap_or(Value::Null))
                .collect(),
        ),
    );

    let valid_cases: Vec<Value> = vec![
        json!({"prompt_tokens": 1}),
        json!({"prompt_tokens": 0}),
        json!({"input_tokens": 2}),
        json!({"promptTokenCount": 3}),
        json!({"prompt_tokens": "5"}),
        json!({"prompt_tokens": -1}),
        json!({}),
        json!(null),
    ];
    out.insert(
        "hasValid".into(),
        Value::Array(
            valid_cases
                .iter()
                .map(|v| Value::Bool(has_valid_usage(v)))
                .collect(),
        ),
    );

    let extract_cases: Vec<Value> = vec![
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 7, "output_tokens": 1}}}),
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 7, "cache_read_input_tokens": 3}}}),
        json!({"type": "message_start", "message": {}}),
        json!({"type": "message_delta", "usage": {"output_tokens": 5}}),
        json!({"type": "message_delta", "usage": null}),
        json!({"type": "response.completed", "response": {"usage": {"input_tokens": 9, "output_tokens": 2, "input_tokens_details": {"cached_tokens": 4}}}}),
        json!({"type": "response.done", "response": {"usage": {"input_tokens": 0, "prompt_tokens": 9, "completion_tokens": 3}}}),
        json!({"usage": {"prompt_tokens": 9, "completion_tokens": 2, "prompt_tokens_details": {"cached_tokens": 4}}}),
        json!({"usage": {"prompt_tokens": 9, "prompt_cache_hit_tokens": 6}}),
        json!({"usage": {"completion_tokens": 2}}),
        json!({"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2, "totalTokenCount": 7, "cachedContentTokenCount": 1, "thoughtsTokenCount": 3}}),
        json!({"response": {"usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2}}}),
        json!({"usageMetadata": null}),
        json!({"done": true, "prompt_eval_count": 10, "eval_count": 5}),
        json!({"done": true, "prompt_eval_count": 10, "eval_count": 5, "prompt_eval_cached_count": 4}),
        json!({"done": true, "prompt_eval_count": "10"}),
        json!({"done": false, "prompt_eval_count": 10}),
        json!({"type": "ping"}),
        json!(null),
        json!("str"),
    ];
    out.insert(
        "extract".into(),
        Value::Array(
            extract_cases
                .iter()
                .map(|v| extract_usage(v).unwrap_or(Value::Null))
                .collect(),
        ),
    );

    let merge_cases: Vec<(Option<Value>, Option<Value>)> = vec![
        (
            Some(json!({"prompt_tokens": 100, "completion_tokens": 1})),
            Some(json!({"prompt_tokens": 40, "cache_read_input_tokens": 60})),
        ),
        (
            Some(json!({"prompt_tokens": 100, "cache_read_input_tokens": 1})),
            Some(json!({"prompt_tokens": 40, "cache_read_input_tokens": 60})),
        ),
        (
            Some(json!({"prompt_tokens": 5})),
            Some(json!({"prompt_tokens": 9})),
        ),
        (
            Some(json!({"prompt_tokens": 5, "prompt_tokens_details": {"cached_tokens": 1}})),
            Some(json!({"prompt_tokens_details": {"cached_tokens": 3}})),
        ),
        (
            Some(json!({"prompt_tokens": 5})),
            Some(json!({"prompt_tokens": "7"})),
        ),
        (None, Some(json!({"a": 1}))),
        (Some(json!({"a": 1})), None),
        (None, None),
        (Some(json!(null)), Some(json!({"a": 1}))),
    ];
    out.insert(
        "merge".into(),
        Value::Array(
            merge_cases
                .iter()
                .map(|(p, n)| merge_usage(p.as_ref(), n.as_ref()).unwrap_or(Value::Null))
                .collect(),
        ),
    );

    let estimate_cases: Vec<(Value, f64)> = vec![
        (json!({}), 0.0),
        (
            json!({"messages": [{"role": "user", "content": "hello"}]}),
            12.0,
        ),
        (json!({"s": "😀"}), 100.0),
        (json!(null), 5.0),
        (json!([]), 3.0),
        (json!({"a": 1}), -4.0),
        (json!({"a": 1}), 4.0),
        (json!({"a": 1}), 3.9),
    ];
    out.insert(
        "estimates".into(),
        Value::Array(
            estimate_cases
                .iter()
                .map(|(body, len)| {
                    json!({
                        "input": estimate_input_tokens(body),
                        "output": estimate_output_tokens(*len),
                        "usageOpenai": estimate_usage(body, *len, "openai"),
                        "usageClaude": estimate_usage(body, *len, "claude"),
                    })
                })
                .collect(),
        ),
    );

    let filter_cases: Vec<(&str, Value)> = vec![
        (
            "claude",
            json!({"prompt_tokens": 1, "input_tokens": 2, "output_tokens": 3, "estimated": true, "cache_read_input_tokens": 4, "x": 5}),
        ),
        (
            "gemini",
            json!({"promptTokenCount": 1, "candidatesTokenCount": 2, "totalTokenCount": 3, "prompt_tokens": 9}),
        ),
        (
            "gemini-cli",
            json!({"promptTokenCount": 1, "thoughtsTokenCount": 2, "prompt_tokens": 9}),
        ),
        (
            "antigravity",
            json!({"promptTokenCount": 1, "cachedContentTokenCount": 2}),
        ),
        (
            "openai-responses",
            json!({"input_tokens": 1, "output_tokens": 2, "prompt_tokens": 9, "input_tokens_details": {"x": 1}}),
        ),
        (
            "openai-response",
            json!({"input_tokens": 1, "prompt_tokens": 9}),
        ),
        (
            "openai",
            json!({"prompt_tokens": 1, "cached_tokens": 2, "input_tokens": 9, "estimated": false}),
        ),
        (
            "kiro",
            json!({"prompt_tokens": 1, "completion_tokens": 0, "total_tokens": 1}),
        ),
        ("ollama", json!({})),
        ("nonsense", json!({"prompt_tokens": 1})),
    ];
    out.insert(
        "filter".into(),
        Value::Array(
            filter_cases
                .iter()
                .map(|(format, usage)| filter_usage_for_format(usage, format))
                .collect(),
        ),
    );

    println!("{}", Value::Object(out));
}
