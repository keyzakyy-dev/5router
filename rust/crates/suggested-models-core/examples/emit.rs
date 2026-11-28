//! Emits `suggested-models-core` results for
//! `tests/compat/suggested-models-crosscheck.mjs`: the proxy URL, the cache
//! policy across a timeline, and the `json.data ?? []` shapes.
//!
//!   cargo run -q -p suggested-models-core --example emit

use serde_json::{json, Map, Value};
use suggested_models_core::*;

fn fetcher(v: &Value) -> Option<Fetcher> {
    Fetcher::from_value(v)
}

fn main() {
    let mut out = Map::new();
    out.insert("CACHE_TTL_MS".into(), json!(CACHE_TTL_MS));

    // --- request URL ------------------------------------------------------
    let fetchers = [
        json!({ "url": "https://api.example.com/v1/models", "type": "openai" }),
        json!({ "url": "https://api.example.com/v1/models?x=1&y=a b", "type": "openai-compatible" }),
        json!({ "url": "https://x/y?z=*~-._", "type": "a*b" }),
        json!({ "url": "https://ex.com/é/模型", "type": "t" }),
        json!({ "url": "", "type": "openai" }),
        json!({ "type": "openai" }),
        json!({ "url": "https://x" }),
        json!({ "url": 5, "type": "openai" }),
        json!(null),
    ];
    out.insert(
        "fetchers".into(),
        Value::Array(
            fetchers
                .iter()
                .map(|f| {
                    {
                        // The request URL only exists when the guard lets the
                        // fetcher through, so ask the cache what it would do.
                        let cache = SuggestedModelsCache::new();
                        let url = match cache.plan(fetcher(f).as_ref(), 0) {
                            Plan::Request { url, .. } => Some(url),
                            _ => None,
                        };
                        json!({
                            "in": f,
                            "parsed": fetcher(f).map(|x| json!({"url": x.url, "type": x.kind})),
                            "url": url,
                        })
                    }
                })
                .collect(),
        ),
    );

    // --- cache timeline ---------------------------------------------------
    //
    // A timeline is a list of steps. `fetch` asks the module for the models at a
    // given clock; `respond` makes the *next* network call answer with `body`
    // (or fail). Each `fetch` result is recorded as `{fetched, url, out}` so the
    // crosscheck can replay the identical script against the JS module with a
    // stubbed `fetch` and clock.
    let timelines: Vec<Value> = vec![
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": [{ "id": "m1" }] } },
                { "now": 1, "action": "fetch" },
                { "now": 599999, "action": "fetch" },
                { "now": 600000, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": false },
                { "now": 1, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": {} },
                { "now": 5, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": null } },
                { "now": 5, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": { "a": 1 } } },
                { "now": 5, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": [] } },
                { "now": 600000, "action": "fetch" },
                { "now": 600000, "action": "respond", "ok": true, "body": { "data": [{ "id": "m2" }] } },
                { "now": 600001, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://a", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": [{ "id": "m1" }] } },
                { "now": 10, "action": "fetch" },
                { "now": 10, "action": "respond", "ok": true, "body": { "data": [{ "id": "m9" }] } },
                { "now": 20, "action": "fetch" }
            ]
        }),
        json!({
            "fetcher": { "url": "https://b", "type": "openai" },
            "steps": [
                { "now": 0, "action": "fetch" },
                { "now": 0, "action": "respond", "ok": true, "body": { "data": [] } },
                { "now": 1, "action": "fetch" }
            ]
        }),
    ];

    let rows: Vec<Value> = timelines
        .iter()
        .map(|t| {
            let f = fetcher(&t["fetcher"]);
            let mut cache = SuggestedModelsCache::new();
            let mut next_body: Option<(bool, Value)> = None;
            let mut fetched_log: Vec<Value> = Vec::new();
            for step in t["steps"].as_array().unwrap() {
                let now = step["now"].as_u64().unwrap();
                if step["action"] == "fetch" {
                    match cache.plan(f.as_ref(), now) {
                        Plan::NoRequest => fetched_log
                            .push(json!({ "fetched": false, "url": Value::Null, "out": [] })),
                        Plan::Cached(data) => fetched_log
                            .push(json!({ "fetched": false, "url": Value::Null, "out": data })),
                        Plan::Request { url, key } => {
                            let out = match next_body.take() {
                                Some((true, body)) => cache.accept(&key, &body, now),
                                Some((false, _)) => {
                                    cache.accept_failure(&key);
                                    Value::Array(Vec::new())
                                }
                                None => Value::Array(Vec::new()),
                            };
                            fetched_log.push(json!({ "fetched": true, "url": url, "out": out }));
                        }
                    }
                } else {
                    next_body = Some((step["ok"].as_bool().unwrap_or(false), step["body"].clone()));
                }
            }
            json!({ "in": t, "log": fetched_log })
        })
        .collect();
    out.insert("timelines".into(), Value::Array(rows));

    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
