//! Emits `provider-icon-core` results for
//! `tests/compat/provider-icon-crosscheck.mjs`.
//!
//!   cargo run -q -p provider-icon-core --example emit

use provider_icon_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    // Every alias plus the ids it must resolve to, so the crosscheck compares the
    // whole table rather than one example.
    out.insert("ICON_ALIASES".into(), json!(ICON_ALIASES));

    // One scenario per module-instance: a list of operations applied in order,
    // then every probed id resolved. This is what makes the failure-set semantics
    // (mark id, mark alias, mark empty) observable.
    let scenarios: Vec<Value> = vec![
        json!({ "mark": [], "probe": ["claude", "perplexity-agent", "perplexity", "openai", "chatgpt-web", "  Claude  ", "PERPLEXITY-AGENT", "", "   ", null] }),
        json!({ "mark": ["perplexity-agent"], "probe": ["perplexity-agent", "perplexity"] }),
        json!({ "mark": ["openai"], "probe": ["openai", "chatgpt-web"] }),
        json!({ "mark": ["chatgpt-web"], "probe": ["chatgpt-web", "openai"] }),
        json!({ "mark": ["  "], "probe": ["claude"] }),
        json!({ "mark": [null], "probe": ["claude"] }),
        json!({ "mark": ["minimax"], "probe": ["minimax-code", "minimax-code-global", "minimax"] }),
        json!({ "mark": ["Not-Real"], "probe": ["not-real", "Not-Real"] }),
        json!({ "mark": ["claude", "claude"], "probe": ["claude"] }),
    ];

    let rows: Vec<Value> = scenarios
        .iter()
        .map(|s| {
            let mut r = IconResolver::new();
            for m in s["mark"].as_array().unwrap() {
                r.mark_missing(m.as_str());
            }
            let probes: Vec<Value> = s["probe"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    let id = p.as_str();
                    json!({
                        "in": p,
                        "resolve": r.resolve(id),
                        "src": r.src(id),
                    })
                })
                .collect();
            json!({
                "in": s,
                "probe": probes,
                "missingCount": r.missing_count(),
            })
        })
        .collect();
    out.insert("scenarios".into(), Value::Array(rows));

    // Sessions must not share the failure set (the JS module is per page).
    let mut a = IconResolver::new();
    a.mark_missing(Some("claude"));
    let b = IconResolver::new();
    out.insert(
        "independentSessions".into(),
        json!({
            "a": a.resolve(Some("claude")),
            "b": b.resolve(Some("claude")),
        }),
    );

    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
