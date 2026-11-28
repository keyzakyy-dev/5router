//! `open-sse/executors/base.js` + `default.js` as runtime code: URL/header/body
//! through `executor-core`, one HTTP round trip through `reqwest`, the source's
//! retry ladder, and streaming chunk delivery (ADR-127).
//!
//! | JS | Rust |
//! |---|---|
//! | `BaseExecutor.execute` | [`execute`] |
//! | `DEFAULT_RETRY_CONFIG` / `resolveRetryEntry` | [`RetryPlan`] |
//! | `shouldRetry` (`429` → next fallback URL) | [`should_retry`] |
//! | `FETCH_CONNECT_TIMEOUT_MS` | [`ExecuteOptions::connect_timeout`] |
//!
//! # What is *not* here
//!
//! Provider-specific executors (Kiro's EventStream, Cursor's protobuf, Codex's
//! Responses dialect, the web-cookie scrapers) each carry their own transport in
//! the source and therefore keep their own crate/module. This runtime is the
//! `DefaultExecutor` path: any OpenAI-compatible upstream, which is the large
//! majority of the registry.
//!
//! # Retry ladder, reproduced
//!
//! The source walks `fallbackCount` URLs. On each it may retry the **same** URL
//! for status `502`/`503`/`504`, and every retry re-POSTs a fresh socket (a 502
//! from an edge is usually a poisoned keep-alive connection). `429` never
//! retries in place — it advances to the next fallback URL. A connect timeout is
//! converted into a retryable network error; a caller's own cancellation is
//! propagated unchanged.
//!
//! # Security note
//!
//! Upstream URLs come from the registry or from a user-configured
//! `providerSpecificData.baseUrl`. The source does **not** run them through
//! `assertPublicUrl` (the user explicitly chose that endpoint), so this runtime
//! does not either — but the SSRF guard remains mandatory on the paths that take
//! a URL from request data (`/api/proxy-pools/*/test`, web-login helpers), and
//! those call `ssrf_guard_core` themselves.

use std::time::Duration;

use executor_core::headers::{build_headers, HeaderEnv, RequestIds};
use executor_core::transform::transform_request;
use executor_core::url::{build_url, get_fallback_count};
use executor_core::ExecutorConfig;
use serde_json::Value;

/// One `RETRY_CONFIG[status]` entry after `resolveRetryEntry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryEntry {
    pub attempts: u32,
    pub delay_ms: u64,
}

/// `resolveRetryEntry(entry)` — a bare number means "attempts" with the shared
/// default delay; a missing entry means "do not retry".
pub fn resolve_retry_entry(entry: Option<&Value>) -> RetryEntry {
    const DEFAULT_DELAY_MS: u64 = 2000;
    match entry {
        None | Some(Value::Null) => RetryEntry {
            attempts: 0,
            delay_ms: DEFAULT_DELAY_MS,
        },
        Some(Value::Number(n)) => RetryEntry {
            attempts: n.as_u64().unwrap_or(0) as u32,
            delay_ms: DEFAULT_DELAY_MS,
        },
        Some(Value::Object(map)) => RetryEntry {
            attempts: map
                .get("attempts")
                .and_then(Value::as_u64)
                .filter(|n| *n != 0)
                .unwrap_or(0) as u32,
            delay_ms: map
                .get("delayMs")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_DELAY_MS),
        },
        Some(_) => RetryEntry {
            attempts: 0,
            delay_ms: DEFAULT_DELAY_MS,
        },
    }
}

/// `DEFAULT_RETRY_CONFIG` — `{429: 0, 502: 3, 503: 3, 504: 2}` with their delays.
pub fn default_retry(status: u16) -> RetryEntry {
    match status {
        429 => RetryEntry {
            attempts: 0,
            delay_ms: 0,
        },
        502 => RetryEntry {
            attempts: 3,
            delay_ms: 3000,
        },
        503 => RetryEntry {
            attempts: 3,
            delay_ms: 2000,
        },
        504 => RetryEntry {
            attempts: 2,
            delay_ms: 3000,
        },
        _ => RetryEntry {
            attempts: 0,
            delay_ms: 2000,
        },
    }
}

/// The retry plan for one status: the registry's `retry` override when present,
/// else the default table.
pub fn retry_for(exec: &ExecutorConfig, status: u16) -> RetryEntry {
    exec.config()
        .get("retry")
        .and_then(|r| r.get(status.to_string()))
        .map(|entry| resolve_retry_entry(Some(entry)))
        .unwrap_or_else(|| default_retry(status))
}

/// `shouldRetry(status, urlIndex)` — only a 429 with another URL left, because a
/// 429 is per-account, not per-socket.
pub fn should_retry(status: u16, url_index: usize, fallback_count: usize) -> bool {
    status == 429 && url_index + 1 < fallback_count
}

/// The transport one attempt goes over — `proxyAwareFetch`'s seam.
///
/// The source resolves `proxyOptions` **per connection** inside
/// `chatCore.handleChatCore` and hands the same object to every executor, so the
/// proxy decision belongs to the caller (it owns `resolveConnectionProxyConfig`
/// and the `strictProxy`/relay rules), not to this crate. The default
/// implementation is the shared direct client, i.e. exactly the behaviour this
/// crate had before the seam existed.
pub trait Transport {
    /// Everything this attempt needs; `Err` when the connection's `strictProxy`
    /// refuses to leave directly (`proxyFetch.js` throws there).
    fn for_url(&self, url: &str) -> Result<AttemptTransport, String>;
}

/// Where one attempt goes and over what.
pub struct AttemptTransport {
    pub client: reqwest::Client,
    pub url: String,
    /// Merged in after the executor's own headers — the relay pair, when the
    /// connection uses a relay pool (`x-relay-target` / `x-relay-path`).
    pub extra_headers: Vec<(String, String)>,
}

/// Direct, unproxied transport: the shared client and the URL as built.
pub struct DirectTransport<'a>(pub &'a reqwest::Client);

impl Transport for DirectTransport<'_> {
    fn for_url(&self, url: &str) -> Result<AttemptTransport, String> {
        Ok(AttemptTransport {
            client: self.0.clone(),
            url: url.to_string(),
            extra_headers: Vec::new(),
        })
    }
}

/// Everything `execute` needs besides the provider config.
#[derive(Clone)]
pub struct ExecuteOptions {
    pub model: String,
    pub body: Value,
    pub stream: bool,
    pub credentials: Value,
    pub header_env: HeaderEnv,
    pub request_ids: RequestIds,
    /// `FETCH_CONNECT_TIMEOUT_MS` (60 s unless overridden).
    pub connect_timeout: Duration,
    /// Optional per-provider header overrides (`providerOverrides.headers`).
    pub header_overrides: Option<serde_json::Map<String, Value>>,
    /// Retry delays are skipped in tests and honoured otherwise.
    pub honour_retry_delays: bool,
}

impl ExecuteOptions {
    pub fn new(
        model: impl Into<String>,
        body: Value,
        stream: bool,
        credentials: Value,
        header_env: HeaderEnv,
        request_ids: RequestIds,
    ) -> Self {
        Self {
            model: model.into(),
            body,
            stream,
            credentials,
            header_env,
            request_ids,
            connect_timeout: Duration::from_secs(60),
            header_overrides: None,
            honour_retry_delays: true,
        }
    }
}

/// A successful upstream call.
pub struct UpstreamResponse {
    pub status: u16,
    pub url: String,
    pub headers: reqwest::header::HeaderMap,
    /// The body actually POSTed (the source's `transformedBody`).
    pub transformed_body: Value,
    pub response: reqwest::Response,
}

/// Why an execute attempt ended without a response.
#[derive(Debug)]
pub enum ExecuteError {
    /// Every URL and retry was exhausted. `status` is the last HTTP status seen,
    /// `0` when nothing ever answered.
    Exhausted { status: u16, detail: String },
    /// The caller cancelled (`signal`); propagated, never retried.
    Cancelled,
    /// A transport failure that the retry ladder already gave up on.
    Transport(String),
}

impl std::fmt::Display for ExecuteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ExecuteError::Exhausted { status, detail } => {
                write!(f, "upstream exhausted (status {status}): {detail}")
            }
            ExecuteError::Cancelled => f.write_str("cancelled"),
            ExecuteError::Transport(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ExecuteError {}

/// Provider-specific request shaping an executor applies before the shared
/// retry ladder runs (ADR-133).
///
/// `make_body` rewrites the body (e.g. Codex's Responses allowlist) and
/// `extra_headers` adds identity headers the generic path cannot know about.
/// URL selection stays with `executor-core` so a specialized executor never
/// reimplements the fallback list.
pub type BodyShaper = Box<dyn Fn(&Value) -> Value + Send + Sync>;
pub type HeaderShaper = Box<dyn Fn(&Value, &Value) -> Vec<(String, String)> + Send + Sync>;

pub struct Shaping {
    pub make_body: BodyShaper,
    pub extra_headers: HeaderShaper,
    /// Header names removed from the generic build_headers output before
    /// extra_headers are applied (e.g. the Xiaomi account route replaces the
    /// default Authorization with a Cookie header).
    pub drop_headers: Vec<String>,
}

impl Shaping {
    /// The identity shaping used by the generic path.
    pub fn none() -> Self {
        Shaping {
            make_body: Box::new(|body| body.clone()),
            extra_headers: Box::new(|_, _| Vec::new()),
            drop_headers: Vec::new(),
        }
    }
}

/// `BaseExecutor.execute({model, body, stream, credentials, signal})` for the
/// `DefaultExecutor` path.
pub async fn execute(
    client: &reqwest::Client,
    exec: &ExecutorConfig,
    opts: &ExecuteOptions,
) -> Result<UpstreamResponse, ExecuteError> {
    execute_shaped(client, exec, opts, &Shaping::none()).await
}

/// The proxied form: every attempt resolves its own client and URL, so a
/// connection bound to a pool (or a relay) never leaves over the host address.
pub async fn execute_via<T: Transport + ?Sized>(
    transport: &T,
    exec: &ExecutorConfig,
    opts: &ExecuteOptions,
) -> Result<UpstreamResponse, ExecuteError> {
    execute_shaped_via(transport, exec, opts, &Shaping::none()).await
}

/// The same round trip with provider-specific shaping applied to every attempt.
pub async fn execute_shaped(
    client: &reqwest::Client,
    exec: &ExecutorConfig,
    opts: &ExecuteOptions,
    shaping: &Shaping,
) -> Result<UpstreamResponse, ExecuteError> {
    execute_shaped_via(&DirectTransport(client), exec, opts, shaping).await
}

/// [`execute_shaped`] over a per-attempt [`Transport`].
pub async fn execute_shaped_via<T: Transport + ?Sized>(
    transport: &T,
    exec: &ExecutorConfig,
    opts: &ExecuteOptions,
    shaping: &Shaping,
) -> Result<UpstreamResponse, ExecuteError> {
    let fallback_count = get_fallback_count(exec);
    let mut retry_attempts: Vec<u32> = vec![0; fallback_count.max(1)];
    let mut last_status = 0u16;
    let mut last_detail = String::new();

    let mut url_index = 0usize;
    while url_index < fallback_count {
        let Some(url) = build_url(exec, &opts.model, opts.stream, url_index, &opts.credentials)
            .map_err(ExecuteError::Transport)?
        else {
            // `buildUrl` returned null: no endpoint for this index, skip it.
            url_index += 1;
            continue;
        };

        let transformed = (shaping.make_body)(&transform_request(
            exec,
            &opts.model,
            &opts.body,
            opts.stream,
            &opts.credentials,
        ));
        let mut header_map = build_headers(
            exec,
            &opts.credentials,
            opts.stream,
            Some(&opts.model),
            &transformed,
            &opts.header_env,
            &opts.request_ids,
        );
        if let Some(overrides) = &opts.header_overrides {
            for (k, v) in overrides {
                header_map.insert(k.clone(), v.clone());
            }
        }
        // Provider identity headers come last and are not overridable by a user
        // override map: they bind the request to an account/workspace.
        for name in &shaping.drop_headers {
            header_map.remove(name);
        }
        for (name, value) in (shaping.extra_headers)(&opts.credentials, &transformed) {
            header_map.insert(name, Value::String(value));
        }

        let body_text = js_number_core::js_json_stringify(&transformed);
        // `proxyAwareFetch(url, init, proxyOptions)` — resolved per attempt, so
        // a relay rewrite or a pool swap applies to this URL only.
        let attempt = transport.for_url(&url).map_err(ExecuteError::Transport)?;
        let mut request = attempt
            .client
            .post(&attempt.url)
            .timeout(opts.connect_timeout)
            .body(body_text);
        for (name, value) in &header_map {
            if let Some(text) = value.as_str() {
                request = request.header(name.as_str(), text);
            }
        }
        // Transport headers win: they describe the hop, not the upstream.
        for (name, value) in &attempt.extra_headers {
            request = request.header(name.as_str(), value.as_str());
        }

        match request.send().await {
            Ok(response) => {
                let status = response.status().as_u16();
                let retry = retry_for(exec, status);
                if retry.attempts > 0 && retry_attempts[url_index] < retry.attempts {
                    retry_attempts[url_index] += 1;
                    last_detail = format!("status {status}");
                    if opts.honour_retry_delays {
                        tokio::time::sleep(Duration::from_millis(retry.delay_ms)).await;
                    }
                    // Retry the same URL; a 502/503/504 is usually a poisoned
                    // keep-alive socket, and reqwest opens a fresh one anyway.
                    continue;
                }
                if should_retry(status, url_index, fallback_count) {
                    last_status = status;
                    url_index += 1;
                    continue;
                }
                return Ok(UpstreamResponse {
                    status,
                    url,
                    headers: response.headers().clone(),
                    transformed_body: transformed,
                    response,
                });
            }
            Err(err) => {
                if err.is_timeout() {
                    // Connect timeout: retryable, maps to the 502 ladder.
                    let retry = retry_for(exec, 502);
                    if retry.attempts > 0 && retry_attempts[url_index] < retry.attempts {
                        retry_attempts[url_index] += 1;
                        last_detail = "connect timeout".into();
                        if opts.honour_retry_delays {
                            tokio::time::sleep(Duration::from_millis(retry.delay_ms)).await;
                        }
                        continue;
                    }
                }
                last_detail = err.to_string();
                if url_index + 1 < fallback_count {
                    url_index += 1;
                    continue;
                }
                return Err(ExecuteError::Transport(err.to_string()));
            }
        }
    }

    Err(ExecuteError::Exhausted {
        status: last_status,
        detail: if last_detail.is_empty() {
            format!("all {fallback_count} URLs failed")
        } else {
            last_detail
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retry_entries_normalize_like_the_source() {
        assert_eq!(
            resolve_retry_entry(None),
            RetryEntry {
                attempts: 0,
                delay_ms: 2000
            }
        );
        assert_eq!(
            resolve_retry_entry(Some(&json!(2))),
            RetryEntry {
                attempts: 2,
                delay_ms: 2000
            }
        );
        assert_eq!(
            resolve_retry_entry(Some(&json!({"attempts": 3, "delayMs": 500}))),
            RetryEntry {
                attempts: 3,
                delay_ms: 500
            }
        );
        // `attempts: 0` is a real value here (not "absent"): the object branch
        // keeps it.
        assert_eq!(
            resolve_retry_entry(Some(&json!({"attempts": 0}))).attempts,
            0
        );
    }

    #[test]
    fn the_default_table_matches_runtime_config() {
        assert_eq!(default_retry(429).attempts, 0);
        assert_eq!(
            default_retry(502),
            RetryEntry {
                attempts: 3,
                delay_ms: 3000
            }
        );
        assert_eq!(
            default_retry(503),
            RetryEntry {
                attempts: 3,
                delay_ms: 2000
            }
        );
        assert_eq!(
            default_retry(504),
            RetryEntry {
                attempts: 2,
                delay_ms: 3000
            }
        );
        assert_eq!(default_retry(500).attempts, 0);
    }

    #[test]
    fn a_429_only_falls_back_when_another_url_exists() {
        assert!(should_retry(429, 0, 2));
        assert!(!should_retry(429, 1, 2));
        assert!(!should_retry(503, 0, 2));
    }

    #[test]
    fn a_registry_retry_override_wins() {
        let exec = ExecutorConfig::from_config(
            "p",
            json!({"retry": {"503": {"attempts": 1, "delayMs": 10}}}),
        );
        assert_eq!(
            retry_for(&exec, 503),
            RetryEntry {
                attempts: 1,
                delay_ms: 10
            }
        );
        // A status the override does not mention keeps the default.
        assert_eq!(retry_for(&exec, 502).attempts, 3);
    }
}
