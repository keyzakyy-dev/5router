//! The inference path's usage writes, ported from the parts of
//! `open-sse/handlers/chatCore/*` and `src/lib/usageDb.js` that touch storage.
//!
//! | JS | Rust |
//! |---|---|
//! | `saveUsageStats({...})` (`chatCore/requestDetail.js`) | [`record_usage`] |
//! | `trackPendingRequest(...)` (`usageRepo.js`) | [`record_pending`] |
//! | `saveRequestDetail(detail)` + `flushToDatabase()` | [`record_detail`], [`flush_details`] |
//!
//! # Contract preserved from the source
//!
//! * **Fail-open.** Every write is best effort; a usage or detail write never
//!   fails the inference call, and a DB error is swallowed (the source's
//!   `.catch(() => {})`).
//! * **Zero-token entries are skipped.** `saveUsageStats` returns early when
//!   both counters are 0, so a provider that reports no usage adds no row.
//! * **One canonical convention.** Tokens are folded with
//!   `canonicalize_usage` before storage, so `cached_tokens` and
//!   `cache_creation_input_tokens` survive to cost calculation and stats.
//! * **Details are buffered**, flushed when the batch threshold is reached, on
//!   the scheduler's interval, and once at shutdown — never per request.
//!
//! # Security
//!
//! * The API key stored is the source's `maskKey` form, never the raw value.
//! * Request headers are sanitized inside `flush_request_details_batch`.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::state::AppState;

const ENV_KEYS: [&str; 6] = [
    "ENABLE_REQUEST_LOGS",
    "OBSERVABILITY_ENABLED",
    "OBSERVABILITY_MAX_RECORDS",
    "OBSERVABILITY_BATCH_SIZE",
    "OBSERVABILITY_FLUSH_INTERVAL_MS",
    "OBSERVABILITY_MAX_JSON_SIZE",
];

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// The six `OBSERVABILITY_*`/`ENABLE_REQUEST_LOGS` values, read once per write.
///
/// `ObservabilityEnv` borrows `&str`, so the owned `String`s have to outlive it;
/// returning the pair together lets each caller bind them for the call.
fn env_values() -> [Option<String>; 6] {
    ENV_KEYS.map(|k| std::env::var(k).ok())
}

/// `saveUsageStats({ provider, model, tokens, connectionId, apiKey, endpoint })`.
///
/// Skipped when both counters are zero, and the key is stored masked — the
/// same shape `usage_repo::mask_api_key` produces for the log lines.
#[allow(clippy::too_many_arguments)]
pub fn record_usage(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&str>,
    tokens: &Value,
    status: &str,
) {
    if !tokens.is_object() {
        return;
    }
    let normalized = usage_core::tracking::canonicalize_usage(tokens).unwrap_or_else(|| {
        json!({
            "prompt_tokens": int_field(tokens, &["prompt_tokens", "input_tokens"]),
            "completion_tokens": int_field(tokens, &["completion_tokens", "output_tokens"]),
        })
    });
    let prompt = int_field(&normalized, &["prompt_tokens"]);
    let completion = int_field(&normalized, &["completion_tokens"]);
    if prompt == 0 && completion == 0 {
        return;
    }
    // Anything stored is whole-token counts; a float reading would be a
    // provider bug, and the source's `usageRepo` truncates by column type.
    let normalized = json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": normalized
            .get("total_tokens")
            .and_then(Value::as_i64)
            .unwrap_or(prompt + completion),
        "cached_tokens": int_field(&normalized, &["cached_tokens"]),
        "cache_creation_input_tokens": int_field(&normalized, &["cache_creation_input_tokens"]),
        "reasoning_tokens": int_field(&normalized, &["reasoning_tokens"]),
    });

    let mut entry = usage_repo::UsageEntry {
        timestamp: None,
        provider: Some(non_empty(provider, "unknown")),
        model: Some(non_empty(model, "unknown")),
        connection_id: connection_id.filter(|s| !s.is_empty()).map(str::to_string),
        api_key: api_key
            .filter(|s| !s.is_empty())
            .and_then(|k| usage_repo::mask_api_key(Some(k))),
        endpoint: endpoint.filter(|s| !s.is_empty()).map(str::to_string),
        status: Some(status.to_string()),
        tokens: normalized,
        cost: None,
    };

    let inserted = match state.usage.lock() {
        Ok(mut tracker) => {
            usage_repo::save_request_usage(&mut tracker, &state.db, &mut entry, now_ms() as u64)
                .unwrap_or(false)
        }
        Err(_) => false,
    };
    if inserted {
        // `statsEmitter.emit("update")` — `/api/usage/stream` listens.
        let _ = state.usage_tx.send(());
    }
}

/// `trackPendingRequest(model, provider, connectionId, started, error)`.
///
/// The timer key is dropped on purpose: the scheduler's sweep reads
/// `pending_deadlines` straight off the tracker, so no per-request timer task
/// is created.
pub fn record_pending(
    state: &Arc<AppState>,
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    started: bool,
    error: bool,
) {
    if let Ok(mut tracker) = state.usage.lock() {
        let _ = usage_repo::track_pending_request(
            &mut tracker,
            model,
            Some(provider),
            connection_id,
            started,
            error,
            now_ms() as u64,
        );
    }
    let _ = state.usage_tx.send(());
}

/// `saveRequestDetail(detail)` — buffer it and flush once the batch is full.
pub fn record_detail(state: &Arc<AppState>, detail: Value) {
    let (cfg, flush_now) = {
        let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
        let vars = env_values();
        let env = env_from(&vars);
        let Ok(mut buf) = state.details.lock() else {
            return;
        };
        let cfg = buf.config(&settings, &env, now_ms());
        let flush_now = buf.push(&cfg, detail) == Some(true);
        (cfg, flush_now)
    };
    if flush_now {
        flush_details_with(state, &cfg);
    }
}

/// Flush whatever is buffered. Called by the scheduler tick and at shutdown.
pub fn flush_details(state: &Arc<AppState>) {
    let cfg = {
        let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(Value::Null);
        let vars = env_values();
        let env = env_from(&vars);
        let Ok(mut buf) = state.details.lock() else {
            return;
        };
        buf.config(&settings, &env, now_ms())
    };
    flush_details_with(state, &cfg);
}

fn flush_details_with(state: &Arc<AppState>, cfg: &db_repos::request_details::ObservabilityConfig) {
    let iso = now_iso();
    let Ok(mut buf) = state.details.lock() else {
        return;
    };
    // Fail-open: the source's `catch` logs and moves on; nothing reaches the
    // client, and the batch is already drained.
    let _ = buf.flush(&state.db, cfg, &iso);
}

fn env_from(vars: &[Option<String>; 6]) -> db_repos::request_details::ObservabilityEnv<'_> {
    let borrow = |i: usize| vars[i].as_deref();
    db_repos::request_details::ObservabilityEnv {
        enable_request_logs: borrow(0),
        observability_enabled: borrow(1),
        max_records: borrow(2),
        batch_size: borrow(3),
        flush_interval_ms: borrow(4),
        max_json_size: borrow(5),
    }
}

fn non_empty(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

/// First present integer operand, as the source's `a ?? b` after `|| 0`.
fn int_field(value: &Value, keys: &[&str]) -> i64 {
    for key in keys {
        if let Some(n) = value.get(*key).and_then(Value::as_i64) {
            return n;
        }
    }
    0
}

/// `buildRequestDetail(base)` — the keys the source's detail carries.
///
/// `latency` is `{ ttft, total }` in milliseconds and `tokens` is the raw usage
/// object; both default to the source's zero shapes. `provider_request` and
/// `provider_response` default to `null` (`base.providerRequest || null`); a
/// falsy `pxpipe` writes no key at all (`base.pxpipe || undefined`), matching
/// the flush layer's js_truthy gate in `db-repos`.
#[allow(clippy::too_many_arguments)]
pub fn build_request_detail(
    provider: &str,
    model: &str,
    connection_id: Option<&str>,
    latency: Value,
    tokens: Value,
    request: Value,
    provider_request: Option<Value>,
    provider_response: Option<Value>,
    response: Value,
    status: &str,
    pxpipe: Option<Value>,
) -> Value {
    let mut detail = json!({
        "provider": non_empty(provider, "unknown"),
        "model": non_empty(model, "unknown"),
        "timestamp": now_iso(),
        "latency": latency,
        "tokens": tokens,
        "request": request,
        "providerRequest": provider_request.unwrap_or(Value::Null),
        "providerResponse": provider_response.unwrap_or(Value::Null),
        "response": response,
        "status": status,
    });
    if let Some(id) = connection_id.filter(|s| !s.is_empty()) {
        detail["connectionId"] = json!(id);
    }
    // `pxpipe: base.pxpipe || undefined` — the flush layer's js_truthy gate
    // drops falsy values, so only a present, truthy summary gets the key.
    if let Some(summary) = pxpipe.filter(|v: &Value| db_repos::js_truthy(v)) {
        detail["pxpipe"] = summary;
    }
    detail
}

/// One request's pending counter plus its usage/detail writes.
///
/// The source pairs every `trackPendingRequest(…, started: true)` with exactly
/// one `started: false` — on the stream's completion, on a non-streaming body,
/// or on the error path. Holding the pairing in one value keeps that true even
/// when the attempt falls through to another account.
/// `Clone` by hand: `Mutex<Option<Value>>` is not `Clone` in std, but the
/// stream tail task needs an owned copy. Cloning copies the current snapshot —
/// a `set_provider_request` after the clone is invisible to the tail, which
/// matches the source: `finalBody` is read once when the detail is built.
impl Clone for RequestTracker {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            connection_id: self.connection_id.clone(),
            endpoint: self.endpoint.clone(),
            api_key: self.api_key.clone(),
            client_body: self.client_body.clone(),
            provider_request: std::sync::Mutex::new(
                self.provider_request.lock().ok().and_then(|s| s.clone()),
            ),
            pxpipe_summary: std::sync::Mutex::new(
                self.pxpipe_summary.lock().ok().and_then(|s| s.clone()),
            ),
            started_at: self.started_at,
        }
    }
}

pub struct RequestTracker {
    state: Arc<AppState>,
    pub provider: String,
    pub model: String,
    connection_id: Option<String>,
    endpoint: String,
    api_key: Option<String>,
    client_body: Value,
    /// The body actually sent upstream (`finalBody || translatedBody` in the
    /// source). Set by the caller once the executor returned; `None` until then,
    /// which is exactly the source's `providerRequest: … || null`. A `Mutex`
    /// because the caller holds `&RequestTracker` and clones it into the stream
    /// tail task.
    provider_request: std::sync::Mutex<Option<Value>>,
    /// The pxpipe summary of the last compression attempt (`pxpipeSummary`).
    /// `None` when the stage never ran — the detail then writes no `pxpipe`
    /// key, exactly the source's `pxpipe: pxpipeSummary || undefined`.
    pxpipe_summary: std::sync::Mutex<Option<Value>>,
    started_at: i64,
}

impl RequestTracker {
    /// Marks the request active (`trackPendingRequest(…, true)`).
    pub fn start(
        state: &Arc<AppState>,
        provider: &str,
        model: &str,
        connection_id: Option<&str>,
        endpoint: &str,
        api_key: Option<&str>,
        client_body: Value,
    ) -> Self {
        record_pending(state, provider, model, connection_id, true, false);
        Self {
            state: state.clone(),
            provider: provider.to_string(),
            model: model.to_string(),
            connection_id: connection_id.filter(|s| !s.is_empty()).map(str::to_string),
            endpoint: endpoint.to_string(),
            api_key: api_key.map(str::to_string),
            client_body,
            provider_request: std::sync::Mutex::new(None),
            pxpipe_summary: std::sync::Mutex::new(None),
            started_at: now_ms(),
        }
    }

    /// Records the body actually POSTed (`finalBody || translatedBody`); every
    /// detail written after this point carries it as `providerRequest`. The
    /// source reads the field at detail-build time, so attempts that end before
    /// the executor returns keep `null`.
    pub fn set_provider_request(&self, body: Value) {
        if let Ok(mut slot) = self.provider_request.lock() {
            *slot = Some(body);
        }
    }

    /// Records the pxpipe summary (`pxpipe: pxpipeSummary` in the source's
    /// `buildRequestDetail` calls). A falsy summary (`applied: false` or
    /// absent) writes no key on flush — the js_truthy gate in `db-repos` —
    /// so the snapshot is stored verbatim.
    pub fn set_pxpipe_summary(&self, summary: Value) {
        if let Ok(mut slot) = self.pxpipe_summary.lock() {
            *slot = Some(summary);
        }
    }

    fn pxpipe_summary_snapshot(&self) -> Option<Value> {
        self.pxpipe_summary
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    fn provider_request_snapshot(&self) -> Option<Value> {
        self.provider_request
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
    }

    fn latency(&self) -> Value {
        json!({"ttft": 0, "total": now_ms() - self.started_at})
    }

    /// A response body arrived: persist its usage and its detail, then mark the
    /// request done.
    pub fn finish(&self, tokens: Option<&Value>, response: Value) {
        self.finish_with_provider_response(
            tokens,
            response,
            // The source's streaming detail writes this literal: the raw SSE
            // body is never captured once the stream starts.
            Some(json!("[Streaming - raw response not captured]")),
        );
    }

    /// The non-streaming variant: `providerResponse` is the provider's own raw
    /// body (`responseBody || null` in `nonStreamingHandler.js`), not the
    /// streaming placeholder.
    pub fn finish_non_streaming(&self, tokens: Option<&Value>, response: Value, raw_body: Value) {
        self.finish_with_provider_response(tokens, response, Some(raw_body));
    }

    fn finish_with_provider_response(
        &self,
        tokens: Option<&Value>,
        response: Value,
        provider_response: Option<Value>,
    ) {
        let tokens = tokens.cloned().unwrap_or_else(|| json!({}));
        record_usage(
            &self.state,
            &self.provider,
            &self.model,
            self.connection_id.as_deref(),
            self.api_key.as_deref(),
            Some(self.endpoint.as_str()),
            &tokens,
            "success",
        );
        record_detail(
            &self.state,
            build_request_detail(
                &self.provider,
                &self.model,
                self.connection_id.as_deref(),
                self.latency(),
                tokens,
                json!({"body": self.client_body}),
                self.provider_request_snapshot(),
                provider_response,
                response,
                "success",
                self.pxpipe_summary_snapshot(),
            ),
        );
        record_pending(
            &self.state,
            &self.provider,
            &self.model,
            self.connection_id.as_deref(),
            false,
            false,
        );
    }

    /// Release the pending counter without writing a row, for a path whose
    /// response the caller hands back without a readable body.
    pub fn done(&self) {
        record_pending(
            &self.state,
            &self.provider,
            &self.model,
            self.connection_id.as_deref(),
            false,
            false,
        );
    }

    /// The attempt ended without a body: record the error and release the
    /// pending counter.
    pub fn fail(&self, message: &str) {
        record_detail(
            &self.state,
            build_request_detail(
                &self.provider,
                &self.model,
                self.connection_id.as_deref(),
                self.latency(),
                json!({"prompt_tokens": 0, "completion_tokens": 0}),
                json!({"body": self.client_body}),
                self.provider_request_snapshot(),
                None,
                json!({"error": message}),
                "error",
                self.pxpipe_summary_snapshot(),
            ),
        );
        record_pending(
            &self.state,
            &self.provider,
            &self.model,
            self.connection_id.as_deref(),
            false,
            true,
        );
    }
}

/// `extractUsageFromResponse(responseBody)` — the non-streaming response's
/// usage in whichever shape the upstream used.
///
/// The source reads Claude first (`input_tokens`), then OpenAI
/// (`prompt_tokens`), then Gemini (`usageMetadata`, also `response.usageMetadata`),
/// then Ollama. `usage_core::tracking::extract_usage` is the same branch order
/// for stream chunks, so a bare body is wrapped in the `chunk` shape it reads.
pub fn usage_from_response(response_body: &Value) -> Option<Value> {
    if !response_body.is_object() {
        return None;
    }
    if let Some(u @ Value::Object(_)) = response_body.get("usage") {
        return Some(u.clone());
    }
    if let Some(meta @ Value::Object(_)) = response_body.get("usageMetadata").or_else(|| {
        response_body
            .get("response")
            .and_then(|r| r.get("usageMetadata"))
    }) {
        return Some(meta.clone());
    }
    if response_body.get("done") == Some(&Value::Bool(true))
        && response_body.get("prompt_eval_count").is_some()
    {
        return Some(response_body.clone());
    }
    None
}

#[cfg(test)]
mod provider_field_tests {
    use super::*;

    /// `buildRequestDetail`'s provider-field defaults: `providerRequest` /
    /// `providerResponse` are `null` when absent, and a falsy `pxpipe` writes
    /// no key at all.
    #[test]
    fn provider_fields_default_like_the_source() {
        let detail = build_request_detail(
            "prov",
            "model",
            None,
            json!({"ttft": 0, "total": 1}),
            json!({}),
            json!({"body": {}}),
            None,
            None,
            json!({}),
            "success",
            None,
        );
        assert_eq!(detail["providerRequest"], Value::Null);
        assert_eq!(detail["providerResponse"], Value::Null);
        assert!(detail.get("pxpipe").is_none());
    }

    /// Present values are stored verbatim; `pxpipe` is gated by js_truthy like
    /// the flush layer's `item.pxpipe || undefined`.
    #[test]
    fn provider_fields_store_present_values() {
        let detail = build_request_detail(
            "prov",
            "model",
            Some("conn-1"),
            json!({"ttft": 0, "total": 1}),
            json!({}),
            json!({"body": {}}),
            Some(json!({"model": "up"})),
            Some(json!("raw body")),
            json!({}),
            "success",
            Some(json!({"applied": true})),
        );
        assert_eq!(detail["providerRequest"], json!({"model": "up"}));
        assert_eq!(detail["providerResponse"], json!("raw body"));
        assert_eq!(detail["connectionId"], json!("conn-1"));
        assert_eq!(detail["pxpipe"], json!({"applied": true}));
    }

    /// The tracker records the POSTed body once set, and the streaming
    /// `finish` writes the source's placeholder + `{content, thinking, type}`.
    #[test]
    fn tracker_streams_placeholder_and_provider_request() {
        let state = crate::test_support::state();
        // The settings default `enableObservability` to `false`; the request
        // path only buffers when it is on.
        let mut settings = db_repos::settings::get_settings(&state.db, None).unwrap();
        settings["enableObservability"] = json!(true);
        db_repos::settings::update_settings(&state.db, &settings, None).unwrap();
        let tracker = RequestTracker::start(
            &state,
            "prov",
            "model",
            None,
            "/v1/chat/completions",
            None,
            json!({"messages": []}),
        );
        tracker.set_provider_request(json!({"model": "up", "messages": [1]}));
        tracker.finish(
            Some(&json!({"prompt_tokens": 2, "completion_tokens": 1})),
            json!({"content": "hi", "thinking": null, "type": "streaming"}),
        );
        server_flush(&state);
        let (rows, _) =
            db_repos::request_details::get_request_details(&state.db, &Default::default()).unwrap();
        assert_eq!(rows.len(), 1);
        let detail = &rows[0];
        assert_eq!(
            detail["providerRequest"],
            json!({"model": "up", "messages": [1]})
        );
        assert_eq!(
            detail["providerResponse"],
            json!("[Streaming - raw response not captured]")
        );
        assert_eq!(detail["response"]["type"], json!("streaming"));
    }

    fn server_flush(state: &Arc<AppState>) {
        crate::services::usage_log::flush_details(state);
    }
}
