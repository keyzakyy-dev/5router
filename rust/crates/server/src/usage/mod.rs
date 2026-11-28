//! Per-provider usage handlers (`open-sse/services/usage/*.js`), in the order
//! `usage.js`'s `USAGE_HANDLERS` table dispatches them (ADR-152).
//!
//! The shaping already lives in `usage-report-core`; this module owns the
//! **transport** the source keeps in JS: which URLs are called in which order,
//! with which credential header, and how a transport failure maps to the
//! handler's `{ message }` shape.
//!
//! # Security notes
//!
//! * Every URL comes from the provider registry or is a fixed vendor constant —
//!   never from request data — so these paths do not run `ssrf_guard_core`.
//! * Credentials are read from the stored connection row only. Nothing here
//!   logs, echoes or returns a token; a failure surfaces as a status number.
//! * `claude-reset` / `codex-reset-credits` (irreversible spend) live in
//!   [`crate::routes::usage_connection`] next to their route guards.

use std::sync::Arc;

use serde_json::{json, Map, Value};

use crate::state::AppState;

pub mod antigravity;
pub mod claude;
pub mod codebuddy;
pub mod codex;
pub mod commandcode;
pub mod cursor;
pub mod deepseek;
pub mod grok_cli;
pub mod kimi;
pub mod kiro;
pub mod minimax;
pub mod misc;
pub mod ollama;
pub mod opendesign;
pub mod proxy;
pub mod zed;

/// One upstream reply reduced to what the envelopes read.
pub(crate) struct Fetched {
    pub ok: bool,
    pub status: i64,
    /// Headers as `(lowercased name, value)` — groq's quota lives here.
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
    pub text: String,
}

impl Fetched {
    /// The borrowing view `usage-report-core`'s envelopes take.
    pub(crate) fn view(&self) -> usage_report_core::Fetched<'_> {
        usage_report_core::Fetched {
            ok: self.ok,
            status: self.status,
            json: self.body.as_ref(),
        }
    }

    pub(crate) fn header_pairs(&self) -> Vec<(&str, &str)> {
        self.headers
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }
}

/// How one handler wants its requests sent.
#[derive(Default, Clone)]
pub(crate) struct RequestSpec<'a> {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Per-request timeout; the source's `AbortSignal.timeout` / `fetchWithTimeout`.
    pub timeout: Option<std::time::Duration>,
    pub _marker: std::marker::PhantomData<&'a ()>,
}

impl RequestSpec<'_> {
    pub(crate) fn get(url: impl Into<String>) -> Self {
        RequestSpec {
            method: reqwest::Method::GET,
            url: url.into(),
            ..Default::default()
        }
    }

    pub(crate) fn post(url: impl Into<String>) -> Self {
        RequestSpec {
            method: reqwest::Method::POST,
            url: url.into(),
            ..Default::default()
        }
    }

    pub(crate) fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Append a whole header set, as the source's `{...headers}` spread does.
    pub(crate) fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers.extend(headers);
        self
    }

    pub(crate) fn bearer(self, token: &str) -> Self {
        self.header("Authorization", format!("Bearer {token}"))
    }

    pub(crate) fn json_body(self, body: &Value) -> Self {
        let text = serde_json::to_vec(body).unwrap_or_else(|_| b"null".to_vec());
        RequestSpec {
            headers: {
                let mut headers = self.headers;
                if !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                {
                    headers.push(("Content-Type".into(), "application/json".into()));
                }
                headers
            },
            body: Some(text),
            ..self
        }
    }

    pub(crate) fn timeout_ms(mut self, ms: u64) -> Self {
        self.timeout = Some(std::time::Duration::from_millis(ms));
        self
    }
}

/// `proxyAwareFetch(url, init)`: one round trip, no redirect surprises.
///
/// The source reads a failure as a caught exception (`null` reply), never as a
/// thrown error, so a transport error becomes `None` here too.
pub(crate) async fn fetch(
    state: &AppState,
    proxy: &proxy::ProxyOptions,
    spec: RequestSpec<'_>,
) -> Option<Fetched> {
    let url = resolve_host_override(&spec.url);
    fetch_resolved(state, proxy, spec, url).await
}

/// The same round trip against an already-resolved URL, over the transport the
/// connection's proxy config selects.
pub(crate) async fn fetch_resolved(
    state: &AppState,
    proxy: &proxy::ProxyOptions,
    spec: RequestSpec<'_>,
    url: String,
) -> Option<Fetched> {
    // A relay pool answers at its own origin; a plain pool (or none) leaves the
    // URL alone and may swap in a dedicated client. Both are per-connection.
    let transport = proxy::ConnectionHttp::for_url(state, proxy, &url).ok()?;
    let (url, extra_headers) = match &transport.relay {
        Some(relay) => (relay.url.clone(), relay.headers.clone()),
        None => (url, Vec::new()),
    };
    let mut req = transport
        .client
        .request(spec.method, &url)
        .timeout(spec.timeout.unwrap_or(std::time::Duration::from_secs(20)));
    for (name, value) in spec.headers.iter().chain(extra_headers.iter()) {
        req = req.header(name.as_str(), value.as_str());
    }
    if let Some(body) = spec.body {
        req = req.body(body);
    }
    let res = req.send().await.ok()?;
    let status = res.status().as_u16() as i64;
    let ok = res.status().is_success();
    let headers: Vec<(String, String)> = res
        .headers()
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_ascii_lowercase(), v.to_string()))
        })
        .collect();
    let text = res.text().await.unwrap_or_default();
    let body = serde_json::from_str::<Value>(&text).ok();
    Some(Fetched {
        ok,
        status,
        headers,
        body,
        text,
    })
}

/// One call whose URL may be pinned independently of the rest (multi-hop
/// handlers), so a crosscheck can serve a different reply per hop.
pub(crate) async fn fetch_at(
    state: &AppState,
    proxy: &proxy::ProxyOptions,
    spec: RequestSpec<'_>,
) -> Option<Fetched> {
    let url = resolve_host_override(&spec.url);
    fetch_resolved(state, proxy, spec, url).await
}

/// The URL to GET: the test override when one is installed, else the real one.
///
/// Every handler goes through this so the loopback mock can stand in for the
/// vendor without a per-provider seam.
pub fn resolve_usage_url(url: &str) -> String {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(override_url) = crate::test_hooks::usage_url() {
        return override_url;
    }
    url.to_string()
}

/// Per-host override registry so a crosscheck can pin **each** endpoint of a
/// multi-hop handler (claude's oauth + legacy, cursor's period + plan info).
#[cfg(any(test, feature = "test-hooks"))]
pub(crate) fn resolve_host_override(url: &str) -> String {
    if let Some(overridden) = crate::test_hooks::host_usage_url(url) {
        return overridden;
    }
    resolve_usage_url(url)
}

#[cfg(not(any(test, feature = "test-hooks")))]
pub(crate) fn resolve_host_override(url: &str) -> String {
    url.to_string()
}

/// `Number(value) || 0` on an optional JSON value.
#[allow(dead_code)]
pub(crate) fn js_or_zero(value: Option<&Value>) -> f64 {
    let number = js_number_core::js_to_number(value.unwrap_or(&Value::Null));
    if number == 0.0 || number.is_nan() {
        0.0
    } else {
        number
    }
}

/// `String(value)` for a JSON value, the way the source's key builders do it.
pub(crate) fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `Number(value)` as JS reads it.
pub(crate) fn js_number(value: Option<&Value>) -> f64 {
    js_number_core::js_to_number(value.unwrap_or(&Value::Null))
}

/// `Boolean(value)` with JS truthiness (`0`, `""`, `[]`, `{}` and `"0"` differ).
pub(crate) fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `U(provider).key` — the registry URL, or `None`.
///
/// Kept `pub` because the route module reaches it for the deeprelay spend hop.
pub fn usage_block_url(provider: &str, key: &str) -> Option<String> {
    usage_url(provider, key)
}

/// A provider-registry `usage` block URL, or `None` when the entry/field is
/// missing — the handlers all map that to their own "not configured" message.
pub(crate) fn usage_url(provider: &str, key: &str) -> Option<String> {
    provider_registry::provider_config(provider)
        .and_then(|cfg| {
            cfg.pointer(&format!("/usage/{key}"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .filter(|url| !url.is_empty())
}

/// `U(provider)` — the whole `usage` block, or an empty object.
pub(crate) fn usage_block(provider: &str) -> Value {
    provider_registry::provider_config(provider)
        .and_then(|cfg| cfg.get("usage").cloned())
        .unwrap_or_else(|| json!({}))
}

/// The provider's registry `headers` block as request pairs.
pub(crate) fn registry_headers(provider: &str) -> Vec<(String, String)> {
    provider_registry::provider_config(provider)
        .and_then(|cfg| cfg.get("headers").cloned())
        .and_then(|headers| headers.as_object().cloned())
        .map(|map| {
            map.into_iter()
                .filter_map(|(name, value)| match value {
                    Value::String(text) => Some((name, text)),
                    Value::Null => None,
                    other => Some((name, js_string(&other))),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A credentials field that is present and not blank, trimmed.
pub(crate) fn credential<'a>(connection: &'a Value, field: &str) -> Option<&'a str> {
    connection
        .get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// `connection.providerSpecificData` as a value (never `null`).
pub(crate) fn psd(connection: &Value) -> Value {
    connection
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}))
}

/// `Date.now()`.
pub(crate) fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// `Date.now()` as an integer, for the paths that need exact arithmetic.
pub(crate) fn now_ms_i64() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Dispatch table of `usage.js`: `Some(response)` means the provider has a
/// handler, `None` means the route falls through to the registry-URL GET.
pub(crate) async fn dispatch(
    state: &Arc<AppState>,
    proxy: &proxy::ProxyOptions,
    connection: &Value,
    force: bool,
) -> Option<Value> {
    let provider = connection.get("provider").and_then(Value::as_str)?;
    // `isLeaseConnection` — mcode stores no token and borrows the desktop app's.
    let is_lease = connection.get("authType").and_then(Value::as_str) == Some("mcode-lease");
    match provider {
        "claude" => Some(claude::get_claude_usage(state, proxy, connection, force).await),
        "codex" => Some(codex::get_codex_usage(state, proxy, connection).await),
        "cursor" => Some(cursor::get_cursor_usage(state, proxy, connection).await),
        "minimax" | "minimax-cn" => {
            Some(minimax::get_minimax_usage(state, proxy, connection, provider).await)
        }
        "minimax-code" | "minimax-code-global" => Some(
            minimax::get_minimax_code_usage(state, proxy, connection, provider, is_lease).await,
        ),
        "codebuddy-cn" | "codebuddy-intl" => {
            Some(codebuddy::get_codebuddy_usage(state, proxy, connection, provider).await)
        }
        "commandcode" => Some(commandcode::get_commandcode_usage(state, proxy, connection).await),
        "zed" => Some(zed::get_zed_usage(state, proxy, connection).await),
        "deepseek" => Some(deepseek::get_deepseek_usage(state, proxy, connection).await),
        "github" => Some(misc::get_github_usage(state, proxy, connection).await),
        "groq" => Some(misc::get_groq_usage(state, proxy, connection).await),
        "opencode-go" | "opencode-zen" => {
            Some(misc::get_opencode_usage(state, proxy, connection, provider).await)
        }
        "kimi" => Some(kimi::get_kimi_usage(state, proxy, connection).await),
        "deeprelay" => Some(misc::get_deeprelay_usage(state, proxy, connection).await),
        "glm" | "glm-cn" => Some(misc::get_glm_usage(state, proxy, connection, provider).await),
        "clinepass" => Some(misc::get_clinepass_usage(state, proxy, connection).await),
        "synthetic" => Some(misc::get_synthetic_usage(state, proxy, connection).await),
        "vercel-ai-gateway" => {
            Some(misc::get_vercel_ai_gateway_usage(state, proxy, connection).await)
        }
        "qoder" | "qoder-cn" => {
            Some(misc::get_qoder_usage(state, proxy, connection, provider).await)
        }
        "ollama" => Some(ollama::get_ollama_usage(state, proxy, connection).await),
        "kiro" => Some(kiro::get_kiro_usage(state, proxy, connection).await),
        "grok-cli" => Some(grok_cli::get_grok_cli_usage(state, proxy, connection).await),
        "gemini-cli" => Some(antigravity::get_gemini_usage(state, proxy, connection).await),
        "antigravity" => Some(antigravity::get_antigravity_usage(state, proxy, connection).await),
        "opendesign-go" => Some(opendesign::get_opendesign_usage(state, proxy, connection).await),
        // `xiaomi-mimo` is dispatched by the route itself (account session first).
        _ => None,
    }
}

/// Build an object from ordered pairs (keeps `JSON.stringify` key order).
pub(crate) fn object(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = Map::new();
    for (key, value) in pairs {
        map.insert(key.to_string(), value);
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_string_matches_the_key_builders() {
        assert_eq!(js_string(&json!(null)), "null");
        assert_eq!(js_string(&json!(true)), "true");
        assert_eq!(js_string(&json!(12.5)), "12.5");
        assert_eq!(js_string(&json!([1, 2])), "1,2");
        assert_eq!(js_string(&json!({})), "[object Object]");
    }

    #[test]
    fn registry_urls_come_from_the_usage_block() {
        assert_eq!(
            usage_url("cursor", "planInfoUrl").as_deref(),
            Some("https://api2.cursor.sh/aiserver.v1.DashboardService/GetPlanInfo")
        );
        assert_eq!(usage_url("codex", "nope"), None);
        assert_eq!(usage_url("no-such-provider", "url"), None);
    }
}
