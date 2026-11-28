//! Port of `src/shared/utils/providerModelsFetcher.js`.
//!
//! `fetchSuggestedModels(fetcher)` asks `/api/providers/suggested-models` (a
//! backend proxy — no CORS) for a provider's suggested model list and caches the
//! answer per `fetcher.url` for ten minutes.
//!
//! The source is a browser module: the only non-pure parts are `fetch` and the
//! clock. Both are seams here, so the cache policy, the query string and the
//! response shape can be checked without a network or a real clock, and the
//! caller supplies the transport the way it supplies `fetch` today.
//!
//! # Quirks reproduced
//!
//! * `if (!fetcher?.url || !fetcher?.type) return []` — a missing **or empty**
//!   either field is an empty result with **no** request and **no** cache write.
//! * The cache key is the **url alone**: two fetchers with the same url but a
//!   different `type` share one entry, so the second never sees its own type.
//! * A non-ok response is `[]` and is **not** cached, so the next call retries.
//! * A thrown transport error is `[]`, also not cached.
//! * `json.data ?? []` — a missing/null `data` becomes `[]`, a non-array `data`
//!   is passed through as-is (`"x"`, `{}`), because `??` is not an array check.
//! * The TTL is 10 minutes from the moment the response was **accepted**; an
//!   entry is valid while `now < expiresAt`, so exactly 10 minutes later it is
//!   stale.

use std::collections::HashMap;

use serde_json::{json, Value};

/// `CACHE_TTL_MS`.
pub const CACHE_TTL_MS: u64 = 10 * 60 * 1000;

/// `/api/providers/suggested-models`.
pub const SUGGESTED_MODELS_PATH: &str = "/api/providers/suggested-models";

/// The provider's `modelsFetcher` config, as the registry stores it.
///
/// The two fields keep their raw JSON: `new URLSearchParams({url, type})` runs
/// `String()` on whatever it is handed, so `url: 5` really does request
/// `url=5`. A value that is absent or `null` is `undefined`/`null` for the
/// guard and yields no request at all.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetcher {
    pub url: Value,
    pub kind: Value,
}

/// `String(v)` for the scalar values `URLSearchParams` can receive.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

impl Fetcher {
    /// Reads `{ url, type }` from a registry entry. Absent or `null` means the
    /// guard rejects it; any other value is kept and stringified at request time,
    /// exactly as `URLSearchParams` does.
    pub fn from_value(v: &Value) -> Option<Self> {
        let url = v.get("url").filter(|x| !x.is_null())?;
        let kind = v.get("type").filter(|x| !x.is_null())?;
        Some(Self {
            url: url.clone(),
            kind: kind.clone(),
        })
    }

    fn url_text(&self) -> String {
        js_string(&self.url)
    }

    fn kind_text(&self) -> String {
        js_string(&self.kind)
    }

    /// `new URLSearchParams({ url, type })` — insertion order preserved, both
    /// values percent-encoded the way `URLSearchParams.toString()` encodes them.
    pub fn query(&self) -> String {
        format!(
            "url={}&type={}",
            encode_component(&self.url_text()),
            encode_component(&self.kind_text())
        )
    }

    /// `/api/providers/suggested-models?url=…&type=…`.
    pub fn request_url(&self) -> String {
        format!("{SUGGESTED_MODELS_PATH}?{}", self.query())
    }
}

/// JS truthiness for the guard.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `URLSearchParams` encoding: keep the RFC 3986 unreserved set and `*`, encode
/// a space as `+`, everything else as `%XX` (uppercase hex). This is exactly the
/// application/x-www-form-urlencoded serialiser JS uses here.
fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// What a caller should do for one `fetchSuggestedModels` call.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    /// The guard rejected the fetcher: return `[]`, call nothing.
    NoRequest,
    /// A fresh cache entry: return it, call nothing.
    Cached(Value),
    /// Stale or absent: GET [`Plan::Request`]'s URL, then hand the response to
    /// [`SuggestedModelsCache::accept`].
    Request { url: String, key: String },
}

/// The module-scope `cache` plus the clock seam.
#[derive(Default, Debug)]
pub struct SuggestedModelsCache {
    /// key: `fetcher.url` → (`json.data ?? []`, expires_at_ms)
    entries: HashMap<String, (Value, u64)>,
}

impl SuggestedModelsCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// `fetchSuggestedModels` up to the network call. `now_ms` is `Date.now()`.
    pub fn plan(&self, fetcher: Option<&Fetcher>, now_ms: u64) -> Plan {
        let Some(fetcher) = fetcher else {
            return Plan::NoRequest;
        };
        // `!fetcher.url` / `!fetcher.type`: a falsy value (empty string, 0,
        // false) is rejected before anything is stringified.
        if !js_truthy(&fetcher.url) || !js_truthy(&fetcher.kind) {
            return Plan::NoRequest;
        }
        if let Some((data, expires_at)) = self.entries.get(&fetcher.url_text()) {
            if now_ms < *expires_at {
                return Plan::Cached(data.clone());
            }
        }
        Plan::Request {
            url: fetcher.request_url(),
            key: fetcher.url_text(),
        }
    }

    /// The `!res.ok` branch: no cache write, the caller returns `[]`.
    pub fn accept_failure(&mut self, _key: &str) {
        // Nothing to do: a failure never writes, which is the point. Present as
        // a method so the caller's shape matches the success path.
    }

    /// `res.json()` then `json.data ?? []`, cached for [`CACHE_TTL_MS`].
    ///
    /// The returned value is `json.data` verbatim — including a non-array, which
    /// `??` lets through, because the source hands it to the caller unchanged.
    pub fn accept(&mut self, key: &str, body: &Value, now_ms: u64) -> Value {
        let data = match body.get("data") {
            None | Some(Value::Null) => Value::Array(Vec::new()),
            Some(other) => other.clone(),
        };
        self.entries
            .insert(key.to_string(), (data.clone(), now_ms + CACHE_TTL_MS));
        data
    }

    /// Every entry, for tests: `(key, data)`.
    pub fn snapshot(&self) -> Vec<(String, Value)> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .map(|(k, (v, _))| (k.clone(), v.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

/// A suggested-model row with the fields the dashboard reads.
pub fn row(id: &str, name: &str, context_length: Option<u64>) -> Value {
    match context_length {
        Some(n) => json!({ "id": id, "name": name, "contextLength": n }),
        None => json!({ "id": id, "name": name }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fetcher() -> Fetcher {
        Fetcher {
            url: json!("https://api.example.com/v1/models"),
            kind: json!("openai"),
        }
    }

    #[test]
    fn builds_the_proxy_url_with_encoded_params() {
        let f = Fetcher {
            url: json!("https://api.example.com/v1/models?x=1&y=a b"),
            kind: json!("openai-compatible"),
        };
        assert_eq!(
            f.request_url(),
            "/api/providers/suggested-models?url=https%3A%2F%2Fapi.example.com%2Fv1%2Fmodels%3Fx%3D1%26y%3Da+b&type=openai-compatible"
        );
    }

    #[test]
    fn missing_url_or_type_means_no_request() {
        let c = SuggestedModelsCache::new();
        assert_eq!(c.plan(None, 0), Plan::NoRequest);
        assert_eq!(
            c.plan(
                Some(&Fetcher {
                    url: json!(""),
                    kind: json!("openai")
                }),
                0
            ),
            Plan::NoRequest
        );
        assert_eq!(
            c.plan(
                Some(&Fetcher {
                    url: json!("https://x"),
                    kind: json!("")
                }),
                0
            ),
            Plan::NoRequest
        );
    }

    #[test]
    fn caches_for_exactly_ten_minutes() {
        let mut c = SuggestedModelsCache::new();
        let f = fetcher();
        let plan = c.plan(Some(&f), 1_000);
        let Plan::Request { url, key } = plan else {
            panic!("first call must request");
        };
        assert_eq!(url, f.request_url());
        c.accept(&key, &json!({ "data": [{ "id": "m1" }] }), 1_000);

        // Still fresh one millisecond before the TTL.
        assert_eq!(
            c.plan(Some(&f), 1_000 + CACHE_TTL_MS - 1),
            Plan::Cached(json!([{ "id": "m1" }]))
        );
        // Exactly at the TTL the entry is stale (`Date.now() < expiresAt` fails).
        assert!(matches!(
            c.plan(Some(&f), 1_000 + CACHE_TTL_MS),
            Plan::Request { .. }
        ));
    }

    #[test]
    fn the_cache_key_is_the_url_alone() {
        let mut c = SuggestedModelsCache::new();
        let a = Fetcher {
            url: json!("https://same"),
            kind: json!("openai"),
        };
        let b = Fetcher {
            url: json!("https://same"),
            kind: json!("anthropic"),
        };
        let Plan::Request { key, .. } = c.plan(Some(&a), 0) else {
            panic!()
        };
        c.accept(&key, &json!({ "data": [] }), 0);
        // A different `type` on the same url reads the first one's entry.
        assert_eq!(c.plan(Some(&b), 1), Plan::Cached(json!([])));
    }

    #[test]
    fn a_missing_data_field_becomes_an_empty_list() {
        let mut c = SuggestedModelsCache::new();
        assert_eq!(c.accept("k", &json!({}), 0), json!([]));
        assert_eq!(c.accept("k2", &json!({ "data": null }), 0), json!([]));
        // `??` does not reject a non-array: the source returns it unchanged.
        assert_eq!(
            c.accept("k3", &json!({ "data": {"a": 1} }), 0),
            json!({"a": 1})
        );
    }

    #[test]
    fn failures_are_not_cached() {
        let mut c = SuggestedModelsCache::new();
        let f = fetcher();
        let Plan::Request { key, .. } = c.plan(Some(&f), 0) else {
            panic!()
        };
        c.accept_failure(&key);
        assert!(matches!(c.plan(Some(&f), 1), Plan::Request { .. }));
        assert!(c.snapshot().is_empty());
    }

    #[test]
    fn readiness_row_shape() {
        assert_eq!(
            row("m", "Model", Some(4096)),
            json!({ "id": "m", "name": "Model", "contextLength": 4096 })
        );
        assert_eq!(
            row("m", "Model", None),
            json!({ "id": "m", "name": "Model" })
        );
    }
}
