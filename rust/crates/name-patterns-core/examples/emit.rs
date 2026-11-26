//! Emits name-patterns-core results for `tests/compat/name-patterns-crosscheck.mjs`.
//! Each row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p name-patterns-core --example emit

use name_patterns_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    out.insert(
        "patterns".into(),
        Value::Array(
            NAME_PATTERNS
                .iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("source".into(), Value::String(p.source.to_string()));
                    m.insert("flags".into(), Value::String(p.flags.to_string()));
                    Value::Object(m)
                })
                .collect(),
        ),
    );

    let ids = [
        // one per pattern
        "kimi-k2.5",
        "kimi-k2.5-thinking",
        "glm-4.6v",
        "glm-5",
        "minimax-m2.7",
        "gpt-5.4-mini",
        "gemini-3-pro",
        "grok-4",
        "deepseek-r1",
        "qwen3.5-max",
        // audit examples
        "deepseek-3-2",
        "gpt-4o-mini",
        "GPT-5",
        // first-match / overlap priorities
        "kimi-k2-thinking",
        "kimi-k2.5x",
        "glm-4.6vv",
        "glm-4v",
        "glm-04.6",
        "minimax-m2.7x",
        "minimax-m",
        "gpt-3.5-turbo",
        "qwen2.5-coder",
        "qwen.5",
        "qwen3",
        "qwen-3",
        // capitalisation variants
        "KIMI-K2.5",
        "Glm-4.6V",
        "QWeN3",
        "GEMINI-3-PRO",
        "DEEPSEEK-R1",
        // separators inside titleCase
        "gpt-a_b",
        "gpt-a--b",
        "gpt-_ a",
        "gpt-a b",
        "gpt-4o-mini-x",
        // empty / unmatched / anchors
        "",
        "gpt-",
        "-5",
        "qwen",
        "some-unknown-model",
        // whitespace and line terminators
        "gpt-5\n",
        "gpt-5\r",
        "gpt-5\r\n",
        "glm-5\n",
        "qwen3\n",
        "gpt-5\nx",
        "gpt-5\u{2028}",
        "gpt-a\u{2028}b",
        "gpt-a\u{feff}b",
        "gpt-a\u{85}b",
        "gpt-a\u{a0}b",
        "gpt-a\u{3000}b",
        // Unicode case and digit rules
        "gpt-É",
        "gpt-ßx",
        "gpt-ﬁx",
        "gpt-ǅx",
        "gpt-ǆemal",
        "gpt-\u{5f0}x",
        "gpt-\u{1f600}x",
        "gpt-\u{663}x",
        "gpt-\u{ff15}x",
        "glm-\u{17f}v",
        "\u{212a}imi-k2.5",
        // numeric-leading tokens in each generic family
        "gemini-2.5-pro",
        "grok-4-fast",
        "deepseek-v4.1-flash",
        "qwen2.5-vl",
    ];
    let rows: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "id": id, "out": derive_model_name(&json!(id)) }))
        .collect();
    out.insert("deriveModelName".into(), Value::Array(rows));

    // Non-string inputs must round-trip unchanged.
    let others = [
        ("null", Value::Null),
        ("number", json!(5)),
        ("zero", json!(0)),
        ("bool", json!(true)),
        ("array", json!(["gpt-5"])),
        ("object", json!({"id": "gpt-5"})),
    ];
    let rows: Vec<Value> = others
        .iter()
        .map(|(kind, v)| json!({ "kind": kind, "input": v, "out": derive_model_name(v) }))
        .collect();
    out.insert("nonString".into(), Value::Array(rows));

    // titleCase directly, so its whitespace set is compared without the family
    // prefixes hiding it.
    let words = [
        "a_b",
        "a--b",
        "a b",
        "a\u{feff}b",
        "a\u{85}b",
        "a\u{2028}b",
        "a\u{a0}b",
        "a\u{3000}b",
        "4o-mini",
        "3.5-turbo",
        "\u{5f0}x",
        "\u{1f600}x",
        "ßx",
        "ﬁx",
        "ǆemal",
        "\u{663}x",
        "\u{ff15}x",
        "  ",
        "",
        "a,,b",
    ];
    let rows: Vec<Value> = words
        .iter()
        .map(|w| json!({ "input": w, "out": title_case(w) }))
        .collect();
    out.insert("titleCase".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
