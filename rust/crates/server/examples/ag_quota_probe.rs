//! Crosscheck probe for `tests/compat/antigravity-quota-crosscheck.mjs`.
//!
//! Reads `{ now, entries, families }` on stdin and writes the Rust verdicts:
//! `blocks` for each cached entry, and `family_resolved`/`family_blocks` for
//! each `{ quotas, model }`. No transport, no DB — the same pure functions the
//! auth pre-filter calls.

use std::io::Read;

use serde_json::{json, Value};
use server::chat::antigravity_quota::blocks_now;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let input: Value = serde_json::from_str(&input).expect("json");
    let now = input.get("now").and_then(Value::as_i64).unwrap_or(0);

    let blocks: Vec<bool> = input
        .get("entries")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().map(|entry| blocks_now(entry, now)).collect())
        .unwrap_or_default();

    // The pre-filter's resolution step: `getAntigravityModelQuota(...) ||
    // quotas[model]`, then the same predicate.
    let mut family_resolved = Vec::new();
    let mut family_blocks = Vec::new();
    for case in input
        .get("families")
        .and_then(Value::as_array)
        .unwrap_or(&Vec::new())
    {
        let quotas = case.get("quotas");
        let model = case.get("model").and_then(Value::as_str).unwrap_or("");
        let resolved = usage_report_core::get_antigravity_model_quota(quotas, Some(model))
            .or_else(|| quotas.and_then(|q| q.get(model)).cloned());
        family_resolved.push(resolved.clone().unwrap_or(Value::Null));
        family_blocks.push(resolved.as_ref().is_some_and(|q| blocks_now(q, now)));
    }

    println!(
        "{}",
        json!({
            "blocks": blocks,
            "family_resolved": family_resolved,
            "family_blocks": family_blocks,
        })
    );
}
