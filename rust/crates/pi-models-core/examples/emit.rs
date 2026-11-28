//! Emits pi-models-core results for `tests/compat/pi-models-crosscheck.mjs`.
//!
//! Each table entry carries its **input** next to the Rust output, so the
//! crosscheck feeds the very same input to the live JS module and compares the
//! outcome. No fixture list is duplicated between the two sides.
//!
//!   cargo run -q -p pi-models-core --example emit

use pi_models_core::*;
use serde_json::{json, Map, Value};

fn v_num(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null;
    }
    if x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_992.0 {
        return json!(x as i64);
    }
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

fn str_list(list: &[&str]) -> Value {
    json!(list)
}

fn main() {
    let mut out = Map::new();

    // --- constants ----------------------------------------------------------
    out.insert(
        "constants".into(),
        json!({
            "providerKey": PI_PROVIDER_KEY,
            "legacyProviderKey": PI_LEGACY_PROVIDER_KEY,
            "providerKeys": PI_PROVIDER_KEYS,
            "contextWindows": PI_CONTEXT_WINDOWS,
            "maxTokens": PI_MAX_TOKENS,
            "thinkingLevels": PI_THINKING_LEVELS,
            "defaultThinkingLevels": PI_DEFAULT_THINKING_LEVELS,
            "inputValues": PI_INPUT_VALUES,
            "levelValues": pi_level_values(),
            "defaultCaps": pi_default_caps(),
            "capLimits": pi_cap_limits(),
            "defaultContextWindow": v_num(PI_DEFAULT_CONTEXT_WINDOW),
            "defaultMaxTokens": v_num(PI_DEFAULT_MAX_TOKENS),
            "maxContextWindow": v_num(PI_MAX_CONTEXT_WINDOW),
            "maxMaxTokens": v_num(PI_MAX_MAX_TOKENS),
        }),
    );

    let level_values: Vec<Value> = PI_THINKING_LEVELS
        .iter()
        .map(|l| json!({ "level": l, "out": pi_level_value(l) }))
        .collect();
    out.insert("piLevelValue".into(), Value::Array(level_values));

    // --- formatTokens -------------------------------------------------------
    let tokens = [
        json!(1e6),
        json!(1.5e6),
        json!(2.5e6),
        json!(1_125_000),
        json!(1_000_000.005),
        json!(1_049_999),
        json!(1_999_999),
        json!(999_999),
        json!(1500),
        json!(1250),
        json!(0),
        json!(-1),
        json!(-1500),
        json!(null),
        json!("1500"),
        json!("1000000"),
        json!("abc"),
        json!(true),
        json!(false),
        json!([]),
        json!([1500]),
        json!([1, 2]),
        json!(0.5),
        json!(1e21),
        json!(1e30),
        json!(123_456_789),
    ];
    let rows: Vec<Value> = tokens
        .iter()
        .map(|t| json!({ "v": t, "out": format_tokens(t) }))
        .collect();
    out.insert("formatTokens".into(), Value::Array(rows));

    // --- sanitizeCap --------------------------------------------------------
    let caps: [(Value, f64, f64); 16] = [
        (json!("40000"), 200_000.0, 2_000_000.0),
        (json!("400000"), 200_000.0, 2_000_000.0),
        (json!(" 64 "), 200_000.0, 2_000_000.0),
        (json!("0x10"), 200_000.0, 2_000_000.0),
        (json!(400_000), 200_000.0, 2_000_000.0),
        (json!(400_000.5), 200_000.0, 2_000_000.0),
        (json!(true), 200_000.0, 2_000_000.0),
        (json!(false), 200_000.0, 2_000_000.0),
        (json!(null), 200_000.0, 2_000_000.0),
        (json!("nope"), 200_000.0, 2_000_000.0),
        (json!(0), 200_000.0, 2_000_000.0),
        (json!(-1), 200_000.0, 2_000_000.0),
        (json!(2_000_000), 200_000.0, 2_000_000.0),
        (json!(2_000_001), 200_000.0, 2_000_000.0),
        (json!([]), 64_000.0, 200_000.0),
        (json!([32000]), 64_000.0, 200_000.0),
    ];
    let rows: Vec<Value> = caps
        .iter()
        .map(|(v, f, m)| json!({ "v": v, "fallback": v_num(*f), "max": v_num(*m), "out": v_num(sanitize_cap(v, *f, *m)) }))
        .collect();
    out.insert("sanitizeCap".into(), Value::Array(rows));

    // --- capOptions ---------------------------------------------------------
    let option_cases: [(Vec<Value>, Value); 6] = [
        (
            vec![
                json!(200_000),
                json!(400_000),
                json!(600_000),
                json!(1_000_000),
            ],
            json!(400_000),
        ),
        (
            vec![
                json!(200_000),
                json!(400_000),
                json!(600_000),
                json!(1_000_000),
            ],
            json!(400_000.0),
        ),
        (
            vec![
                json!(200_000),
                json!(400_000),
                json!(600_000),
                json!(1_000_000),
            ],
            json!(300_000),
        ),
        (
            vec![json!(16_000), json!(32_000), json!(64_000), json!(128_000)],
            json!("32000"),
        ),
        (
            vec![json!(16_000), json!(32_000), json!(64_000), json!(128_000)],
            json!(20_000),
        ),
        (
            vec![json!(16_000), json!(32_000), json!(64_000), json!(128_000)],
            json!("abc"),
        ),
    ];
    let rows: Vec<Value> = option_cases
        .iter()
        .map(|(values, current)| {
            json!({
                "values": values,
                "current": current,
                "out": cap_options(values, current),
            })
        })
        .collect();
    out.insert("capOptions".into(), Value::Array(rows));

    // --- piModelCaps --------------------------------------------------------
    let caps_cases = [
        json!({}),
        json!({ "reasoning": true }),
        json!({ "input": ["text", "image"] }),
        json!({ "contextWindow": 400_000, "maxTokens": 32_000 }),
        json!({ "thinkingLevels": ["off", "high"] }),
        json!({ "extra": 1 }),
        json!(null),
    ];
    let rows: Vec<Value> = caps_cases
        .iter()
        .map(|c| json!({ "caps": c, "out": pi_model_caps(c) }))
        .collect();
    out.insert("piModelCaps".into(), Value::Array(rows));

    // --- readThinkingLevels -------------------------------------------------
    let maps = [
        json!(null),
        json!({}),
        json!({ "minimal": null }),
        json!({ "off": null, "xhigh": "xhigh" }),
        json!({ "xhigh": "xhigh", "max": null }),
        json!({ "nope": 1 }),
        json!([]),
        json!("map"),
        thinking_level_map_from_levels(&[json!("low"), json!("high"), json!("max")]),
    ];
    let rows: Vec<Value> = maps
        .iter()
        .map(|m| json!({ "map": m, "out": str_list(&read_thinking_levels(m)) }))
        .collect();
    out.insert("readThinkingLevels".into(), Value::Array(rows));

    // --- levelsFromServer ---------------------------------------------------
    let raws = [
        json!(["none", "low", "medium", "high"]),
        json!(["low", "high", "max"]),
        json!(["none", "minimal", "low", "medium", "high", "xhigh"]),
        json!(["max", "none", "high", "low"]),
        json!(["low", "low", "high"]),
        json!(["none", "thinking"]),
        json!(["low", "ultra"]),
        json!(["off"]),
        json!([]),
        json!(null),
        json!("low"),
        json!([1]),
        json!(["medium"]),
    ];
    let rows: Vec<Value> = raws
        .iter()
        .map(|r| {
            let out = levels_from_server(r);
            json!({
                "raw": r,
                "out": out.map_or(Value::Null, |l| str_list(&l)),
            })
        })
        .collect();
    out.insert("levelsFromServer".into(), Value::Array(rows));

    // --- thinkingLevelMapFromLevels -----------------------------------------
    let level_sets = [
        vec![json!("low"), json!("high"), json!("max")],
        vec![json!("off"), json!("high")],
        vec![
            json!("off"),
            json!("minimal"),
            json!("low"),
            json!("medium"),
            json!("high"),
            json!("xhigh"),
            json!("max"),
        ],
        vec![],
        vec![json!("high"), json!("bogus")],
    ];
    let rows: Vec<Value> = level_sets
        .iter()
        .map(|levels| {
            json!({
                "levels": levels,
                "out": thinking_level_map_from_levels(levels),
            })
        })
        .collect();
    out.insert("thinkingLevelMapFromLevels".into(), Value::Array(rows));

    // --- capsFromModelInfo --------------------------------------------------
    let infos = [
        json!(null),
        json!({}),
        json!({ "vision": true, "reasoning": true, "contextWindow": 400_000, "maxOutput": 32_000 }),
        json!({ "contextWindow": -1, "maxOutput": 9_000_000 }),
        json!({ "reasoning": true, "thinking_levels": ["none", "low", "high", "max"] }),
        json!({ "reasoning": true, "thinking_levels": ["low", "ultra"] }),
        json!({ "reasoning": true, "thinking_levels": [] }),
        json!({ "vision": "yes", "reasoning": 1 }),
        json!({ "contextWindow": "600000", "maxOutput": true }),
        json!({ "thinking_levels": "low", "vision": false }),
    ];
    let rows: Vec<Value> = infos
        .iter()
        .map(|i| json!({ "info": i, "out": caps_from_model_info(i) }))
        .collect();
    out.insert("capsFromModelInfo".into(), Value::Array(rows));

    // --- piInputHasImage ----------------------------------------------------
    let input_cases = [
        json!(null),
        json!({}),
        json!({ "input": ["text"] }),
        json!({ "input": ["text", "image"] }),
        json!({ "input": "image" }),
        json!({ "input": ["IMAGE"] }),
        json!({ "input": [] }),
    ];
    let rows: Vec<Value> = input_cases
        .iter()
        .map(|c| json!({ "caps": c, "out": pi_input_has_image(c) }))
        .collect();
    out.insert("piInputHasImage".into(), Value::Array(rows));

    // --- buildPiModelEntry --------------------------------------------------
    let entry_cases: [(&str, Value); 11] = [
        ("oc/muse-spark-1.2", json!({})),
        ("a/b", json!(null)),
        (
            "oc/union-alpha",
            json!({ "input": ["text", "image"], "reasoning": true }),
        ),
        (
            "oc/union-alpha",
            json!({ "reasoning": true, "thinkingLevels": ["off", "low", "medium", "high"] }),
        ),
        (
            "oc/union-alpha",
            json!({ "reasoning": true, "thinkingLevels": ["high"] }),
        ),
        ("oc/union-alpha", json!({ "reasoning": false })),
        (
            "oc/union-alpha",
            json!({ "reasoning": true, "thinkingLevels": null }),
        ),
        (
            "oc/union-alpha",
            json!({ "reasoning": true, "thinkingLevels": [] }),
        ),
        (
            "cmc/deepseek/deepseek-v4.1-flash",
            json!({ "contextWindow": 200000, "maxTokens": 64000, "input": ["text"], "reasoning": true, "thinkingLevels": ["off", "low", "high", "max"] }),
        ),
        (
            "oc/x",
            json!({ "input": ["text"], "reasoning": "yes", "thinkingLevels": ["high"] }),
        ),
        (
            "oc/y",
            json!({ "contextWindow": 900_000, "maxTokens": 16000, "input": ["image", "text"] }),
        ),
    ];
    let rows: Vec<Value> = entry_cases
        .iter()
        .map(|(id, caps)| json!({ "id": id, "caps": caps, "out": build_pi_model_entry(id, caps) }))
        .collect();
    out.insert("buildPiModelEntry".into(), Value::Array(rows));

    // --- readPiModels -------------------------------------------------------
    let cfgs = [
        json!(null),
        json!({}),
        json!({ "providers": {} }),
        json!({ "providers": { "5router": {} } }),
        json!({ "providers": { "5router": { "models": [] } } }),
        json!({ "providers": { "5router": { "models": "x" } } }),
        json!({ "providers": { "other": { "models": ["a"] } } }),
        json!({ "providers": { "5router": { "models": ["plain/string-entry"] } } }),
        json!({ "providers": { "5router": { "models": [
            "plain/string-entry",
            {
                "id": "oc/vision-thinker",
                "contextWindow": 600000,
                "maxTokens": 128000,
                "input": ["text", "image"],
                "reasoning": true,
                "thinkingLevelMap": { "minimal": null }
            }
        ] } } }),
        json!({ "providers": { "5router": { "models": [
            { "id": "m1" },
            { "contextWindow": 1 },
            { "id": "m2", "contextWindow": -5, "maxTokens": "32000", "reasoning": true, "input": ["image"], "thinkingLevelMap": { "xhigh": "xhigh" } },
            { "id": "m3", "thinkingLevelMap": {} }
        ] } } }),
        json!({ "providers": { "5router": { "models": [ { "id": "m", "thinkingLevelMap": [1] } ] } } }),
    ];
    let rows: Vec<Value> = cfgs
        .iter()
        .map(|c| {
            json!({
                "cfg": c,
                "out": read_pi_models(c).unwrap_or(Value::Null),
            })
        })
        .collect();
    out.insert("readPiModels".into(), Value::Array(rows));

    // --- sanitizePiInput ----------------------------------------------------
    let inputs = [
        json!(null),
        json!("text"),
        json!([]),
        json!({}),
        json!(["text", "image", "video", "text"]),
        json!(["video"]),
        json!(["image"]),
        json!([["text"], null, "text"]),
        json!(["IMAGE"]),
    ];
    let rows: Vec<Value> = inputs
        .iter()
        .map(|i| {
            json!({
                "input": i,
                "out": sanitize_pi_input(i).map_or(Value::Null, Value::Array),
            })
        })
        .collect();
    out.insert("sanitizePiInput".into(), Value::Array(rows));

    // --- sanitizePiThinkingLevelMap -----------------------------------------
    let maps = [
        json!(null),
        json!([]),
        json!("map"),
        json!({ "bogus": 1 }),
        json!({ "off": null, "minimal": "minimal", "low": 3, "xhigh": "xhigh", "unknownLevel": "nope", "high": { "nested": true } }),
        json!({ "max": "" }),
        json!({ "off": "none", "max": null }),
    ];
    let rows: Vec<Value> = maps
        .iter()
        .map(|m| {
            json!({
                "map": m,
                "out": sanitize_pi_thinking_level_map(m).map_or(Value::Null, Value::Object),
            })
        })
        .collect();
    out.insert("sanitizePiThinkingLevelMap".into(), Value::Array(rows));

    // --- sanitizePiModelCaps ------------------------------------------------
    let raws = [
        json!(null),
        json!({}),
        json!({ "contextWindow": 400000, "input": ["video", "audio"], "reasoning": "yes", "thinkingLevelMap": { "bogus": 1, "high": {} } }),
        json!({ "input": ["text", "image", "text"], "reasoning": true, "thinkingLevelMap": { "off": null, "minimal": "minimal", "nope": 1 } }),
        json!({ "input": ["text"], "reasoning": false, "thinkingLevelMap": null }),
        json!({ "input": [], "reasoning": false, "thinkingLevelMap": {} }),
        json!({ "input": "text", "reasoning": 1, "thinkingLevelMap": { "high": "high", "max": null } }),
    ];
    let rows: Vec<Value> = raws
        .iter()
        .map(|r| json!({ "raw": r, "out": sanitize_pi_model_caps(r) }))
        .collect();
    out.insert("sanitizePiModelCaps".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
