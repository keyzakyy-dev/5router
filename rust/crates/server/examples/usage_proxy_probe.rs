//! Crosscheck probe for `tests/compat/usage-proxy-crosscheck.mjs`.
//!
//! Reads `{ urls, noProxy, proxies }` on stdin and prints the two pure decisions
//! `proxyAwareFetch` branches on, in the cartesian order the script builds.

use std::io::Read;

use serde_json::{json, Value};
use server::usage::proxy::{normalize_proxy_url, relay_headers_for, should_bypass_by_no_proxy};

fn strings(input: &Value, key: &str) -> Vec<String> {
    input
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|v| v.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).expect("stdin");
    let input: Value = serde_json::from_str(&input).expect("json");

    let urls = strings(&input, "urls");
    let no_proxy = strings(&input, "noProxy");
    let proxies = strings(&input, "proxies");

    let mut verdicts = Vec::with_capacity(urls.len() * no_proxy.len());
    for url in &urls {
        for suffix in &no_proxy {
            verdicts.push(should_bypass_by_no_proxy(url, suffix));
        }
    }
    let normalized: Vec<Value> = proxies
        .iter()
        .map(|raw| {
            normalize_proxy_url(raw)
                .map(Value::String)
                .unwrap_or(Value::Null)
        })
        .collect();

    // `x-relay-target` / `x-relay-path`, i.e. `new URL(u).protocol//host` and
    // `pathname + search`.
    let relay: Vec<Value> = urls
        .iter()
        .map(|url| match relay_headers_for(url) {
            Some((target, path)) => json!([target, path]),
            None => Value::Null,
        })
        .collect();

    println!(
        "{}",
        json!({ "noProxy": verdicts, "proxies": normalized, "relay": relay })
    );
}
