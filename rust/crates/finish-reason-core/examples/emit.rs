//! Emits finish-reason-core results for `tests/compat/finish-reason-crosscheck.mjs`.
//! Each row carries its input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p finish-reason-core --example emit

use finish_reason_core::*;
use serde_json::{json, Map, Value};

/// The emitted form of `Option<Value>`: `None` (JS `undefined`) and
/// `Some(Value::Null)` (JS `null`) must stay distinguishable in JSON, which has
/// no `undefined`.
fn opt(v: Option<Value>) -> Value {
    match v {
        None => json!("__undefined__"),
        Some(v) => v,
    }
}

fn main() {
    let mut out = Map::new();

    let formats = [
        "claude",
        "commandcode",
        "gemini",
        "kiro",
        "ollama",
        "openai",
        "Claude",
        "GEMINI",
        "",
    ];

    let reasons: Vec<(&str, Value)> = vec![
        // constants per family
        ("stop", json!("stop")),
        ("length", json!("length")),
        ("tool_calls", json!("tool_calls")),
        ("content_filter", json!("content_filter")),
        ("end_turn", json!("end_turn")),
        ("max_tokens", json!("max_tokens")),
        ("tool_use", json!("tool_use")),
        ("stop_sequence", json!("stop_sequence")),
        ("refusal", json!("refusal")),
        ("tool-calls", json!("tool-calls")),
        ("content-filter", json!("content-filter")),
        ("error", json!("error")),
        // gemini constants in both cases
        ("STOP", json!("STOP")),
        ("MAX_TOKENS", json!("MAX_TOKENS")),
        ("SAFETY", json!("SAFETY")),
        ("RECITATION", json!("RECITATION")),
        ("BLOCKLIST", json!("BLOCKLIST")),
        ("PROHIBITED_CONTENT", json!("PROHIBITED_CONTENT")),
        ("safety", json!("safety")),
        ("OTHER", json!("OTHER")),
        // unknown / empty
        ("unknown", json!("unknown_xyz")),
        ("xyz", json!("xyz")),
        ("empty", json!("")),
        // non-strings
        ("null", Value::Null),
        ("zero", json!(0)),
        ("five", json!(5)),
        ("false", json!(false)),
        ("true", json!(true)),
        ("object", json!({"a": 1})),
        ("array", json!([])),
        ("arraySafety", json!(["SAFETY"])),
        ("arrayNumbers", json!([1, 2])),
    ];

    let rows: Vec<Value> = formats
        .iter()
        .flat_map(|format| {
            reasons.iter().map(move |(label, reason)| {
                let to = to_openai_finish(Some(reason), &json!(format));
                let from = from_openai_finish(Some(reason), &json!(format));
                json!({
                    "format": format,
                    "label": label,
                    "reason": reason,
                    "to": opt(to),
                    "from": opt(from),
                })
            })
        })
        .collect();
    out.insert("cases".into(), Value::Array(rows));

    // `undefined` as the reason: the source's `undefined || "stop"` is "stop",
    // and `fromOpenAIFinish(undefined, "openai")` returns undefined itself.
    let undef_rows: Vec<Value> = formats
        .iter()
        .map(|format| {
            let to = to_openai_finish(None, &json!(format));
            let from = from_openai_finish(None, &json!(format));
            json!({
                "format": format,
                "reason": null,
                "to": opt(to),
                "from": opt(from),
            })
        })
        .collect();
    out.insert("undefinedReason".into(), Value::Array(undef_rows));

    // Enum literals, straight from the imported constants.
    out.insert(
        "literals".into(),
        json!({
            "openai": {
                "stop": schema_translator::OPENAI_FINISH_STOP,
                "length": schema_translator::OPENAI_FINISH_LENGTH,
                "tool_calls": schema_translator::OPENAI_FINISH_TOOL_CALLS,
                "content_filter": schema_translator::OPENAI_FINISH_CONTENT_FILTER,
            },
            "claude": {
                "end_turn": schema_translator::CLAUDE_STOP_END_TURN,
                "max_tokens": schema_translator::CLAUDE_STOP_MAX_TOKENS,
                "tool_use": schema_translator::CLAUDE_STOP_TOOL_USE,
                "refusal": schema_translator::CLAUDE_STOP_REFUSAL,
            },
            "gemini": {
                "STOP": schema_translator::GEMINI_FINISH_STOP,
                "MAX_TOKENS": schema_translator::GEMINI_FINISH_MAX_TOKENS,
                "SAFETY": schema_translator::GEMINI_FINISH_SAFETY,
            },
        }),
    );

    println!("{}", Value::Object(out));
}
