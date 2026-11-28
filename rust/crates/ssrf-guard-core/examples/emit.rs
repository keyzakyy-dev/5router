//! Emits `assert_public_url` verdicts for `tests/compat/ssrf-guard-crosscheck.mjs`.

use serde_json::{json, Map, Value};
use ssrf_guard_core::assert_public_url;

const TEST_URLS: &[&str] = &[
    // Literals that must be blocked.
    "http://localhost:20128/api",
    "http://localhost./api",
    "http://127.0.0.1:8080/v1",
    "http://127.0.0.1./v1",
    "http://0.0.0.0/",
    "http://10.0.0.1/status",
    "http://10.255.255.255/",
    "http://100.64.0.1/metadata",
    "http://100.127.255.255/",
    "http://169.254.169.254/latest/meta-data",
    "http://172.16.0.1/",
    "http://172.31.255.255/",
    "http://192.168.0.1/admin",
    "http://192.168.255.255/",
    "http://[::1]/",
    "http://[::]/",
    "http://[fe80::1]/",
    "http://[fc00::1]/",
    "http://[fd12:3456:789a::1]/",
    "http://[::ffff:127.0.0.1]/",
    "http://[::ffff:7f00:1]/",
    "http://[::ffff:10.0.0.1]/",
    "http://[64:ff9b::127.0.0.1]/",
    "http://[64:ff9b::7f00:1]/",
    "http://internal.service.internal/",
    "http://myhost.local/",
    "http://foo.localhost/",
    "http://ip6-localhost/",
    "http://ip6-loopback/",
    // Public targets that must pass.
    "https://api.openai.com/v1/chat/completions",
    "https://api.anthropic.com/v1/messages",
    "https://generativelanguage.googleapis.com/v1beta/models",
    "https://1.1.1.1/dns-query",
    "https://8.8.8.8/",
    "https://11.0.0.1/",
    "https://172.32.0.1/",
    "https://192.169.0.1/",
    "http://[2606:4700:4700::1111]/",
    "http://[2001:4860:4860::8888]/",
    "https://example.com/api/test",
];

fn main() {
    let mut cases = Vec::new();
    for url in TEST_URLS {
        let blocked = assert_public_url(url).is_err();
        cases.push(json!({
            "url": url,
            "blocked": blocked,
        }));
    }
    let mut out = Map::new();
    out.insert("cases".into(), Value::Array(cases));
    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
