//! Emits proxy-pool-selection-core results for
//! `tests/compat/proxy-pool-selection-crosscheck.mjs`. Every row carries its
//! input so the crosscheck replays the same call in JS.
//!
//!   cargo run -q -p proxy-pool-selection-core --example emit

use proxy_pool_selection_core::*;
use serde_json::{json, Map, Value};

fn main() {
    let mut out = Map::new();

    // --- filterProxyPools ---------------------------------------------------
    let pool_sets = [
        json!([
            {"id": "a", "isActive": true},
            {"id": "b", "isActive": false},
            {"id": "c", "isActive": true},
            {"id": "d", "isActive": false},
            {"id": "e", "isActive": false}
        ]),
        json!([
            {"id": "x", "isActive": 1},
            {"id": "y", "isActive": "true"},
            {"id": "z", "isActive": null},
            {"id": "w"}
        ]),
        json!([]),
        json!(["a", "b"]),
    ];
    let statuses = [
        json!("all"),
        json!("enabled"),
        json!("disabled"),
        json!("ENABLED"),
        json!(null),
        json!(""),
    ];
    let mut rows = Vec::new();
    for (pi, pools) in pool_sets.iter().enumerate() {
        let list = pools.as_array().cloned().unwrap_or_default();
        for status in &statuses {
            rows.push(json!({
                "pools": pools,
                "status": status,
                "out": filter_proxy_pools(&list, status),
                "set": pi,
            }));
        }
    }
    out.insert("filterProxyPools".into(), Value::Array(rows));

    // --- getVisibleProxyPoolSelection --------------------------------------
    let sel_cases: Vec<(Value, Value)> = vec![
        (
            json!([{"id": "a", "isActive": true}, {"id": "b", "isActive": false}, {"id": "c", "isActive": true}, {"id": "d", "isActive": false}, {"id": "e", "isActive": false}]),
            json!(["a", "b", "gone", "e"]),
        ),
        (
            json!([{"id": "b", "isActive": false}, {"id": "d", "isActive": false}, {"id": "e", "isActive": false}]),
            json!(["a", "b", "gone", "e"]),
        ),
        (json!([]), json!(["a"])),
        (json!([{"id": "a"}]), json!([])),
        (json!([{"id": "a"}, {"id": "a"}, {"id": "b"}]), json!(["a"])),
        (json!([{"id": 1}, {"id": 2}]), json!([2])),
        (json!([{"id": "1"}]), json!([1])),
        (json!([{"name": "no-id"}]), json!(["a"])),
        (json!([{"id": null}]), json!([null])),
    ];
    let rows: Vec<Value> = sel_cases
        .iter()
        .map(|(pools, selected)| {
            let list = pools.as_array().cloned().unwrap_or_default();
            let sel = selected.as_array().cloned().unwrap_or_default();
            json!({
                "pools": pools,
                "selected": selected,
                "out": get_visible_proxy_pool_selection(&list, &sel),
            })
        })
        .collect();
    out.insert("getVisibleProxyPoolSelection".into(), Value::Array(rows));

    // --- updateProxyPoolSelection -------------------------------------------
    let base = json!([
        {"id": "a", "isActive": true},
        {"id": "b", "isActive": false},
        {"id": "c", "isActive": true},
        {"id": "d", "isActive": false},
        {"id": "e", "isActive": false}
    ]);
    let disabled = json!([
        {"id": "b", "isActive": false},
        {"id": "d", "isActive": false},
        {"id": "e", "isActive": false}
    ]);
    let update_cases: Vec<(Value, Value, Value)> = vec![
        (
            disabled.clone(),
            json!([]),
            json!({"id": "b", "anchorId": "e", "checked": true, "shiftKey": true}),
        ),
        (
            disabled.clone(),
            json!([]),
            json!({"id": "e", "anchorId": "b", "checked": true, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["a", "b", "c", "d", "e"]),
            json!({"id": "b", "anchorId": "d", "checked": false, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["a"]),
            json!({"id": "e", "anchorId": "a", "checked": true, "shiftKey": false}),
        ),
        (
            base.clone(),
            json!(["a", "e"]),
            json!({"id": "e", "checked": false}),
        ),
        (
            disabled.clone(),
            json!([]),
            json!({"id": "e", "anchorId": "a", "checked": true, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["a", "gone"]),
            json!({"id": "gone", "anchorId": "a", "checked": true, "shiftKey": true}),
        ),
        (base.clone(), json!([]), json!({"id": "c", "checked": true})),
        (
            base.clone(),
            json!([]),
            json!({"id": "c", "anchorId": null, "checked": true, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["a", "gone"]),
            json!({"id": "c", "checked": true, "shiftKey": false}),
        ),
        (
            base.clone(),
            json!(["a", "b"]),
            json!({"id": "b", "checked": 0, "shiftKey": false}),
        ),
        (
            base.clone(),
            json!(["a", "b"]),
            json!({"id": "b", "checked": "no", "shiftKey": false}),
        ),
        (
            base.clone(),
            json!(["a", "b"]),
            json!({"id": "b", "checked": "", "shiftKey": false}),
        ),
        (
            json!([{"id": "a"}, {"id": "a"}, {"id": "b"}]),
            json!([]),
            json!({"id": "b", "anchorId": "a", "checked": true, "shiftKey": true}),
        ),
        (
            json!([{"id": 1}, {"id": 2}]),
            json!([2]),
            json!({"id": 1, "checked": true, "shiftKey": false}),
        ),
        (
            json!([{"id": "1"}]),
            json!(["1"]),
            json!({"id": "1", "checked": false, "shiftKey": false}),
        ),
        (
            json!([{"name": "x"}, {"id": "b"}]),
            json!([]),
            json!({"id": "b", "anchorId": "x", "checked": true, "shiftKey": true}),
        ),
        (
            json!([]),
            json!(["a"]),
            json!({"id": "a", "checked": true, "shiftKey": false}),
        ),
        (
            json!([{"id": "a"}, {"id": "b"}, {"id": "c"}]),
            json!([]),
            json!({"id": "a", "anchorId": "c", "checked": true, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["a", "e"]),
            json!({"id": "c", "anchorId": "a", "checked": false, "shiftKey": true}),
        ),
        (
            base.clone(),
            json!(["c"]),
            json!({"id": "c", "anchorId": "c", "checked": true, "shiftKey": true}),
        ),
    ];
    let rows: Vec<Value> = update_cases
        .iter()
        .map(|(pools, selected, opts)| {
            let list = pools.as_array().cloned().unwrap_or_default();
            let sel = selected.as_array().cloned().unwrap_or_default();
            json!({
                "pools": pools,
                "selected": selected,
                "opts": opts,
                "out": update_from_options(&list, &sel, opts),
            })
        })
        .collect();
    out.insert("updateProxyPoolSelection".into(), Value::Array(rows));

    println!("{}", Value::Object(out));
}
