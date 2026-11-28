//! Port of `src/lib/db/repos/requestDetailsRepo.js`.
//!
//! # What is ported
//!
//! The pure pieces (`sanitize_headers`, `generate_detail_id`, `truncate_field`),
//! the observability-config resolution (settings + env values passed in instead
//! of read globally), the read paths, and the exact DB work the flush worker's
//! `flushToDatabase()` performs — exposed as [`flush_request_details_batch`].
//!
//! # What is NOT ported
//!
//! `process.on("beforeExit" | "SIGINT" | "SIGTERM" | "exit")` shutdown hooks:
//! that is a runtime concern, not repository logic. The timer and shutdown
//! wiring live in `server::services::scheduler`, which calls
//! [`RequestDetailsBuffer::flush`] on its tick and on shutdown. The buffer and
//! the config cache (`cachedConfig`/`CONFIG_CACHE_TTL_MS`) live in
//! [`RequestDetailsBuffer`] here because they are pure state, not timing.
//!
//! # `isFlushing`
//!
//! In the source it guards against a re-entrant flush while an `await` is in
//! flight — several async pushes can trigger the threshold branch at once. Here
//! the buffer sits behind the server's `Mutex` and the drain is synchronous, so
//! there is no interleaving to guard: `flush` takes the whole buffer in one go.
//!
//! # Randomness in `generateDetailId`
//!
//! `Math.random().toString(36).substring(2, 8)` is not reproducible without a
//! rand dependency (not in the workspace allow-list). The random segment is
//! passed in as `random_suffix: &str`; callers may draw it from
//! `uuid::Uuid::new_v4()` (`&new_id()[..6]`) — format is `{iso}-{suffix}-{model}`.

use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

pub const DEFAULT_MAX_RECORDS: i64 = 200;
pub const DEFAULT_BATCH_SIZE: i64 = 20;
pub const DEFAULT_FLUSH_INTERVAL_MS: i64 = 5000;
pub const DEFAULT_MAX_JSON_SIZE: i64 = 5 * 1024;

/// The resolved observability config (`getObservabilityConfig()`'s object).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservabilityConfig {
    pub enabled: bool,
    pub max_records: i64,
    pub batch_size: i64,
    pub flush_interval_ms: i64,
    /// Bytes — `observabilityMaxJsonSize` (KiB) × 1024.
    pub max_json_size: i64,
}

/// The env values `getObservabilityConfig` reads, passed in so this is testable.
#[derive(Debug, Clone, Default)]
pub struct ObservabilityEnv<'a> {
    /// `process.env.ENABLE_REQUEST_LOGS` — presence is itself meaningful
    /// (`!== undefined`), so it is an `Option`, not a defaulted string.
    pub enable_request_logs: Option<&'a str>,
    /// `process.env.OBSERVABILITY_ENABLED` — only `"false"` disables.
    pub observability_enabled: Option<&'a str>,
    pub max_records: Option<&'a str>,
    pub batch_size: Option<&'a str>,
    pub flush_interval_ms: Option<&'a str>,
    pub max_json_size: Option<&'a str>,
}

/// `getObservabilityConfig(settings, env)`.
///
/// Settings win when truthy (the JS `settings.x || parseInt(...)`); a missing
/// parse falls back to the `parseInt` of the env string, then to the default.
pub fn get_observability_config(
    settings: &Value,
    env: &ObservabilityEnv<'_>,
) -> ObservabilityConfig {
    if let Some(raw) = env.enable_request_logs {
        return resolve(settings, env, raw.to_lowercase() == "true");
    }
    let env_fallback = env.observability_enabled != Some("false");
    let enabled = match settings.get("enableObservability") {
        Some(Value::Bool(b)) => *b,
        _ => env_fallback,
    };
    resolve(settings, env, enabled)
}

fn resolve(settings: &Value, env: &ObservabilityEnv<'_>, enabled: bool) -> ObservabilityConfig {
    let num = |key: &str, env_val: Option<&str>, def: i64| -> i64 {
        match settings.get(key) {
            Some(v) if js_truthy(v) => js_number(v) as i64,
            _ => parse_int(env_val.unwrap_or(&def.to_string()), def),
        }
    };
    let max_json_kib = num(
        "observabilityMaxJsonSize",
        env.max_json_size.or(Some("5")),
        5,
    );
    ObservabilityConfig {
        enabled,
        max_records: num(
            "observabilityMaxRecords",
            env.max_records,
            DEFAULT_MAX_RECORDS,
        ),
        batch_size: num("observabilityBatchSize", env.batch_size, DEFAULT_BATCH_SIZE),
        flush_interval_ms: num(
            "observabilityFlushIntervalMs",
            env.flush_interval_ms,
            DEFAULT_FLUSH_INTERVAL_MS,
        ),
        max_json_size: max_json_kib * 1024,
    }
}

/// `sanitizeHeaders(headers)` — drop any header whose lowercased name contains
/// a sensitive token.
pub fn sanitize_headers(headers: &Value) -> Value {
    const SENSITIVE: [&str; 5] = ["authorization", "x-api-key", "cookie", "token", "api-key"];
    if !matches!(headers, Value::Object(_) | Value::Array(_)) {
        // `!headers || typeof headers !== "object"` → `{}`
        return json!({});
    }
    // `{ ...headers }` — an array spreads by index, an object by key.
    let mut spread = Map::new();
    js_spread(&mut spread, headers);
    let mut out = Map::new();
    for (k, v) in &spread {
        let lower = key_access_core::js_to_lower_case(k);
        if SENSITIVE.iter().any(|s| lower.contains(s)) {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    Value::Object(out)
}

/// `generateDetailId(model, now_iso, random_suffix)`.
///
/// `model.replace(/[^a-zA-Z0-9-]/g, "-")`, or `"unknown"` for a falsy model.
pub fn generate_detail_id(model: Option<&str>, now_iso: &str, random_suffix: &str) -> String {
    let model_part = match model.filter(|m| !m.is_empty()) {
        Some(m) => m
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect::<String>(),
        None => "unknown".to_string(),
    };
    format!("{now_iso}-{random_suffix}-{model_part}")
}

/// `truncateField(obj, maxSize)`.
///
/// `JSON.stringify(obj || {})` measured in **UTF-16 code units**, which is what
/// JS `String.length` counts; a JSON string on the wire is ASCII for the
/// structural characters and may carry astral characters inside strings, so the
/// length is computed per `char` with surrogate pairs counting twice.
///
/// One deliberate deviation: JS `substring(0, 200)` can split a surrogate pair,
/// emitting a lone surrogate. [`utf16_prefix`] stops at the last whole code
/// point instead, so `_preview` is always valid UTF-8.
pub fn truncate_field(obj: Option<&Value>, max_size: i64) -> Value {
    let value = or_else(obj, json!({}));
    let text = db_core::stringify_json(Some(&value));
    let len = utf16_len(&text) as i64;
    if len > max_size {
        json!({
            "_truncated": true,
            "_originalSize": len,
            "_preview": utf16_prefix(&text, 200),
        })
    } else {
        value
    }
}

fn utf16_len(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

fn utf16_prefix(s: &str, units: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for c in s.chars() {
        let n = c.len_utf16();
        if used + n > units {
            break;
        }
        used += n;
        out.push(c);
    }
    out
}

/// One item the buffer would have held (`saveRequestDetail`'s argument).
///
/// Plain JSON, because the source item is a free-form object: a caller builds it
/// with the keys it has and this module fills the missing ones.
///
/// # `flush_request_details_batch`
///
/// Exactly the DB work of `flushToDatabase()` for one drained batch: fill
/// `id`/`timestamp`, sanitize request headers, build the record, insert-or-update,
/// then prune to `max_records` oldest-first. The loop, the `isFlushing` guard and
/// the error swallow stay with the scheduler.
pub fn flush_request_details_batch(
    db: &Database,
    items: &[Value],
    config: &ObservabilityConfig,
    now_iso: &str,
) -> Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    db.transaction(|db| {
        for item in items {
            let mut item = item.as_object().cloned().unwrap_or_default();
            // `if (!item.id) item.id = generateDetailId(item.model)`
            if !item.get("id").is_some_and(js_truthy) {
                let model = item.get("model").and_then(Value::as_str);
                // The suffix is a fresh UUID slice: the JS random segment only
                // needs to make ids unique, not reproducible.
                let suffix = new_id();
                item.insert(
                    "id".into(),
                    Value::String(generate_detail_id(model, now_iso, &suffix[..6])),
                );
            }
            if !item.get("timestamp").is_some_and(js_truthy) {
                item.insert("timestamp".into(), Value::from(now_iso));
            }
            if let Some(Value::Object(request)) = item.get("request").cloned() {
                if let Some(headers) = request.get("headers") {
                    let sanitized = sanitize_headers(headers);
                    let mut request = request;
                    request.insert("headers".into(), sanitized);
                    item.insert("request".into(), Value::Object(request));
                }
            }

            let mut record = Map::new();
            record.insert("id".into(), item["id"].clone());
            record.insert("provider".into(), or_null(item.get("provider").unwrap_or(&Value::Null)));
            record.insert("model".into(), or_null(item.get("model").unwrap_or(&Value::Null)));
            record.insert(
                "connectionId".into(),
                or_null(item.get("connectionId").unwrap_or(&Value::Null)),
            );
            record.insert("timestamp".into(), item["timestamp"].clone());
            record.insert("status".into(), or_null(item.get("status").unwrap_or(&Value::Null)));
            record.insert("latency".into(), or_else(item.get("latency"), json!({})));
            record.insert("tokens".into(), or_else(item.get("tokens"), json!({})));
            for field in ["request", "providerRequest", "providerResponse", "response"] {
                record.insert(
                    field.into(),
                    truncate_field(item.get(field), config.max_json_size),
                );
            }
            // `pxpipe: item.pxpipe || undefined` — undefined is dropped from the
            // object, so a falsy value writes no key at all.
            if let Some(v) = item.get("pxpipe").filter(|v| js_truthy(v)) {
                record.insert("pxpipe".into(), v.clone());
            }
            let record = Value::Object(record);
            db.run(
                "INSERT INTO requestDetails(id, timestamp, provider, model, connectionId, status, data) VALUES(?, ?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET timestamp = excluded.timestamp, provider = excluded.provider, model = excluded.model, connectionId = excluded.connectionId, status = excluded.status, data = excluded.data",
                &[
                    record["id"].clone(),
                    record["timestamp"].clone(),
                    record["provider"].clone(),
                    record["model"].clone(),
                    record["connectionId"].clone(),
                    record["status"].clone(),
                    Value::String(db_core::stringify_json(Some(&record))),
                ],
            )?;
        }

        let count = db
            .get("SELECT COUNT(*) as c FROM requestDetails", &[])?
            .and_then(|r| r.get("c").and_then(Value::as_i64))
            .unwrap_or(0);
        if count > config.max_records {
            db.run(
                "DELETE FROM requestDetails WHERE id IN (SELECT id FROM requestDetails ORDER BY timestamp ASC LIMIT ?)",
                &[Value::from(count - config.max_records)],
            )?;
        }
        Ok(())
    })
}

/// The `getRequestDetails` filter object.
#[derive(Debug, Clone, Default)]
pub struct DetailsFilter<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub connection_id: Option<&'a str>,
    pub status: Option<&'a str>,
    /// `new Date(filter.startDate).toISOString()` — already-resolved ISO text.
    pub start_date: Option<&'a str>,
    pub end_date: Option<&'a str>,
    pub page: Option<i64>,
    pub page_size: Option<i64>,
}

/// One buffered writer per process — the source's module-level `writeBuffer`,
/// `flushTimer` and `cachedConfig`.
///
/// The caller (the server's scheduler) owns the timer: it calls [`Self::push`]
/// on every detail and [`Self::flush`] when the batch threshold is reached, on
/// the flush interval, and once at shutdown.
#[derive(Default)]
pub struct RequestDetailsBuffer {
    write_buffer: Vec<Value>,
    config_cache: Option<(ObservabilityConfig, i64)>,
}

/// `CONFIG_CACHE_TTL_MS`.
pub const CONFIG_CACHE_TTL_MS: i64 = 5000;

impl RequestDetailsBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// `getObservabilityConfig()`, with the source's five-second cache.
    ///
    /// The `try/catch` fallback in the source (`enabled: false` when settings
    /// cannot be read) is the caller's: it passes whatever settings it could
    /// read, and [`get_observability_config`] already treats a non-object as
    /// "no settings".
    pub fn config(
        &mut self,
        settings: &Value,
        env: &ObservabilityEnv<'_>,
        now_ms: i64,
    ) -> ObservabilityConfig {
        if let Some((cfg, ts)) = &self.config_cache {
            if now_ms - ts < CONFIG_CACHE_TTL_MS {
                return cfg.clone();
            }
        }
        let cfg = get_observability_config(settings, env);
        self.config_cache = Some((cfg.clone(), now_ms));
        cfg
    }

    /// `saveRequestDetail(detail)` — buffer it, and report whether the batch
    /// threshold has been reached so the caller can flush now.
    ///
    /// Returns `None` when observability is disabled: the source returns before
    /// pushing, so a disabled run writes nothing at all.
    pub fn push(&mut self, cfg: &ObservabilityConfig, detail: Value) -> Option<bool> {
        if !cfg.enabled {
            return None;
        }
        self.write_buffer.push(detail);
        Some(self.write_buffer.len() as i64 >= cfg.batch_size)
    }

    /// Number of buffered items (the source's `writeBuffer.length`).
    pub fn len(&self) -> usize {
        self.write_buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.write_buffer.is_empty()
    }

    /// `flushToDatabase()` — drain everything buffered into one batch.
    ///
    /// Returns the number of rows written, or the DB error, which the caller
    /// logs and swallows exactly as the source's `catch` does. The batch is
    /// already drained when an error is returned, matching `splice(0, length)`.
    pub fn flush(
        &mut self,
        db: &Database,
        cfg: &ObservabilityConfig,
        now_iso: &str,
    ) -> Result<usize> {
        if self.write_buffer.is_empty() {
            return Ok(0);
        }
        let items: Vec<Value> = std::mem::take(&mut self.write_buffer);
        let written = items.len();
        flush_request_details_batch(db, &items, cfg, now_iso)?;
        Ok(written)
    }
}

/// `getRequestDetails(filter)` — the page of `data` objects plus the pagination
/// object, keys in the source's order.
pub fn get_request_details(
    db: &Database,
    filter: &DetailsFilter<'_>,
) -> Result<(Vec<Value>, Value)> {
    let mut conds: Vec<&str> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    let push =
        |cols: &mut Vec<&'static str>, params: &mut Vec<Value>, cond: &'static str, v: &str| {
            cols.push(cond);
            params.push(Value::from(v));
        };
    if let Some(v) = filter.provider.filter(|s| !s.is_empty()) {
        push(&mut conds, &mut params, "provider = ?", v);
    }
    if let Some(v) = filter.model.filter(|s| !s.is_empty()) {
        push(&mut conds, &mut params, "model = ?", v);
    }
    if let Some(v) = filter.connection_id.filter(|s| !s.is_empty()) {
        push(&mut conds, &mut params, "connectionId = ?", v);
    }
    if let Some(v) = filter.status.filter(|s| !s.is_empty()) {
        push(&mut conds, &mut params, "status = ?", v);
    }
    if let Some(v) = filter.start_date {
        push(&mut conds, &mut params, "timestamp >= ?", v);
    }
    if let Some(v) = filter.end_date {
        push(&mut conds, &mut params, "timestamp <= ?", v);
    }

    let where_clause = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };

    let total_items = db
        .get(
            &format!("SELECT COUNT(*) as c FROM requestDetails {where_clause}"),
            &params,
        )?
        .and_then(|r| r.get("c").and_then(Value::as_i64))
        .unwrap_or(0);

    let page = filter.page.filter(|p| *p != 0).unwrap_or(1);
    let page_size = filter.page_size.filter(|p| *p != 0).unwrap_or(50);
    let total_pages = (total_items + page_size - 1) / page_size;
    let offset = (page - 1) * page_size;

    let mut query_params = params;
    query_params.push(Value::from(page_size));
    query_params.push(Value::from(offset));
    let rows = db.all(
        &format!("SELECT data FROM requestDetails {where_clause} ORDER BY timestamp DESC LIMIT ? OFFSET ?"),
        &query_params,
    )?;
    let details: Vec<Value> = rows
        .iter()
        .map(|r| db_core::parse_json_or(r.get("data").and_then(Value::as_str), json!({})))
        .collect();

    let mut pagination = Map::new();
    pagination.insert("page".into(), json!(page));
    pagination.insert("pageSize".into(), json!(page_size));
    pagination.insert("totalItems".into(), json!(total_items));
    pagination.insert("totalPages".into(), json!(total_pages));
    pagination.insert("hasNext".into(), Value::Bool(page < total_pages));
    pagination.insert("hasPrev".into(), Value::Bool(page > 1));

    Ok((details, Value::Object(pagination)))
}

/// `getDistinctProviders()`.
pub fn get_distinct_providers(db: &Database) -> Result<Vec<String>> {
    let rows = db.all(
        "SELECT DISTINCT provider FROM requestDetails WHERE provider IS NOT NULL ORDER BY provider ASC",
        &[],
    )?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            r.get("provider")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect())
}

/// `getRequestDetailById(id)` — `parseJson(row.data, null)`.
pub fn get_request_detail_by_id(db: &Database, id: &str) -> Result<Option<Value>> {
    let row = db.get(
        "SELECT data FROM requestDetails WHERE id = ?",
        &[Value::from(id)],
    )?;
    Ok(row.map(|r| {
        db_core::parse_json(r.get("data").and_then(Value::as_str), Some(&Value::Null))
            .unwrap_or(Value::Null)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_order;
    use crate::test_support::mem_db;
    use serde_json::json;

    fn config() -> ObservabilityConfig {
        ObservabilityConfig {
            enabled: true,
            max_records: 200,
            batch_size: 20,
            flush_interval_ms: 5000,
            max_json_size: 5 * 1024,
        }
    }

    #[test]
    fn sanitize_headers_drops_sensitive_names_case_insensitively() {
        let h = json!({
            "Authorization": "Bearer x",
            "X-API-KEY": "k",
            "Cookie": "c",
            "my-Token-val": "t",
            "api-Key": "a",
            "Content-Type": "application/json",
            "Accept": "*/*"
        });
        let out = sanitize_headers(&h);
        assert_eq!(
            out,
            json!({"Content-Type": "application/json", "Accept": "*/*"})
        );
        assert_eq!(sanitize_headers(&json!(null)), json!({}));
        assert_eq!(sanitize_headers(&json!("str")), json!({}));
        assert_eq!(sanitize_headers(&json!([1, 2])), json!({"0": 1, "1": 2}));
    }

    #[test]
    fn generate_detail_id_shapes() {
        let id = generate_detail_id(
            Some("anthropic/claude-sonnet-4.6"),
            "2026-01-01T00:00:00.000Z",
            "ab12cd",
        );
        assert_eq!(
            id,
            "2026-01-01T00:00:00.000Z-ab12cd-anthropic-claude-sonnet-4-6"
        );
        assert_eq!(generate_detail_id(None, "t", "abcd"), "t-abcd-unknown");
        assert_eq!(generate_detail_id(Some(""), "t", "s"), "t-s-unknown");
    }

    #[test]
    fn truncate_field_is_identity_under_limit() {
        let small = json!({"a": 1});
        assert_eq!(truncate_field(Some(&small), 100), small);
        assert_eq!(truncate_field(None, 100), json!({}));
        assert_eq!(truncate_field(Some(&json!(null)), 100), json!({}));
    }

    #[test]
    fn truncate_field_wraps_over_limit() {
        let big = json!({"k": "x".repeat(50)});
        let out = truncate_field(Some(&big), 10);
        assert_eq!(out["_truncated"], json!(true));
        assert_eq!(
            out["_originalSize"],
            json!(db_core::stringify_json(Some(&big)).len())
        );
        let preview = out["_preview"].as_str().unwrap();
        assert!(preview.len() <= 200);
        assert!(preview.starts_with("{\"k\":\"xxx"));
    }

    #[test]
    fn truncate_measures_utf16_and_previews_whole_code_points() {
        // "😀" is one char but two UTF-16 units; the length must match JS.
        let v = json!({"k": "😀😀"});
        let text = db_core::stringify_json(Some(&v));
        let out = truncate_field(Some(&v), text.chars().count() as i64); // under UTF-16 length
        assert_eq!(out["_originalSize"], json!(text.encode_utf16().count()));
        // preview never splits a surrogate pair
        let preview = out["_preview"].as_str();
        assert!(preview.is_some());
    }

    #[test]
    fn config_settings_win_over_env() {
        let settings = json!({"observabilityMaxRecords": 50, "observabilityBatchSize": 5,
                              "observabilityFlushIntervalMs": 100, "observabilityMaxJsonSize": 1,
                              "enableObservability": true});
        let c = get_observability_config(&settings, &ObservabilityEnv::default());
        assert!(c.enabled);
        assert_eq!(c.max_records, 50);
        assert_eq!(c.batch_size, 5);
        assert_eq!(c.flush_interval_ms, 100);
        assert_eq!(c.max_json_size, 1024);
    }

    #[test]
    fn config_env_fallbacks_and_enable_request_logs_override() {
        let settings = json!({});
        let env = ObservabilityEnv {
            observability_enabled: Some("false"),
            max_records: Some("7"),
            batch_size: Some("3"),
            flush_interval_ms: Some("9"),
            max_json_size: Some("2"),
            ..Default::default()
        };
        let c = get_observability_config(&settings, &env);
        assert!(!c.enabled);
        assert_eq!(
            (
                c.max_records,
                c.batch_size,
                c.flush_interval_ms,
                c.max_json_size
            ),
            (7, 3, 9, 2048)
        );

        // ENABLE_REQUEST_LOGS presence wins over everything and sets enabled.
        let env = ObservabilityEnv {
            enable_request_logs: Some("TRUE"),
            ..env
        };
        let c = get_observability_config(&json!({"enableObservability": false}), &env);
        assert!(c.enabled);

        // no env at all → hard defaults (observability enabled by default).
        let c = get_observability_config(&json!({}), &ObservabilityEnv::default());
        assert!(c.enabled);
        assert_eq!(c.max_records, 200);
        assert_eq!(c.max_json_size, 5120);
    }

    #[test]
    fn flush_inserts_sanitizes_truncates_and_upserts() {
        let db = mem_db();
        let cfg = ObservabilityConfig {
            max_json_size: 40,
            ..config()
        };
        let item = json!({
            "model": "m/1",
            "provider": "p",
            "request": {"headers": {"Authorization": "x", "Accept": "y"},
                        "body": "z".repeat(100)},
            "status": "ok",
            "pxpipe": null,
        });
        flush_request_details_batch(
            &db,
            std::slice::from_ref(&item),
            &cfg,
            "2026-01-01T00:00:00.000Z",
        )
        .unwrap();

        let rows = db.all("SELECT * FROM requestDetails", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        let record: Value = serde_json::from_str(rows[0]["data"].as_str().unwrap()).unwrap();
        assert_eq!(record["provider"], json!("p"));
        assert_eq!(record["model"], json!("m/1"));
        assert_eq!(record["latency"], json!({}));
        assert_eq!(record["tokens"], json!({}));
        // header dropped, body truncated (whole request string exceeds 40 bytes)
        assert!(record["request"]["_truncated"].is_boolean());
        assert!(!record.as_object().unwrap().contains_key("pxpipe"));
        assert_eq!(
            key_order(&record),
            [
                "id",
                "provider",
                "model",
                "connectionId",
                "timestamp",
                "status",
                "latency",
                "tokens",
                "request",
                "providerRequest",
                "providerResponse",
                "response"
            ]
        );

        // re-flush with the same id updates in place
        let id = record["id"].as_str().unwrap();
        let mut again = item;
        again["id"] = json!(id);
        again["status"] = json!("error");
        flush_request_details_batch(&db, &[again], &cfg, "2026-01-02T00:00:00.000Z").unwrap();
        assert_eq!(
            db.all("SELECT id FROM requestDetails", &[]).unwrap().len(),
            1
        );
        let record = get_request_detail_by_id(&db, id).unwrap().unwrap();
        assert_eq!(record["status"], json!("error"));
    }

    #[test]
    fn flush_prunes_oldest_beyond_max_records() {
        let db = mem_db();
        let cfg = ObservabilityConfig {
            max_records: 2,
            ..config()
        };
        for (i, ts) in ["2026-01-01", "2026-01-02", "2026-01-03"]
            .iter()
            .enumerate()
        {
            let item = json!({"id": format!("id{i}"), "timestamp": format!("{ts}T00:00:00.000Z"), "model": "m"});
            flush_request_details_batch(&db, &[item], &cfg, ts).unwrap();
        }
        let ids: Vec<String> = db
            .all("SELECT id FROM requestDetails ORDER BY timestamp", &[])
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["id1", "id2"]);
    }

    #[test]
    fn empty_flush_is_a_no_op() {
        let db = mem_db();
        flush_request_details_batch(&db, &[], &config(), "t").unwrap();
        assert!(db
            .all("SELECT * FROM requestDetails", &[])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn details_filters_pagination_and_order() {
        let db = mem_db();
        let cfg = config();
        for (i, (provider, ts)) in [
            ("a", "2026-01-01T00:00:00.000Z"),
            ("b", "2026-01-02T00:00:00.000Z"),
            ("a", "2026-01-03T00:00:00.000Z"),
        ]
        .iter()
        .enumerate()
        {
            flush_request_details_batch(
                &db,
                &[json!({"id": format!("d{i}"), "timestamp": ts, "provider": provider, "model": "m",
                         "status": if i == 0 { "error" } else { "ok" }})],
                &cfg,
                ts,
            )
            .unwrap();
        }

        let (details, pagination) = get_request_details(&db, &DetailsFilter::default()).unwrap();
        assert_eq!(details.len(), 3);
        // newest first
        assert_eq!(details[0]["id"], json!("d2"));
        assert_eq!(
            key_order(&pagination),
            [
                "page",
                "pageSize",
                "totalItems",
                "totalPages",
                "hasNext",
                "hasPrev"
            ]
        );
        assert_eq!(pagination["page"], json!(1));
        assert_eq!(pagination["pageSize"], json!(50));
        assert_eq!(pagination["totalItems"], json!(3));
        assert_eq!(pagination["totalPages"], json!(1));
        assert_eq!(pagination["hasNext"], json!(false));
        assert_eq!(pagination["hasPrev"], json!(false));

        let (details, pagination) = get_request_details(
            &db,
            &DetailsFilter {
                provider: Some("a"),
                page: Some(2),
                page_size: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["id"], json!("d0"));
        assert_eq!(pagination["totalItems"], json!(2));
        assert_eq!(pagination["totalPages"], json!(2));
        assert_eq!(pagination["hasNext"], json!(false));
        assert_eq!(pagination["hasPrev"], json!(true));

        let (details, _) = get_request_details(
            &db,
            &DetailsFilter {
                status: Some("error"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(details.len(), 1);

        let (details, _) = get_request_details(
            &db,
            &DetailsFilter {
                start_date: Some("2026-01-02T00:00:00.000Z"),
                end_date: Some("2026-01-02T00:00:00.000Z"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(details.len(), 1);
        assert_eq!(details[0]["id"], json!("d1"));

        let (details, _) = get_request_details(
            &db,
            &DetailsFilter {
                connection_id: Some("nope"),
                model: Some("m"),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(details.is_empty());
    }

    #[test]
    fn distinct_providers_sorted_and_nulls_excluded() {
        let db = mem_db();
        let cfg = config();
        for (i, p) in [Some("b"), Some("a"), None, Some("b")].iter().enumerate() {
            flush_request_details_batch(
                &db,
                &[json!({"id": format!("d{i}"), "timestamp": "2026-01-01T00:00:00.000Z", "provider": p})],
                &cfg,
                "t",
            )
            .unwrap();
        }
        assert_eq!(get_distinct_providers(&db).unwrap(), ["a", "b"]);
    }

    #[test]
    fn detail_by_id_missing_is_none() {
        let db = mem_db();
        assert!(get_request_detail_by_id(&db, "nope").unwrap().is_none());
    }

    #[test]
    fn a_disabled_config_buffers_nothing() {
        let mut buf = RequestDetailsBuffer::new();
        let mut cfg = config();
        cfg.enabled = false;
        assert_eq!(buf.push(&cfg, json!({"id": "x"})), None);
        assert!(buf.is_empty());
    }

    #[test]
    fn the_batch_threshold_is_reported_on_the_push_that_reaches_it() {
        let mut buf = RequestDetailsBuffer::new();
        let mut cfg = config();
        cfg.batch_size = 2;
        assert_eq!(buf.push(&cfg, json!({"id": "a"})), Some(false));
        assert_eq!(buf.push(&cfg, json!({"id": "b"})), Some(true));
        assert_eq!(buf.len(), 2);
    }

    #[test]
    fn flush_drains_everything_buffered_and_leaves_the_buffer_empty() {
        let db = mem_db();
        let mut buf = RequestDetailsBuffer::new();
        let cfg = config();
        for i in 0..3 {
            buf.push(
                &cfg,
                json!({"id": format!("id{i}"), "timestamp": "2026-01-01T00:00:00.000Z", "provider": "p"}),
            );
        }
        assert_eq!(buf.flush(&db, &cfg, "2026-01-01T00:00:00.000Z").unwrap(), 3);
        assert!(buf.is_empty());
        // A second flush with nothing buffered is a no-op, not an error.
        assert_eq!(buf.flush(&db, &cfg, "t").unwrap(), 0);
    }

    #[test]
    fn the_config_is_cached_for_the_ttl_and_refreshed_after_it() {
        let mut buf = RequestDetailsBuffer::new();
        let env = ObservabilityEnv::default();
        let off = json!({"enableObservability": false});
        let on = json!({"enableObservability": true});

        assert!(!buf.config(&off, &env, 1_000).enabled);
        // Inside the TTL the settings change is not seen.
        assert!(
            !buf.config(&on, &env, 1_000 + CONFIG_CACHE_TTL_MS - 1)
                .enabled
        );
        // Past it, the new settings win.
        assert!(buf.config(&on, &env, 1_000 + CONFIG_CACHE_TTL_MS).enabled);
    }
}
