//! Port of the pure parts of `open-sse/executors/base.js` and
//! `open-sse/executors/default.js` (through `buildHeaders`) — request shaping
//! only: URL, headers, body. No network, no async, no DB, no OAuth refresh.
//!
//! One `ExecutorConfig` is a `(provider, config)` pair, mirroring
//! `new DefaultExecutor(provider)`:

//! `config = PROVIDERS[provider] || PROVIDERS.openai`. Every method takes the
//! same arguments as its JS counterpart, with `credentials` as raw JSON.
//!
//! # Injected dependencies
//!
//! Two header hooks read process state in the source; both values are
//! arguments here so the output is deterministic:
//!
//! * `codebuddyHeaders` calls `randomUUID()` three times — the caller passes
//!   [`RequestIds`] with the two ids the source generates (one is reused for
//!   three headers);
//! * `minimaxHeaders` calls `new Date().getTimezoneOffset()` and, when the
//!   header is not already present, `randomUUID()` — the caller passes the
//!   offset in seconds ([`RequestIds::timezone_offset_seconds`], JS convention:
//!   UTC minus local, so UTC+7 is `-420`) and the session id;
//! * `kimiHeaders` reads `platform()`, `arch()`, `hostname()`, the package
//!   version and `Date.now()` for a missing device id — all in [`HeaderEnv`].

use serde_json::Value;

pub mod headers;
pub mod opencode;
pub mod transform;
pub mod url;

pub use headers::{
    build_headers, merge_anthropic_beta, resolve_auth_descriptor, select_anthropic_beta, HeaderEnv,
    RequestIds,
};
pub use transform::transform_request;
pub use url::{build_url, get_base_urls, get_fallback_count, parse_absolute_url};

/// `ANTHROPIC_API_VERSION` (`open-sse/providers/shared.js`).
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
/// `OPENAI_COMPAT_BASE`.
pub const OPENAI_COMPAT_BASE: &str = "https://api.openai.com/v1";
/// `ANTHROPIC_COMPAT_BASE`.
pub const ANTHROPIC_COMPAT_BASE: &str = "https://api.anthropic.com/v1";

/// `NOUS_ATTRIBUTION` (`open-sse/config/appConstants.js`).
pub const NOUS_HOSTNAME: &str = "inference-api.nousresearch.com";
pub const NOUS_CHAT_COMPLETIONS_PATH: &str = "/v1/chat/completions";
pub const NOUS_TAGS: [&str; 3] = ["product=5router", "client=5router", "user=5router"];

/// One executor's `(provider, config)`.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    provider: String,
    config: Value,
}

impl ExecutorConfig {
    /// `new DefaultExecutor(provider)` — `PROVIDERS[provider] || PROVIDERS.openai`.
    pub fn new(provider: &str) -> Self {
        let config = provider_registry::provider_config(provider)
            .or_else(|| provider_registry::provider_config("openai"))
            .unwrap_or(Value::Null);
        Self {
            provider: provider.to_string(),
            config,
        }
    }

    /// An explicit transport config (used for providers built at runtime).
    pub fn from_config(provider: &str, config: Value) -> Self {
        Self {
            provider: provider.to_string(),
            config,
        }
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn config(&self) -> &Value {
        &self.config
    }

    #[allow(dead_code)] // part of the ported surface; callers land in Phase 6
    fn config_str(&self, key: &str) -> Option<&str> {
        self.config.get(key).and_then(Value::as_str)
    }

    fn quirk(&self, key: &str) -> bool {
        self.config
            .get("quirks")
            .and_then(|q| q.get(key))
            .is_some_and(js_truthy)
    }
}

/// JS truthiness for a JSON value.
pub(crate) fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `credentials?.<field>` as a JSON reference; `Null` when absent.
pub(crate) fn field<'a>(obj: &'a Value, key: &str) -> &'a Value {
    obj.get(key).unwrap_or(&Value::Null)
}

/// `typeof x === "string" ? x : undefined`.
#[allow(dead_code)] // part of the ported surface; callers land in Phase 6
pub(crate) fn as_str_opt(v: &Value) -> Option<&str> {
    v.as_str()
}

/// A truthy scalar rendered the way a JS template literal would: strings
/// verbatim, numbers via `String(n)`. Falsy values yield `None`.
pub(crate) fn token_of(v: &Value) -> Option<String> {
    if !js_truthy(v) {
        return None;
    }
    match v {
        Value::String(s) => Some(s.clone()),
        other => Some(js_number_core::js_string(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_provider_falls_back_to_openai() {
        let e = ExecutorConfig::new("nope-not-real");
        assert_eq!(e.provider(), "nope-not-real");
        assert_eq!(
            e.config_str("baseUrl"),
            Some("https://api.openai.com/v1/chat/completions")
        );
    }

    #[test]
    fn token_of_follows_js_truthiness() {
        assert_eq!(token_of(&Value::Null), None);
        assert_eq!(token_of(&Value::String(String::new())), None);
        assert_eq!(token_of(&Value::String("k".into())).as_deref(), Some("k"));
        assert_eq!(token_of(&serde_json::json!(0)), None);
        assert_eq!(token_of(&serde_json::json!(12)).as_deref(), Some("12"));
    }
}
