//! `/api/usage*` — stats, chart, history, logs, request details and the live
//! stats SSE (ADR-133).
//!
//! | JS | Rust |
//! |---|---|
//! | `usage/stats/route.js` | [`router`] `GET /api/usage/stats` |
//! | `usage/history/route.js` | [`router`] `GET /api/usage/history` |
//! | `usage/chart/route.js` | [`router`] `GET /api/usage/chart` |
//! | `usage/providers/route.js` | [`router`] `GET /api/usage/providers` |
//! | `usage/logs`, `usage/request-logs` | [`router`] (same handler) |
//! | `usage/request-details/route.js` | [`router`] |
//! | `usage/stream/route.js` | [`stream_router`] |
//!
//! # Security notes
//!
//! * `/api/usage/request-details` **redacts** `request`, `providerRequest`,
//!   `providerResponse` and `response` before answering: the stored rows hold
//!   full prompts and tool calls, and returning them would let any dashboard
//!   session read every conversation. Only metadata survives.
//! * `/api/usage/stream` holds one long-lived connection; it is terminated by the
//!   client disconnecting (the source's `cancel()`), and the periodic ping keeps
//!   a proxy from closing an idle stream.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use usage_repo::{ChartBucket, UsageTracker};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/usage/stats", get(stats))
        .route("/api/usage/history", get(history))
        .route("/api/usage/chart", get(chart))
        .route("/api/usage/providers", get(providers))
        .route("/api/usage/logs", get(logs))
        .route("/api/usage/request-logs", get(logs))
        .route("/api/usage/request-details", get(request_details))
}

pub fn stream_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/usage/stream", get(stream))
}

const VALID_PERIODS: &[&str] = &["today", "24h", "7d", "30d", "60d", "all"];

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[derive(serde::Deserialize, Default)]
struct PeriodQuery {
    period: Option<String>,
}

/// Resolve and validate `?period=`, defaulting to `7d` like the source.
fn period_of(raw: Option<String>) -> Option<String> {
    let period = raw.unwrap_or_else(|| "7d".into());
    VALID_PERIODS.contains(&period.as_str()).then_some(period)
}

async fn stats(State(state): State<Arc<AppState>>, Query(q): Query<PeriodQuery>) -> Response {
    let Some(period) = period_of(q.period) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid period");
    };
    let mut tracker = match state.usage.lock() {
        Ok(t) => t,
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch usage stats",
            )
        }
    };
    match usage_repo::get_usage_stats(&tracker, &state.db, &period, now_ms()) {
        Ok(stats) => {
            // The ring is what the stream and the dashboard's "recent" column read;
            // initialising it here matches `getUsageStats`'s own first-use path.
            tracker.ensure_ring_initialized(&state.db);
            Json(Value::Object(stats)).into_response()
        }
        Err(e) => {
            eprintln!("[API] Failed to get usage stats: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch usage stats",
            )
        }
    }
}

async fn history(State(state): State<Arc<AppState>>) -> Response {
    let tracker = match state.usage.lock() {
        Ok(t) => t,
        Err(_) => {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch usage stats",
            )
        }
    };
    // `getUsageStats()` with no argument — the source's default period is `7d`.
    match usage_repo::get_usage_stats(&tracker, &state.db, "7d", now_ms()) {
        Ok(stats) => Json(Value::Object(stats)).into_response(),
        Err(e) => {
            eprintln!("Error fetching usage stats: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch usage stats",
            )
        }
    }
}

fn bucket_json(b: &ChartBucket) -> Value {
    json!({
        "label": b.label,
        "tokens": b.tokens,
        "cost": b.cost,
        "requests": b.requests,
    })
}

async fn chart(State(state): State<Arc<AppState>>, Query(q): Query<PeriodQuery>) -> Response {
    let Some(period) = period_of(q.period) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid period");
    };
    match usage_repo::get_chart_data(&state.db, &period, now_ms()) {
        Ok(data) => Json(Value::Array(data.iter().map(bucket_json).collect())).into_response(),
        Err(e) => {
            eprintln!("[API] Failed to get chart data: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch chart data",
            )
        }
    }
}

async fn providers(State(state): State<Arc<AppState>>) -> Response {
    // `SELECT DISTINCT provider` — never the whole JSON blob (that was an OOM).
    let ids = match db_repos::request_details::get_distinct_providers(&state.db) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[API] Failed to get providers: {e}");
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch providers",
            );
        }
    };
    let nodes = db_repos::nodes::get_provider_nodes(&state.db, None).unwrap_or_default();
    let mut node_names = std::collections::HashMap::new();
    for node in &nodes {
        if let (Some(id), Some(name)) = (
            node.get("id").and_then(Value::as_str),
            node.get("name").and_then(Value::as_str),
        ) {
            node_names.insert(id.to_string(), name.to_string());
        }
    }
    let list: Vec<Value> = ids
        .into_iter()
        .map(|id| {
            let name = node_names
                .get(&id)
                .cloned()
                .or_else(|| {
                    provider_registry::ui::provider_by_alias(&id)
                        .and_then(|p| p.get("name").and_then(Value::as_str).map(String::from))
                })
                .or_else(|| provider_registry::ui::provider_name(&id))
                .unwrap_or_else(|| id.clone());
            json!({ "id": id, "name": name })
        })
        .collect();
    Json(json!({ "providers": list })).into_response()
}

async fn logs(State(state): State<Arc<AppState>>) -> Response {
    match usage_repo::get_recent_logs(&state.db, 200) {
        Ok(logs) => {
            Json(Value::Array(logs.into_iter().map(Value::String).collect())).into_response()
        }
        Err(e) => {
            eprintln!("Error fetching logs: {e}");
            err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch logs")
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct DetailsQuery {
    page: Option<String>,
    #[serde(rename = "pageSize")]
    page_size: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    #[serde(rename = "connectionId")]
    connection_id: Option<String>,
    status: Option<String>,
    #[serde(rename = "startDate")]
    start_date: Option<String>,
    #[serde(rename = "endDate")]
    end_date: Option<String>,
}

/// `parseInt` semantics: a non-numeric or missing value is `None`, which the
/// source replaces with its default.
fn parse_int(raw: &Option<String>) -> Option<i64> {
    let s = raw.as_deref()?.trim();
    let (sign, digits) = match s.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1i64, s),
    };
    let mut acc: i64 = 0;
    let mut any = false;
    for c in digits.chars() {
        let Some(d) = c.to_digit(10) else { break };
        acc = acc.saturating_mul(10).saturating_add(d as i64);
        any = true;
    }
    any.then_some(sign * acc)
}

fn non_empty(raw: &Option<String>) -> Option<&str> {
    raw.as_deref().filter(|s| !s.is_empty())
}

async fn request_details(
    State(state): State<Arc<AppState>>,
    Query(q): Query<DetailsQuery>,
) -> Response {
    let page = parse_int(&q.page).unwrap_or(1);
    let page_size = parse_int(&q.page_size).unwrap_or(20);
    if page < 1 {
        return err_json(StatusCode::BAD_REQUEST, "Page must be >= 1");
    }
    if !(1..=100).contains(&page_size) {
        return err_json(
            StatusCode::BAD_REQUEST,
            "PageSize must be between 1 and 100",
        );
    }

    let filter = db_repos::request_details::DetailsFilter {
        provider: non_empty(&q.provider),
        model: non_empty(&q.model),
        connection_id: non_empty(&q.connection_id),
        status: non_empty(&q.status),
        start_date: non_empty(&q.start_date),
        end_date: non_empty(&q.end_date),
        page: Some(page),
        page_size: Some(page_size),
    };
    let (details, pagination) =
        match db_repos::request_details::get_request_details(&state.db, &filter) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[API] Failed to get request details: {e}");
                return err_json(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Failed to fetch request details",
                );
            }
        };

    // Redact conversation payloads, keep metadata. See the module's security note.
    let redacted: Vec<Value> = details
        .into_iter()
        .map(|d| {
            let mut obj = d.as_object().cloned().unwrap_or_default();
            for key in ["request", "providerRequest", "providerResponse", "response"] {
                if obj.contains_key(key) {
                    obj.insert(key.into(), json!({ "redacted": true }));
                }
            }
            Value::Object(obj)
        })
        .collect();

    let mut body = pagination.as_object().cloned().unwrap_or_default();
    body.insert("details".into(), Value::Array(redacted));
    Json(Value::Object(body)).into_response()
}

/// One `data:` frame in the source's exact shape (`getUsageStats()` output plus
/// the three lightweight fields).
fn stream_state(state: &AppState) -> Option<Value> {
    let mut tracker = state.usage.lock().ok()?;
    let now = now_ms();
    let active = usage_repo::get_active_requests(&mut tracker, &state.db, now);
    let mut stats = usage_repo::get_usage_stats(&tracker, &state.db, "7d", now).ok()?;
    stats.insert(
        "activeRequests".into(),
        Value::Array(
            active
                .active_requests
                .iter()
                .map(|a| {
                    json!({
                        "model": a.model,
                        "provider": a.provider,
                        "account": a.account,
                        "count": a.count,
                    })
                })
                .collect(),
        ),
    );
    stats.insert(
        "recentRequests".into(),
        Value::Array(
            active
                .recent_requests
                .iter()
                .map(|r| {
                    json!({
                        "timestamp": r.timestamp,
                        "model": r.model,
                        "provider": r.provider,
                        "promptTokens": r.prompt_tokens,
                        "completionTokens": r.completion_tokens,
                        "status": r.status,
                    })
                })
                .collect(),
        ),
    );
    stats.insert("errorProvider".into(), Value::String(active.error_provider));
    Some(Value::Object(stats))
}

/// `GET /api/usage/stream` — push the full stats now, then every `statsEmitter`
/// `update`/`pending` event, plus a 25 s ping.
///
/// The subscription is the source's two-event listener; a dropped receiver (the
/// client closed the connection) ends the stream, which is the source's
/// `cancel()`.
async fn stream(
    State(state): State<Arc<AppState>>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, std::convert::Infallible>>> {
    let initial = stream_state(&state).map(|v| v.to_string());
    let mut rx = state.usage_tx.subscribe();
    let db = state.db.clone();
    let usage = state.usage.clone();

    let stream = async_stream::stream! {
        if let Some(text) = initial {
            yield Ok(Event::default().data(text));
        } else {
            yield Ok(Event::default().data("{}"));
        }
        loop {
            // `recv` waits for the next `statsEmitter.emit(...)`; `Err(Lagged)`
            // just means our buffer overran, so re-read current state.
            let fire = match rx.recv().await {
                Ok(()) => true,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => false,
            };
            if !fire {
                break;
            }
            let snapshot = {
                let mut tracker = match usage.lock() {
                    Ok(t) => t,
                    Err(_) => break,
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                let active = usage_repo::get_active_requests(&mut tracker, &db, now);
                let mut stats = match usage_repo::get_usage_stats(&tracker, &db, "7d", now) {
                    Ok(s) => s,
                    Err(_) => break,
                };
                stats.insert(
                    "activeRequests".into(),
                    Value::Array(
                        active
                            .active_requests
                            .iter()
                            .map(|a| json!({
                                "model": a.model, "provider": a.provider,
                                "account": a.account, "count": a.count,
                            }))
                            .collect(),
                    ),
                );
                stats.insert(
                    "recentRequests".into(),
                    Value::Array(
                        active
                            .recent_requests
                            .iter()
                            .map(|r| json!({
                                "timestamp": r.timestamp, "model": r.model, "provider": r.provider,
                                "promptTokens": r.prompt_tokens, "completionTokens": r.completion_tokens,
                                "status": r.status,
                            }))
                            .collect(),
                    ),
                );
                stats.insert("errorProvider".into(), Value::String(active.error_provider));
                Value::Object(stats).to_string()
            };
            yield Ok(Event::default().data(snapshot));
        }
    };

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("ping"),
    )
}

#[allow(dead_code)]
fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res
}

#[allow(dead_code)]
fn tracker_default() -> UsageTracker {
    UsageTracker::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn period_validation_matches_the_source_set() {
        assert_eq!(period_of(None).as_deref(), Some("7d"));
        assert_eq!(period_of(Some("today".into())).as_deref(), Some("today"));
        assert_eq!(period_of(Some("2h".into())), None);
    }

    #[test]
    fn parse_int_is_parse_int() {
        assert_eq!(parse_int(&Some("3".into())), Some(3));
        assert_eq!(parse_int(&Some(" 12abc".into())), Some(12));
        assert_eq!(parse_int(&Some("x".into())), None);
        assert_eq!(parse_int(&None), None);
    }

    #[test]
    fn details_defaults_and_bounds() {
        // Default page/pageSize, then the two explicit 400 paths.
        let q = DetailsQuery::default();
        assert_eq!(parse_int(&q.page).unwrap_or(1), 1);
        assert_eq!(parse_int(&q.page_size).unwrap_or(20), 20);
        assert!(!(1..=100).contains(&parse_int(&Some("101".into())).unwrap_or(20)));
    }
}
