//! Port of `src/lib/db/repos/usageRepo.js`.
//!
//! # What is NOT ported
//!
//! - `EventEmitter` / `statsEmitter` / `scheduleStatsEvent`: SSE push is the
//!   server layer's responsibility. Where the source debounces an emit, the
//!   corresponding function here returns a `bool` (`should_emit`) the caller
//!   may act on.
//! - `setTimeout` / `clearTimeout` for pending-request timeouts: expose
//!   [`UsageTracker::pending_timeout_keys`] so the Phase-8 scheduler can call it
//!   on its own timer and invoke [`UsageTracker::expire_pending`] on each key.
//! - `getConnectionMapCached` is inlined into the callers that need it; the
//!   per-call TTL cache is preserved on [`UsageTracker::conn_cache`].
//!
//! # In-memory state
//!
//! [`UsageTracker`] models the six `global.*` variables. Instantiate one per
//! process (or share behind an `Arc<Mutex<UsageTracker>>`). The JS source uses
//! Node's module-singleton globals; the Rust equivalent is an explicit owner.

use std::collections::HashMap;
use std::sync::OnceLock;

use chrono::Local;
use regex::Regex;
use serde_json::{json, Map, Value};

use db_repos::{
    api_keys::get_api_keys,
    connections::{get_provider_connections, ConnFilter},
    nodes::get_provider_nodes,
    pricing::get_pricing_for_model,
};
use db_sqlite::{Database, Result};

// ── locale format constants ──────────────────────────────────────────────────
// Verified against Node.js:
//   new Date(h,m).toLocaleTimeString("en-US",{hour:"2-digit",minute:"2-digit",hour12:false})
//   => "HH:MM"  (zero-padded 24-hour, colon separator)
//   new Date(y,m,d).toLocaleDateString("en-US",{month:"short",day:"numeric"})
//   => "Mon D"  (e.g. "Nov 27", "Jan 3", "Dec 25") – no leading zero on day

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `toLocaleTimeString("en-US",{hour:"2-digit",minute:"2-digit",hour12:false})`
/// → `"HH:MM"`.
fn locale_time_str(ts_ms: i64) -> String {
    use chrono::{TimeZone, Timelike};
    let dt = Local.timestamp_millis_opt(ts_ms).unwrap();
    format!("{:02}:{:02}", dt.hour(), dt.minute())
}

/// `toLocaleDateString("en-US",{month:"short",day:"numeric"})`
/// → `"Mon D"` (e.g. `"Nov 27"`, `"Jan 3"`).
fn locale_date_str(d: &chrono::NaiveDate) -> String {
    use chrono::Datelike;
    format!("{} {}", MONTHS[d.month0() as usize], d.day())
}

// ── constants ────────────────────────────────────────────────────────────────
pub const PENDING_TIMEOUT_MS: u64 = 60 * 1000;
pub const RING_CAP: usize = 50;
pub const CONN_CACHE_TTL_MS: u64 = 30 * 1000;
pub const PERIOD_MS: [(&str, u64); 4] = [
    ("24h", 86_400_000),
    ("7d", 604_800_000),
    ("30d", 2_592_000_000),
    ("60d", 5_184_000_000),
];
pub const PERIOD_MS_24H: u64 = PERIOD_MS[0].1;

// ── regex (compiled once) ────────────────────────────────────────────────────
fn model_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(.*) \((.*)\)$").unwrap())
}

// ── ring buffer item ─────────────────────────────────────────────────────────
#[derive(Debug, Clone)]
pub struct RingEntry {
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub cost: f64,
    pub status: String,
    pub tokens: Value,
}

// ── in-memory tracker ────────────────────────────────────────────────────────
/// Holds all process-global mutable state from the JS source.
pub struct UsageTracker {
    /// `global._pendingRequests.byModel`
    pub pending_by_model: HashMap<String, i64>,
    /// `global._pendingRequests.byAccount`
    pub pending_by_account: HashMap<String, HashMap<String, i64>>,
    /// `global._lastErrorProvider`
    pub last_error_provider: String,
    pub last_error_ts: u64,
    /// `global._recentRing`
    pub ring: Vec<RingEntry>,
    pub ring_initialized: bool,
    /// `global._connectionMapCache`
    pub conn_cache: HashMap<String, String>,
    pub conn_cache_ts: u64,
    /// `global._pendingTimers` — stores the *deadline* (epoch ms) per key so
    /// the Phase-8 scheduler can find expired entries with
    /// [`pending_timeout_keys`].
    pub pending_deadlines: HashMap<String, u64>,
}

impl Default for UsageTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl UsageTracker {
    pub fn new() -> Self {
        Self {
            pending_by_model: HashMap::new(),
            pending_by_account: HashMap::new(),
            last_error_provider: String::new(),
            last_error_ts: 0,
            ring: Vec::new(),
            ring_initialized: false,
            conn_cache: HashMap::new(),
            conn_cache_ts: 0,
            pending_deadlines: HashMap::new(),
        }
    }

    // ── connection map ───────────────────────────────────────────────────────

    /// Returns the cached `connectionId → display-name` map, refreshing when
    /// the TTL (`CONN_CACHE_TTL_MS`) has elapsed. `now_ms` is `Date.now()`.
    pub fn connection_map_cached(
        &mut self,
        db: &Database,
        now_ms: u64,
    ) -> &HashMap<String, String> {
        if now_ms.saturating_sub(self.conn_cache_ts) >= CONN_CACHE_TTL_MS {
            if let Ok(all) = get_provider_connections(
                db,
                &ConnFilter {
                    provider: None,
                    is_active: None,
                },
            ) {
                self.conn_cache.clear();
                for c in &all {
                    if let Some(id) = c.get("id").and_then(Value::as_str) {
                        let name = c
                            .get("name")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .or_else(|| c.get("email").and_then(Value::as_str))
                            .unwrap_or(id)
                            .to_string();
                        self.conn_cache.insert(id.to_string(), name);
                    }
                }
                self.conn_cache_ts = now_ms;
            }
        }
        &self.conn_cache
    }

    // ── ring ─────────────────────────────────────────────────────────────────

    fn push_to_ring(&mut self, entry: RingEntry) {
        self.ring.push(entry);
        if self.ring.len() > RING_CAP {
            let overflow = self.ring.len() - RING_CAP;
            self.ring.drain(..overflow);
        }
    }

    /// `ensureRingInitialized` — load the last `RING_CAP` rows from DB once.
    pub fn ensure_ring_initialized(&mut self, db: &Database) {
        if self.ring_initialized {
            return;
        }
        self.ring_initialized = true;
        if let Ok(rows) = db.all(
            "SELECT timestamp, provider, model, connectionId, apiKey, endpoint, cost, status, tokens \
             FROM usageHistory ORDER BY id DESC LIMIT ?",
            &[json!(RING_CAP as i64)],
        ) {
            self.ring = rows
                .into_iter()
                .rev()
                .map(|r| {
                    let tokens_str = r.get("tokens").and_then(Value::as_str);
                    let tokens = db_core::parse_json_or(tokens_str, json!({}));
                    RingEntry {
                        timestamp: col_str(&r, "timestamp"),
                        provider: col_opt_str(&r, "provider"),
                        model: col_opt_str(&r, "model"),
                        connection_id: col_opt_str(&r, "connectionId"),
                        api_key: col_opt_str(&r, "apiKey"),
                        endpoint: col_opt_str(&r, "endpoint"),
                        cost: col_f64(&r, "cost"),
                        status: col_str(&r, "status"),
                        tokens,
                    }
                })
                .collect();
        }
    }

    // ── pending timeouts (Phase-8 scheduler interface) ───────────────────────

    /// Returns the `timerKey`s whose deadline has passed. The scheduler should
    /// call [`expire_pending`] for each and then fire a stats event.
    pub fn pending_timeout_keys(&self, now_ms: u64) -> Vec<String> {
        self.pending_deadlines
            .iter()
            .filter(|(_, &deadline)| now_ms >= deadline)
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Called by the scheduler for each expired key. Resets the pending counts
    /// and returns `true` if anything changed (scheduler should emit stats).
    pub fn expire_pending(&mut self, timer_key: &str) -> bool {
        self.pending_deadlines.remove(timer_key);
        // key is `{connectionId}|{modelKey}`
        let Some(pipe) = timer_key.rfind('|') else {
            return false;
        };
        let model_key = &timer_key[pipe + 1..];
        let mut changed = false;
        if let Some(v) = self.pending_by_model.get_mut(model_key) {
            if *v > 0 {
                *v = 0;
                changed = true;
            }
        }
        let conn_id = &timer_key[..pipe];
        if let Some(by_model) = self.pending_by_account.get_mut(conn_id) {
            if let Some(v) = by_model.get_mut(model_key) {
                if *v > 0 {
                    *v = 0;
                    changed = true;
                }
            }
        }
        changed
    }
}

// ── pure helpers ─────────────────────────────────────────────────────────────

/// `maskApiKey(key)`.
pub fn mask_api_key(key: Option<&str>) -> Option<String> {
    // `if (!key || typeof key !== "string") return null`
    let key = key.filter(|k| !k.is_empty())?;
    let trimmed = key.trim();
    // `.length` is UTF-16 units; chars() is the closest panic-free stand-in.
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 12 {
        // `trimmed.charAt(0) + "***"` — an all-space key yields just "***".
        let first: String = chars.first().map(|c| c.to_string()).unwrap_or_default();
        return Some(format!("{first}***"));
    }
    let head: String = chars[..8].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    Some(format!("{head}***{tail}"))
}

/// `getLocalDateKey(timestamp)` — `"YYYY-MM-DD"` in local time.
pub fn get_local_date_key(timestamp_ms: Option<i64>) -> String {
    use chrono::{Datelike, TimeZone};
    let dt = match timestamp_ms {
        Some(ms) => Local.timestamp_millis_opt(ms).unwrap(),
        None => Local::now(),
    };
    format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day())
}

/// Parse an ISO timestamp string into epoch milliseconds.
fn parse_ts_ms(ts: &str) -> Option<i64> {
    ts.parse::<chrono::DateTime<chrono::FixedOffset>>()
        .ok()
        .map(|d| d.timestamp_millis())
}

/// `formatLogDate(date)` — `"DD-MM-YYYY HH:MM:SS"`.
pub fn format_log_date(ts_ms: i64) -> String {
    use chrono::{Datelike, TimeZone, Timelike};
    let dt = Local.timestamp_millis_opt(ts_ms).unwrap();
    format!(
        "{:02}-{:02}-{} {:02}:{:02}:{:02}",
        dt.day(),
        dt.month(),
        dt.year(),
        dt.hour(),
        dt.minute(),
        dt.second(),
    )
}

// ── counter helpers ───────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct CounterVals {
    requests: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cached_tokens: i64,
    cost: f64,
}

fn add_to_counter(target: &mut Map<String, Value>, key: &str, vals: &CounterVals) {
    let entry = target.entry(key.to_string()).or_insert_with(
        || json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0}),
    );
    let obj = entry.as_object_mut().unwrap();
    inc_i64(obj, "requests", vals.requests);
    inc_i64(obj, "promptTokens", vals.prompt_tokens);
    inc_i64(obj, "completionTokens", vals.completion_tokens);
    inc_i64(obj, "cachedTokens", vals.cached_tokens);
    inc_f64(obj, "cost", vals.cost);
}

fn add_to_counter_meta(
    target: &mut Map<String, Value>,
    key: &str,
    vals: &CounterVals,
    meta: &Map<String, Value>,
) {
    add_to_counter(target, key, vals);
    if let Some(obj) = target.get_mut(key).and_then(Value::as_object_mut) {
        for (k, v) in meta {
            obj.insert(k.clone(), v.clone());
        }
    }
}

fn inc_i64(obj: &mut Map<String, Value>, key: &str, delta: i64) {
    let cur = obj.get(key).and_then(Value::as_i64).unwrap_or(0);
    obj.insert(key.to_string(), json!(cur + delta));
}

fn inc_f64(obj: &mut Map<String, Value>, key: &str, delta: f64) {
    let cur = obj.get(key).and_then(Value::as_f64).unwrap_or(0.0);
    obj.insert(key.to_string(), json!(cur + delta));
}

// ── aggregateEntryToDay ───────────────────────────────────────────────────────

struct EntryTokens {
    prompt: i64,
    completion: i64,
    cached: i64,
    cost: f64,
}

fn entry_tokens_from_value(tokens: &Value, cost: f64) -> EntryTokens {
    let prompt = tok(tokens, &["prompt_tokens", "input_tokens"]);
    let completion = tok(tokens, &["completion_tokens", "output_tokens"]);
    let cached = tok(tokens, &["cached_tokens", "cache_read_input_tokens"]);
    EntryTokens {
        prompt,
        completion,
        cached,
        cost,
    }
}

fn tok(tokens: &Value, keys: &[&str]) -> i64 {
    for k in keys {
        if let Some(v) = tokens.get(*k).and_then(Value::as_i64) {
            return v;
        }
    }
    0
}

/// `aggregateEntryToDay(day, entry)` — mutates the JSON object `day` in place.
#[allow(clippy::too_many_arguments)]
pub fn aggregate_entry_to_day(
    day: &mut Map<String, Value>,
    tokens: &Value,
    cost: f64,
    provider: Option<&str>,
    model: Option<&str>,
    connection_id: Option<&str>,
    api_key: Option<&str>,
    endpoint: Option<&str>,
) {
    let et = entry_tokens_from_value(tokens, cost);
    inc_i64(day, "requests", 1);
    inc_i64(day, "promptTokens", et.prompt);
    inc_i64(day, "completionTokens", et.completion);
    inc_i64(day, "cachedTokens", et.cached);
    inc_f64(day, "cost", et.cost);

    day.entry("byProvider").or_insert_with(|| json!({}));
    day.entry("byModel").or_insert_with(|| json!({}));
    day.entry("byAccount").or_insert_with(|| json!({}));
    day.entry("byApiKey").or_insert_with(|| json!({}));
    day.entry("byEndpoint").or_insert_with(|| json!({}));

    let vals = CounterVals {
        requests: 1,
        prompt_tokens: et.prompt,
        completion_tokens: et.completion,
        cached_tokens: et.cached,
        cost: et.cost,
    };

    // byProvider
    if let Some(prov) = provider.filter(|s| !s.is_empty()) {
        if let Some(by_prov) = day.get_mut("byProvider").and_then(Value::as_object_mut) {
            add_to_counter(by_prov, prov, &vals);
        }
    }

    // byModel
    let model_key = match (model, provider) {
        (Some(m), Some(p)) if !p.is_empty() => format!("{m}|{p}"),
        (Some(m), _) => m.to_string(),
        (None, _) => String::new(),
    };
    let mut model_meta = Map::new();
    model_meta.insert("rawModel".into(), json!(model));
    model_meta.insert("provider".into(), json!(provider));
    if let Some(by_model) = day.get_mut("byModel").and_then(Value::as_object_mut) {
        add_to_counter_meta(by_model, &model_key, &vals, &model_meta);
    }

    // byAccount
    if let Some(cid) = connection_id.filter(|s| !s.is_empty()) {
        let mut acct_meta = Map::new();
        acct_meta.insert("rawModel".into(), json!(model));
        acct_meta.insert("provider".into(), json!(provider));
        if let Some(by_acct) = day.get_mut("byAccount").and_then(Value::as_object_mut) {
            add_to_counter_meta(by_acct, cid, &vals, &acct_meta);
        }
    }

    // byApiKey
    let api_key_val = match api_key {
        Some(k) if !k.is_empty() => k.to_string(),
        _ => "local-no-key".to_string(),
    };
    let ak_model_key = format!(
        "{}|{}|{}",
        api_key_val,
        model.unwrap_or(""),
        provider.filter(|s| !s.is_empty()).unwrap_or("unknown")
    );
    let mut ak_meta = Map::new();
    ak_meta.insert("rawModel".into(), json!(model));
    ak_meta.insert("provider".into(), json!(provider));
    ak_meta.insert("apiKey".into(), json!(api_key.filter(|s| !s.is_empty())));
    if let Some(by_ak) = day.get_mut("byApiKey").and_then(Value::as_object_mut) {
        add_to_counter_meta(by_ak, &ak_model_key, &vals, &ak_meta);
    }

    // byEndpoint
    let ep = endpoint.filter(|s| !s.is_empty()).unwrap_or("Unknown");
    let ep_key = format!(
        "{}|{}|{}",
        ep,
        model.unwrap_or(""),
        provider.filter(|s| !s.is_empty()).unwrap_or("unknown")
    );
    let mut ep_meta = Map::new();
    ep_meta.insert("endpoint".into(), json!(ep));
    ep_meta.insert("rawModel".into(), json!(model));
    ep_meta.insert("provider".into(), json!(provider));
    if let Some(by_ep) = day.get_mut("byEndpoint").and_then(Value::as_object_mut) {
        add_to_counter_meta(by_ep, &ep_key, &vals, &ep_meta);
    }
}

// ── calculateCost ─────────────────────────────────────────────────────────────

/// `calculateCost(provider, model, tokens)` → dollars.
/// Returns 0.0 on any failure (same as the JS `catch` returning 0).
pub fn calculate_cost(
    db: &Database,
    provider: Option<&str>,
    model: Option<&str>,
    tokens: &Value,
) -> f64 {
    if !tokens.is_object() || provider.is_none() || model.is_none() {
        return 0.0;
    }
    let pricing_row = get_pricing_for_model(db, provider, model).ok().flatten();
    // Convert from db-repos Value pricing to pricing-core Pricing struct
    let pricing = pricing_row.map(|v| pricing_core::Pricing {
        input: v.get("input").and_then(Value::as_f64),
        output: v.get("output").and_then(Value::as_f64),
        cached: v.get("cached").and_then(Value::as_f64),
        reasoning: v.get("reasoning").and_then(Value::as_f64),
        cache_creation: v.get("cache_creation").and_then(Value::as_f64),
    });
    pricing_core::calculate_cost_from_tokens(Some(tokens), pricing)
}

// ── trackPendingRequest ───────────────────────────────────────────────────────

/// `trackPendingRequest(model, provider, connectionId, started, error)`.
///
/// Returns `(should_emit, timer_key)`:
/// - `should_emit` → caller should debounce a "pending" stats event.
/// - `timer_key` is `Some(k)` when a new timeout must be armed (scheduler sets
///   deadline = `now + PENDING_TIMEOUT_MS`), or `None` when one was cancelled.
pub fn track_pending_request(
    tracker: &mut UsageTracker,
    model: &str,
    provider: Option<&str>,
    connection_id: Option<&str>,
    started: bool,
    error: bool,
    now_ms: u64,
) -> (bool, Option<String>) {
    let model_key = match provider.filter(|s| !s.is_empty()) {
        Some(p) => format!("{model} ({p})"),
        None => model.to_string(),
    };
    let timer_key = format!("{}|{}", connection_id.unwrap_or(""), model_key);

    // byModel
    let cur = tracker
        .pending_by_model
        .get(&model_key)
        .copied()
        .unwrap_or(0);
    let next = (cur + if started { 1 } else { -1 }).max(0);
    if next == 0 {
        tracker.pending_by_model.remove(&model_key);
    } else {
        tracker.pending_by_model.insert(model_key.clone(), next);
    }

    // byAccount
    if let Some(cid) = connection_id.filter(|s| !s.is_empty()) {
        let by_model = tracker
            .pending_by_account
            .entry(cid.to_string())
            .or_default();
        let cur_a = by_model.get(&model_key).copied().unwrap_or(0);
        let next_a = (cur_a + if started { 1 } else { -1 }).max(0);
        if next_a == 0 {
            by_model.remove(&model_key);
            if by_model.is_empty() {
                tracker.pending_by_account.remove(cid);
            }
        } else {
            tracker
                .pending_by_account
                .entry(cid.to_string())
                .or_default()
                .insert(model_key.clone(), next_a);
        }
    }

    let arm_timer = if started {
        tracker
            .pending_deadlines
            .insert(timer_key.clone(), now_ms + PENDING_TIMEOUT_MS);
        Some(timer_key)
    } else {
        tracker.pending_deadlines.remove(&timer_key);
        // error on stop → record last error provider
        if error {
            if let Some(p) = provider.filter(|s| !s.is_empty()) {
                tracker.last_error_provider = p.to_lowercase();
                tracker.last_error_ts = now_ms;
            }
        }
        None
    };

    (true, arm_timer)
}

// ── getActiveRequests ─────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ActiveRequest {
    pub model: String,
    pub provider: String,
    pub account: String,
    pub count: i64,
}

#[derive(Debug, Clone)]
pub struct RecentRequest {
    pub timestamp: String,
    pub model: String,
    pub provider: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub status: String,
}

#[derive(Debug)]
pub struct ActiveRequestsResult {
    pub active_requests: Vec<ActiveRequest>,
    pub recent_requests: Vec<RecentRequest>,
    pub error_provider: String,
}

/// `getActiveRequests()`.
pub fn get_active_requests(
    tracker: &mut UsageTracker,
    db: &Database,
    now_ms: u64,
) -> ActiveRequestsResult {
    let conn_map = tracker.connection_map_cached(db, now_ms).clone();

    let mut active_requests = Vec::new();
    for (connection_id, models) in &tracker.pending_by_account {
        for (model_key, &count) in models {
            if count > 0 {
                let account_name = conn_map.get(connection_id).cloned().unwrap_or_else(|| {
                    format!(
                        "Account {}...",
                        &connection_id[..8.min(connection_id.len())]
                    )
                });
                let (model, provider) = split_model_key(model_key);
                active_requests.push(ActiveRequest {
                    model,
                    provider,
                    account: account_name,
                    count,
                });
            }
        }
    }

    tracker.ensure_ring_initialized(db);
    let error_provider = if now_ms.saturating_sub(tracker.last_error_ts) < 10_000 {
        tracker.last_error_provider.clone()
    } else {
        String::new()
    };

    let mut seen = std::collections::HashSet::new();
    let mut sorted = tracker.ring.clone();
    sorted.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));

    let recent_requests = sorted
        .iter()
        .filter_map(|e| {
            let t = &e.tokens;
            let pt = tok(t, &["prompt_tokens", "input_tokens"]);
            let ct = tok(t, &["completion_tokens", "output_tokens"]);
            if pt == 0 && ct == 0 {
                return None;
            }
            let minute = e.timestamp.get(..16).unwrap_or("").to_string();
            let key = format!(
                "{}|{}|{}|{}|{}",
                e.model.as_deref().unwrap_or(""),
                e.provider.as_deref().unwrap_or(""),
                pt,
                ct,
                minute
            );
            if seen.contains(&key) {
                return None;
            }
            seen.insert(key);
            Some(RecentRequest {
                timestamp: e.timestamp.clone(),
                model: e.model.clone().unwrap_or_default(),
                provider: e.provider.clone().unwrap_or_default(),
                prompt_tokens: pt,
                completion_tokens: ct,
                status: e.status.clone(),
            })
        })
        .take(20)
        .collect();

    ActiveRequestsResult {
        active_requests,
        recent_requests,
        error_provider,
    }
}

fn split_model_key(key: &str) -> (String, String) {
    if let Some(caps) = model_key_re().captures(key) {
        (caps[1].to_string(), caps[2].to_string())
    } else {
        (key.to_string(), "unknown".to_string())
    }
}

// ── saveRequestUsage ──────────────────────────────────────────────────────────

/// Entry passed to [`save_request_usage`].
pub struct UsageEntry {
    pub timestamp: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub api_key: Option<String>,
    pub endpoint: Option<String>,
    pub status: Option<String>,
    pub tokens: Value,
    pub cost: Option<f64>,
}

/// `saveRequestUsage(entry)`.
///
/// Returns `Ok(true)` when a row was inserted (caller should emit "update"
/// stats), `Ok(false)` on dedup, `Err` on DB failure (caller logs-and-swallows
/// as the JS source does).
pub fn save_request_usage(
    tracker: &mut UsageTracker,
    db: &Database,
    entry: &mut UsageEntry,
    now_ms: u64,
) -> Result<bool> {
    let now_iso = chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();

    if entry.timestamp.is_none() {
        entry.timestamp = Some(now_iso);
    }

    // Calculate cost (0 on failure — same as JS catch)
    let cost = entry.cost.unwrap_or_else(|| {
        calculate_cost(
            db,
            entry.provider.as_deref(),
            entry.model.as_deref(),
            &entry.tokens,
        )
    });
    entry.cost = Some(cost);

    let tokens = &entry.tokens;
    let prompt_tokens = tok(tokens, &["prompt_tokens", "input_tokens"]);
    let completion_tokens = tok(tokens, &["completion_tokens", "output_tokens"]);

    let ts = entry.timestamp.as_deref().unwrap_or("");
    let provider = entry.provider.as_deref();
    let model = entry.model.as_deref();
    let connection_id = entry.connection_id.as_deref();
    let api_key = entry.api_key.as_deref();
    let endpoint = entry.endpoint.as_deref();
    let status = entry.status.as_deref().unwrap_or("ok");

    let inserted = db.transaction(|txn| {
        // Dedup check
        let existing = txn.get(
            "SELECT id, endpoint FROM usageHistory \
             WHERE timestamp = ? \
               AND COALESCE(provider, '') = COALESCE(?, '') \
               AND COALESCE(model, '') = COALESCE(?, '') \
               AND COALESCE(connectionId, '') = COALESCE(?, '') \
               AND COALESCE(apiKey, '') = COALESCE(?, '') \
               AND promptTokens = ? \
               AND completionTokens = ? \
             ORDER BY id DESC LIMIT 1",
            &[
                json!(ts),
                json!(provider),
                json!(model),
                json!(connection_id),
                json!(api_key),
                json!(prompt_tokens),
                json!(completion_tokens),
            ],
        )?;

        if let Some(row) = existing {
            // Backfill missing endpoint
            let has_endpoint = row
                .get("endpoint")
                .map(|v| !v.is_null() && v.as_str().map(|s| !s.is_empty()).unwrap_or(false))
                .unwrap_or(false);
            if !has_endpoint {
                if let Some(ep) = endpoint.filter(|s| !s.is_empty()) {
                    let id = row.get("id").cloned().unwrap_or(Value::Null);
                    txn.run(
                        "UPDATE usageHistory SET endpoint = ? WHERE id = ?",
                        &[json!(ep), id],
                    )?;
                }
            }
            return Ok(false);
        }

        // Insert history row
        let tokens_json = db_core::stringify_json(Some(tokens));
        txn.run(
            "INSERT INTO usageHistory(timestamp, provider, model, connectionId, apiKey, endpoint, \
             promptTokens, completionTokens, cost, status, tokens, meta) \
             VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            &[
                json!(ts),
                json!(provider),
                json!(model),
                json!(connection_id),
                json!(api_key),
                json!(endpoint),
                json!(prompt_tokens),
                json!(completion_tokens),
                json!(cost),
                json!(status),
                json!(tokens_json),
                json!("{}"),
            ],
        )?;

        // Daily aggregate upsert
        let date_key = get_local_date_key(parse_ts_ms(ts).or(Some(now_ms as i64)));
        let row = txn.get(
            "SELECT data FROM usageDaily WHERE dateKey = ?",
            &[json!(&date_key)],
        )?;
        let mut day: Map<String, Value> = match row {
            Some(r) => {
                let txt = r.get("data").and_then(Value::as_str);
                db_core::parse_json_or(txt, json!({}))
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            }
            None => {
                let mut m = Map::new();
                m.insert("requests".into(), json!(0));
                m.insert("promptTokens".into(), json!(0));
                m.insert("completionTokens".into(), json!(0));
                m.insert("cost".into(), json!(0));
                m.insert("byProvider".into(), json!({}));
                m.insert("byModel".into(), json!({}));
                m.insert("byAccount".into(), json!({}));
                m.insert("byApiKey".into(), json!({}));
                m.insert("byEndpoint".into(), json!({}));
                m
            }
        };

        aggregate_entry_to_day(
            &mut day,
            tokens,
            cost,
            provider,
            model,
            connection_id,
            api_key,
            endpoint,
        );

        let day_json = db_core::stringify_json(Some(&Value::Object(day)));
        txn.run(
            "INSERT INTO usageDaily(dateKey, data) VALUES(?, ?) \
             ON CONFLICT(dateKey) DO UPDATE SET data = excluded.data",
            &[json!(date_key), json!(day_json)],
        )?;

        // Atomic lifetime counter
        let cur_row = txn.get(
            "SELECT value FROM _meta WHERE key = 'totalRequestsLifetime'",
            &[],
        )?;
        let next_count = cur_row
            .as_ref()
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0)
            + 1;
        txn.run(
            "INSERT INTO _meta(key, value) VALUES('totalRequestsLifetime', ?) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[json!(next_count.to_string())],
        )?;

        Ok(true)
    })?;

    if inserted {
        tracker.push_to_ring(RingEntry {
            timestamp: ts.to_string(),
            provider: provider.map(str::to_string),
            model: model.map(str::to_string),
            connection_id: connection_id.map(str::to_string),
            api_key: api_key.map(str::to_string),
            endpoint: endpoint.map(str::to_string),
            cost,
            status: status.to_string(),
            tokens: tokens.clone(),
        });
    }

    Ok(inserted)
}

// ── getUsageHistory ───────────────────────────────────────────────────────────

pub struct HistoryFilter<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub start_date: Option<&'a str>,
    pub end_date: Option<&'a str>,
}

/// `getUsageHistory(filter)`.
pub fn get_usage_history(
    db: &Database,
    filter: &HistoryFilter<'_>,
) -> Result<Vec<Map<String, Value>>> {
    let mut conds = Vec::new();
    let mut params: Vec<Value> = Vec::new();

    if let Some(p) = filter.provider {
        conds.push("provider = ?");
        params.push(json!(p));
    }
    if let Some(m) = filter.model {
        conds.push("model = ?");
        params.push(json!(m));
    }
    if let Some(s) = filter.start_date {
        // `new Date(filter.startDate).toISOString()`
        if let Some(iso) = parse_date_to_iso(s) {
            conds.push("timestamp >= ?");
            params.push(json!(iso));
        }
    }
    if let Some(e) = filter.end_date {
        if let Some(iso) = parse_date_to_iso(e) {
            conds.push("timestamp <= ?");
            params.push(json!(iso));
        }
    }

    let where_clause = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };

    let sql = format!(
        "SELECT timestamp, provider, model, connectionId, apiKey, endpoint, cost, status, tokens \
         FROM usageHistory {where_clause} ORDER BY id ASC"
    );
    let rows = db.all(&sql, &params)?;

    Ok(rows
        .iter()
        .map(|r| {
            let tokens_txt = r.get("tokens").and_then(Value::as_str);
            let tokens = db_core::parse_json_or(tokens_txt, json!({}));
            let api_key = r.get("apiKey").and_then(Value::as_str);
            let mut m = Map::new();
            m.insert("timestamp".into(), col_v(r, "timestamp"));
            m.insert("provider".into(), col_v(r, "provider"));
            m.insert("model".into(), col_v(r, "model"));
            m.insert("connectionId".into(), col_v(r, "connectionId"));
            m.insert("apiKeyMasked".into(), json!(mask_api_key(api_key)));
            m.insert("endpoint".into(), col_v(r, "endpoint"));
            m.insert("cost".into(), col_v(r, "cost"));
            m.insert("status".into(), col_v(r, "status"));
            m.insert("tokens".into(), tokens);
            m
        })
        .collect())
}

fn parse_date_to_iso(s: &str) -> Option<String> {
    // Try ISO8601 first
    if let Ok(dt) = s.parse::<chrono::DateTime<chrono::FixedOffset>>() {
        return Some(dt.to_rfc3339());
    }
    // Try `YYYY-MM-DD`
    if let Ok(nd) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let dt = nd.and_hms_opt(0, 0, 0)?;
        return Some(format!("{}", dt.format("%Y-%m-%dT%H:%M:%S%.3fZ")));
    }
    None
}

// ── loadDaysInRange ───────────────────────────────────────────────────────────

fn load_days_in_range(db: &Database, max_days: Option<u32>) -> Result<Vec<db_sqlite::Row>> {
    match max_days {
        None => db.all(
            "SELECT dateKey, data FROM usageDaily ORDER BY dateKey ASC",
            &[],
        ),
        Some(n) => {
            use chrono::{Datelike, Duration};
            let today = Local::now().date_naive();
            let cutoff = today - Duration::days((n as i64) - 1);
            let cutoff_key = format!(
                "{:04}-{:02}-{:02}",
                cutoff.year(),
                cutoff.month(),
                cutoff.day()
            );
            db.all(
                "SELECT dateKey, data FROM usageDaily WHERE dateKey >= ? ORDER BY dateKey ASC",
                &[json!(cutoff_key)],
            )
        }
    }
}

// ── getUsageStats ─────────────────────────────────────────────────────────────

/// `getUsageStats(period)` — period: `"all"`, `"24h"`, `"today"`, `"7d"`,
/// `"30d"`, `"60d"`.
pub fn get_usage_stats(
    tracker: &UsageTracker,
    db: &Database,
    period: &str,
    now_ms: u64,
) -> Result<Map<String, Value>> {
    // Build lookup maps from live DB
    let all_connections = get_provider_connections(
        db,
        &ConnFilter {
            provider: None,
            is_active: None,
        },
    )
    .unwrap_or_default();
    let mut connection_map: HashMap<String, String> = HashMap::new();
    for c in &all_connections {
        if let Some(id) = c.get("id").and_then(Value::as_str) {
            let name = c
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| c.get("email").and_then(Value::as_str))
                .unwrap_or(id)
                .to_string();
            connection_map.insert(id.to_string(), name);
        }
    }

    let all_nodes = get_provider_nodes(db, None).unwrap_or_default();
    let mut provider_node_name_map: HashMap<String, String> = HashMap::new();
    for n in &all_nodes {
        if let (Some(id), Some(name)) = (
            n.get("id").and_then(Value::as_str),
            n.get("name").and_then(Value::as_str),
        ) {
            if !id.is_empty() && !name.is_empty() {
                provider_node_name_map.insert(id.to_string(), name.to_string());
            }
        }
    }

    let all_api_keys = get_api_keys(db).unwrap_or_default();
    let mut api_key_map: HashMap<String, (String, String)> = HashMap::new(); // key -> (name, id)
    for k in &all_api_keys {
        if let Some(key_str) = k.get("key").and_then(Value::as_str) {
            let key_trimmed = key_str.trim().to_string();
            let name = k
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let id = k
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            api_key_map.insert(key_trimmed, (name, id));
        }
    }

    // Recent requests (last 100 from DB, deduped to 20)
    let recent_rows = db.all(
        "SELECT timestamp, provider, model, tokens, status FROM usageHistory ORDER BY id DESC LIMIT 100",
        &[],
    )?;
    let mut seen_recent = std::collections::HashSet::new();
    let recent_requests: Vec<Value> = recent_rows
        .iter()
        .filter_map(|r| {
            let tokens_txt = r.get("tokens").and_then(Value::as_str);
            let t = db_core::parse_json_or(tokens_txt, json!({}));
            let pt = tok(&t, &["prompt_tokens", "input_tokens"]);
            let ct = tok(&t, &["completion_tokens", "output_tokens"]);
            let cached = tok(&t, &["cached_tokens", "cache_read_input_tokens"]);
            if pt == 0 && ct == 0 {
                return None;
            }
            let ts = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
            let model = r.get("model").and_then(Value::as_str).unwrap_or("");
            let provider = r.get("provider").and_then(Value::as_str).unwrap_or("");
            let minute = ts.get(..16).unwrap_or("").to_string();
            let key = format!("{model}|{provider}|{pt}|{ct}|{minute}");
            if seen_recent.contains(&key) {
                return None;
            }
            seen_recent.insert(key);
            Some(json!({
                "timestamp": ts,
                "model": model,
                "provider": provider,
                "promptTokens": pt,
                "completionTokens": ct,
                "cachedTokens": cached,
                "status": r.get("status").and_then(Value::as_str).unwrap_or("ok"),
            }))
        })
        .take(20)
        .collect();

    // last10Minutes buckets
    let now_dt = chrono::Utc::now();
    let current_minute_start_ms = (now_dt.timestamp_millis() / 60_000) * 60_000;
    let ten_ago_ms = current_minute_start_ms - 9 * 60_000;
    let mut bucket_map: std::collections::BTreeMap<i64, Map<String, Value>> = {
        let mut m = std::collections::BTreeMap::new();
        for i in 0..10i64 {
            let ts_ms = current_minute_start_ms - (9 - i) * 60_000;
            let mut b = Map::new();
            b.insert("requests".into(), json!(0));
            b.insert("promptTokens".into(), json!(0));
            b.insert("completionTokens".into(), json!(0));
            b.insert("cost".into(), json!(0));
            m.insert(ts_ms, b);
        }
        m
    };
    let recent10 = db.all(
        "SELECT timestamp, promptTokens, completionTokens, cost FROM usageHistory \
         WHERE timestamp >= ? AND timestamp <= ?",
        &[
            json!(
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ten_ago_ms)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string()
            ),
            json!(now_dt.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
        ],
    )?;
    for r in &recent10 {
        let ts_str = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
        if let Some(ms) = parse_ts_ms(ts_str) {
            let minute_start = (ms / 60_000) * 60_000;
            if let Some(b) = bucket_map.get_mut(&minute_start) {
                inc_i64(b, "requests", 1);
                inc_i64(
                    b,
                    "promptTokens",
                    r.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                );
                inc_i64(
                    b,
                    "completionTokens",
                    r.get("completionTokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                );
                inc_f64(
                    b,
                    "cost",
                    r.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                );
            }
        }
    }
    let last10_minutes: Vec<Value> = bucket_map.into_values().map(Value::Object).collect();

    // Active requests from in-memory pending
    let mut active_requests: Vec<Value> = Vec::new();
    for (connection_id, models) in &tracker.pending_by_account {
        for (model_key, &count) in models {
            if count > 0 {
                let account_name =
                    connection_map
                        .get(connection_id)
                        .cloned()
                        .unwrap_or_else(|| {
                            format!(
                                "Account {}...",
                                &connection_id[..8.min(connection_id.len())]
                            )
                        });
                let (model, provider) = split_model_key(model_key);
                active_requests.push(json!({
                    "model": model,
                    "provider": provider,
                    "account": account_name,
                    "count": count,
                }));
            }
        }
    }

    let error_provider = if now_ms.saturating_sub(tracker.last_error_ts) < 10_000 {
        tracker.last_error_provider.clone()
    } else {
        String::new()
    };

    let pending_val = {
        let by_model: Map<String, Value> = tracker
            .pending_by_model
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let by_account: Map<String, Value> = tracker
            .pending_by_account
            .iter()
            .map(|(cid, models)| {
                let m: Map<String, Value> =
                    models.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                (cid.clone(), Value::Object(m))
            })
            .collect();
        json!({"byModel": by_model, "byAccount": by_account})
    };

    let mut stats = Map::new();
    stats.insert("totalRequests".into(), json!(0i64));
    stats.insert("totalPromptTokens".into(), json!(0i64));
    stats.insert("totalCompletionTokens".into(), json!(0i64));
    stats.insert("totalCachedTokens".into(), json!(0i64));
    stats.insert("totalCost".into(), json!(0.0f64));
    stats.insert("byProvider".into(), json!({}));
    stats.insert("byModel".into(), json!({}));
    stats.insert("byAccount".into(), json!({}));
    stats.insert("byApiKey".into(), json!({}));
    stats.insert("byEndpoint".into(), json!({}));
    stats.insert("last10Minutes".into(), Value::Array(last10_minutes));
    stats.insert("pending".into(), pending_val);
    stats.insert("activeRequests".into(), Value::Array(active_requests));
    stats.insert("recentRequests".into(), Value::Array(recent_requests));
    stats.insert("errorProvider".into(), json!(error_provider));

    let use_daily = period != "24h" && period != "today";

    if use_daily {
        let max_days: Option<u32> = match period {
            "7d" => Some(7),
            "30d" => Some(30),
            "60d" => Some(60),
            _ => None,
        };
        let day_rows = load_days_in_range(db, max_days)?;

        for dr in &day_rows {
            let date_key = dr.get("dateKey").and_then(Value::as_str).unwrap_or("");
            let txt = dr.get("data").and_then(Value::as_str);
            let day: Map<String, Value> = db_core::parse_json_or(txt, json!({}))
                .as_object()
                .cloned()
                .unwrap_or_default();

            inc_i64(
                &mut stats,
                "totalPromptTokens",
                day.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
            );
            inc_i64(
                &mut stats,
                "totalCompletionTokens",
                day.get("completionTokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
            inc_i64(
                &mut stats,
                "totalCachedTokens",
                day.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
            );
            inc_f64(
                &mut stats,
                "totalCost",
                day.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
            );

            // byProvider
            if let Some(by_prov) = day.get("byProvider").and_then(Value::as_object) {
                for (prov, p) in by_prov {
                    let target = stats
                        .get_mut("byProvider")
                        .and_then(Value::as_object_mut)
                        .unwrap();
                    let entry = target.entry(prov.clone()).or_insert_with(|| {
                        json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0})
                    });
                    let obj = entry.as_object_mut().unwrap();
                    inc_i64(
                        obj,
                        "requests",
                        p.get("requests").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "promptTokens",
                        p.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "completionTokens",
                        p.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "cachedTokens",
                        p.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_f64(
                        obj,
                        "cost",
                        p.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                }
            }

            // byModel
            if let Some(by_model) = day.get("byModel").and_then(Value::as_object) {
                for (mk, m) in by_model {
                    let raw_model = m
                        .get("rawModel")
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| mk.split('|').next().unwrap_or(""))
                        .to_string();
                    let provider_id = m
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| mk.split('|').nth(1).unwrap_or(""))
                        .to_string();
                    let stats_key = if !provider_id.is_empty() {
                        format!("{raw_model} ({provider_id})")
                    } else {
                        raw_model.clone()
                    };
                    let provider_display = provider_node_name_map
                        .get(&provider_id)
                        .cloned()
                        .unwrap_or_else(|| provider_id.clone());
                    let target = stats
                        .get_mut("byModel")
                        .and_then(Value::as_object_mut)
                        .unwrap();
                    let entry = target.entry(stats_key).or_insert_with(|| {
                        json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":raw_model,"provider":provider_display,"lastUsed":date_key})
                    });
                    let obj = entry.as_object_mut().unwrap();
                    inc_i64(
                        obj,
                        "requests",
                        m.get("requests").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "promptTokens",
                        m.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "completionTokens",
                        m.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "cachedTokens",
                        m.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_f64(
                        obj,
                        "cost",
                        m.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                    if date_key > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                        obj.insert("lastUsed".into(), json!(date_key));
                    }
                }
            }

            // byAccount
            if let Some(by_acct) = day.get("byAccount").and_then(Value::as_object) {
                for (conn_id, a) in by_acct {
                    let raw_model = a
                        .get("rawModel")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_id = a
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_display = provider_node_name_map
                        .get(&provider_id)
                        .cloned()
                        .unwrap_or_else(|| provider_id.clone());
                    let acct_name = connection_map.get(conn_id).cloned().unwrap_or_else(|| {
                        format!("Account {}...", &conn_id[..8.min(conn_id.len())])
                    });
                    let acct_key = format!("{raw_model} ({provider_id} - {acct_name})");
                    let target = stats
                        .get_mut("byAccount")
                        .and_then(Value::as_object_mut)
                        .unwrap();
                    let entry = target.entry(acct_key).or_insert_with(|| {
                        json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":raw_model,"provider":provider_display,"connectionId":conn_id,"accountName":acct_name,"lastUsed":date_key})
                    });
                    let obj = entry.as_object_mut().unwrap();
                    inc_i64(
                        obj,
                        "requests",
                        a.get("requests").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "promptTokens",
                        a.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "completionTokens",
                        a.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "cachedTokens",
                        a.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_f64(
                        obj,
                        "cost",
                        a.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                    if date_key > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                        obj.insert("lastUsed".into(), json!(date_key));
                    }
                }
            }

            // byApiKey
            if let Some(by_ak) = day.get("byApiKey").and_then(Value::as_object) {
                for (ak_key, ak) in by_ak {
                    let raw_model = ak
                        .get("rawModel")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_id = ak
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_display = provider_node_name_map
                        .get(&provider_id)
                        .cloned()
                        .unwrap_or_else(|| provider_id.clone());
                    let api_key_val = ak
                        .get("apiKey")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string());
                    let key_info = api_key_val.as_deref().and_then(|k| api_key_map.get(k));
                    let api_key_masked = mask_api_key(api_key_val.as_deref());
                    let key_name = key_info
                        .map(|(name, _)| name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| {
                            if let Some(ref masked) = api_key_masked {
                                masked.clone()
                            } else {
                                "Local (No API Key)".to_string()
                            }
                        });
                    let api_key_key = api_key_masked
                        .clone()
                        .unwrap_or_else(|| "local-no-key".to_string());
                    let target = stats
                        .get_mut("byApiKey")
                        .and_then(Value::as_object_mut)
                        .unwrap();
                    let entry = target.entry(ak_key.clone()).or_insert_with(|| {
                        json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":raw_model,"provider":provider_display,"apiKeyMasked":api_key_masked,"keyName":key_name,"apiKeyKey":api_key_key,"lastUsed":date_key})
                    });
                    let obj = entry.as_object_mut().unwrap();
                    inc_i64(
                        obj,
                        "requests",
                        ak.get("requests").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "promptTokens",
                        ak.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "completionTokens",
                        ak.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "cachedTokens",
                        ak.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_f64(
                        obj,
                        "cost",
                        ak.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                    if date_key > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                        obj.insert("lastUsed".into(), json!(date_key));
                    }
                }
            }

            // byEndpoint
            if let Some(by_ep) = day.get("byEndpoint").and_then(Value::as_object) {
                for (ep_key, ep) in by_ep {
                    let endpoint = ep
                        .get("endpoint")
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| ep_key.split('|').next().unwrap_or("Unknown"))
                        .to_string();
                    let raw_model = ep
                        .get("rawModel")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_id = ep
                        .get("provider")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let provider_display = provider_node_name_map
                        .get(&provider_id)
                        .cloned()
                        .unwrap_or_else(|| provider_id.clone());
                    let target = stats
                        .get_mut("byEndpoint")
                        .and_then(Value::as_object_mut)
                        .unwrap();
                    let entry = target.entry(ep_key.clone()).or_insert_with(|| {
                        json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"endpoint":endpoint,"rawModel":raw_model,"provider":provider_display,"lastUsed":date_key})
                    });
                    let obj = entry.as_object_mut().unwrap();
                    inc_i64(
                        obj,
                        "requests",
                        ep.get("requests").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "promptTokens",
                        ep.get("promptTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "completionTokens",
                        ep.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0),
                    );
                    inc_i64(
                        obj,
                        "cachedTokens",
                        ep.get("cachedTokens").and_then(Value::as_i64).unwrap_or(0),
                    );
                    inc_f64(
                        obj,
                        "cost",
                        ep.get("cost").and_then(Value::as_f64).unwrap_or(0.0),
                    );
                    if date_key > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                        obj.insert("lastUsed".into(), json!(date_key));
                    }
                }
            }
        }

        // 2-day overlay window for exact lastUsed timestamps
        let overlay_window_ms: i64 = 2 * 86_400_000;
        let period_ms: i64 = match period {
            "7d" => 7 * 86_400_000,
            "30d" => 30 * 86_400_000,
            "60d" => 60 * 86_400_000,
            _ => 0,
        };
        let overlay_cutoff_ms = if period_ms > 0 {
            (now_ms as i64 - period_ms).max(now_ms as i64 - overlay_window_ms)
        } else {
            now_ms as i64 - overlay_window_ms
        };
        let overlay_cutoff_iso =
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(overlay_cutoff_ms)
                .unwrap()
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();

        let hist_rows = db.all(
            "SELECT timestamp, provider, model, connectionId, apiKey, endpoint FROM usageHistory \
             WHERE timestamp >= ?",
            &[json!(overlay_cutoff_iso)],
        )?;

        for e in &hist_rows {
            let ts = match e.get("timestamp").and_then(Value::as_str) {
                Some(s) => s,
                None => continue,
            };
            let model_str = e.get("model").and_then(Value::as_str).unwrap_or("");
            let provider_str = e.get("provider").and_then(Value::as_str).unwrap_or("");
            let model_key = if !provider_str.is_empty() {
                format!("{model_str} ({provider_str})")
            } else {
                model_str.to_string()
            };
            if let Some(entry) = stats
                .get_mut("byModel")
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut(&model_key))
            {
                let obj = entry.as_object_mut().unwrap();
                let last = obj.get("lastUsed").and_then(Value::as_str).unwrap_or("");
                if ts > last {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }

            if let Some(cid) = e
                .get("connectionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let acct_name = connection_map
                    .get(cid)
                    .cloned()
                    .unwrap_or_else(|| format!("Account {}...", &cid[..8.min(cid.len())]));
                let acct_key = format!("{model_str} ({provider_str} - {acct_name})");
                if let Some(entry) = stats
                    .get_mut("byAccount")
                    .and_then(Value::as_object_mut)
                    .and_then(|m| m.get_mut(&acct_key))
                {
                    let obj = entry.as_object_mut().unwrap();
                    let last = obj.get("lastUsed").and_then(Value::as_str).unwrap_or("");
                    if ts > last {
                        obj.insert("lastUsed".into(), json!(ts));
                    }
                }
            }

            let ak_str = e.get("apiKey").and_then(Value::as_str);
            let ak_key_str = match ak_str.filter(|s| !s.is_empty()) {
                Some(k) => format!(
                    "{k}|{model_str}|{}",
                    if provider_str.is_empty() {
                        "unknown"
                    } else {
                        provider_str
                    }
                ),
                None => "local-no-key".to_string(),
            };
            if let Some(entry) = stats
                .get_mut("byApiKey")
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut(&ak_key_str))
            {
                let obj = entry.as_object_mut().unwrap();
                let last = obj.get("lastUsed").and_then(Value::as_str).unwrap_or("");
                if ts > last {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }

            let ep_str = e
                .get("endpoint")
                .and_then(Value::as_str)
                .unwrap_or("Unknown");
            let ep_key = format!(
                "{ep_str}|{model_str}|{}",
                if provider_str.is_empty() {
                    "unknown"
                } else {
                    provider_str
                }
            );
            if let Some(entry) = stats
                .get_mut("byEndpoint")
                .and_then(Value::as_object_mut)
                .and_then(|m| m.get_mut(&ep_key))
            {
                let obj = entry.as_object_mut().unwrap();
                let last = obj.get("lastUsed").and_then(Value::as_str).unwrap_or("");
                if ts > last {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }
        }
        // suppress unused warning
        let _ = overlay_cutoff_ms;
    } else {
        // 24h / today — live history
        let cutoff = if period == "today" {
            use chrono::Datelike;
            let today = Local::now();
            format!(
                "{:04}-{:02}-{:02}T00:00:00.000Z",
                today.year(),
                today.month(),
                today.day()
            )
        } else {
            chrono::DateTime::<chrono::Utc>::from_timestamp_millis(
                now_ms as i64 - PERIOD_MS_24H as i64,
            )
            .unwrap()
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string()
        };

        let filtered = db.all(
            "SELECT timestamp, provider, model, connectionId, apiKey, endpoint, \
             promptTokens, completionTokens, cost, tokens FROM usageHistory \
             WHERE timestamp >= ?",
            &[json!(cutoff)],
        )?;

        for r in &filtered {
            let tokens_txt = r.get("tokens").and_then(Value::as_str);
            let tokens = db_core::parse_json_or(tokens_txt, json!({}));
            let pt = tok(&tokens, &["prompt_tokens", "input_tokens"])
                .max(r.get("promptTokens").and_then(Value::as_i64).unwrap_or(0));
            let ct = tok(&tokens, &["completion_tokens", "output_tokens"]).max(
                r.get("completionTokens")
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            );
            let cached = tok(&tokens, &["cached_tokens", "cache_read_input_tokens"]);
            let entry_cost = r.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
            let provider_str = r.get("provider").and_then(Value::as_str).unwrap_or("");
            let model_str = r.get("model").and_then(Value::as_str).unwrap_or("");
            let ts = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
            let provider_display = provider_node_name_map
                .get(provider_str)
                .cloned()
                .unwrap_or_else(|| provider_str.to_string());

            inc_i64(&mut stats, "totalPromptTokens", pt);
            inc_i64(&mut stats, "totalCompletionTokens", ct);
            inc_i64(&mut stats, "totalCachedTokens", cached);
            inc_f64(&mut stats, "totalCost", entry_cost);

            // byProvider
            {
                let target = stats
                    .get_mut("byProvider")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(provider_str.to_string()).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
            }

            // byModel
            let model_key = if !provider_str.is_empty() {
                format!("{model_str} ({provider_str})")
            } else {
                model_str.to_string()
            };
            {
                let target = stats
                    .get_mut("byModel")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(model_key).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":model_str,"provider":provider_display,"lastUsed":ts})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
                if ts > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }

            // byAccount
            if let Some(cid) = r
                .get("connectionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let acct_name = connection_map
                    .get(cid)
                    .cloned()
                    .unwrap_or_else(|| format!("Account {}...", &cid[..8.min(cid.len())]));
                let acct_key = format!("{model_str} ({provider_str} - {acct_name})");
                let target = stats
                    .get_mut("byAccount")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(acct_key).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":model_str,"provider":provider_display.clone(),"connectionId":cid,"accountName":acct_name,"lastUsed":ts})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
                if ts > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }

            // byApiKey
            let api_key_str = r.get("apiKey").and_then(Value::as_str);
            if let Some(ak) = api_key_str.filter(|s| !s.is_empty()) {
                let ak_trimmed = ak.trim();
                let key_info = api_key_map.get(ak_trimmed);
                let api_key_masked = mask_api_key(Some(ak));
                let key_name = key_info
                    .map(|(n, _)| n.clone())
                    .filter(|n| !n.is_empty())
                    .or_else(|| api_key_masked.clone())
                    .unwrap_or_else(|| format!("{}...", &ak[..8.min(ak.len())]));
                let ak_key = format!(
                    "{ak}|{model_str}|{}",
                    if provider_str.is_empty() {
                        "unknown"
                    } else {
                        provider_str
                    }
                );
                let target = stats
                    .get_mut("byApiKey")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(ak_key).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":model_str,"provider":provider_display.clone(),"apiKeyMasked":api_key_masked.clone(),"keyName":key_name,"apiKeyKey":api_key_masked,"lastUsed":ts})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
                if ts > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            } else {
                let local_key = "local-no-key";
                let target = stats
                    .get_mut("byApiKey")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(local_key.to_string()).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"rawModel":model_str,"provider":provider_display.clone(),"apiKeyMasked":Value::Null,"keyName":"Local (No API Key)","apiKeyKey":"local-no-key","lastUsed":ts})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
                if ts > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }

            // byEndpoint
            let ep = r
                .get("endpoint")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown");
            let ep_key = format!(
                "{ep}|{model_str}|{}",
                if provider_str.is_empty() {
                    "unknown"
                } else {
                    provider_str
                }
            );
            {
                let target = stats
                    .get_mut("byEndpoint")
                    .and_then(Value::as_object_mut)
                    .unwrap();
                let entry = target.entry(ep_key).or_insert_with(|| {
                    json!({"requests":0,"promptTokens":0,"completionTokens":0,"cachedTokens":0,"cost":0,"endpoint":ep,"rawModel":model_str,"provider":provider_display,"lastUsed":ts})
                });
                let obj = entry.as_object_mut().unwrap();
                inc_i64(obj, "requests", 1);
                inc_i64(obj, "promptTokens", pt);
                inc_i64(obj, "completionTokens", ct);
                inc_i64(obj, "cachedTokens", cached);
                inc_f64(obj, "cost", entry_cost);
                if ts > obj.get("lastUsed").and_then(Value::as_str).unwrap_or("") {
                    obj.insert("lastUsed".into(), json!(ts));
                }
            }
        }
    }

    // totalRequests = sum of byProvider.*.requests
    let total: i64 = stats
        .get("byProvider")
        .and_then(Value::as_object)
        .map(|m| {
            m.values()
                .map(|v| v.get("requests").and_then(Value::as_i64).unwrap_or(0))
                .sum()
        })
        .unwrap_or(0);
    stats.insert("totalRequests".into(), json!(total));

    Ok(stats)
}

// ── getChartData ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ChartBucket {
    pub label: String,
    pub tokens: i64,
    pub cost: f64,
    pub requests: i64,
}

/// `getChartData(period)`.
pub fn get_chart_data(db: &Database, period: &str, now_ms: u64) -> Result<Vec<ChartBucket>> {
    use chrono::{Datelike, Duration, TimeZone};

    if period == "today" {
        let bucket_count = 24usize;
        let bucket_ms = 3_600_000i64;
        let today_local = Local::now().date_naive();
        let start_local = today_local.and_hms_opt(0, 0, 0).unwrap();
        let start_time_ms = Local
            .from_local_datetime(&start_local)
            .unwrap()
            .timestamp_millis();
        let end_time_ms = start_time_ms + bucket_count as i64 * bucket_ms;

        let mut buckets: Vec<ChartBucket> = (0..bucket_count)
            .map(|i| ChartBucket {
                label: locale_time_str(start_time_ms + i as i64 * bucket_ms),
                tokens: 0,
                cost: 0.0,
                requests: 0,
            })
            .collect();

        let rows = db.all(
            "SELECT timestamp, promptTokens, completionTokens, cost FROM usageHistory \
             WHERE timestamp >= ?",
            &[json!(
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start_time_ms)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string()
            )],
        )?;

        for r in &rows {
            let ts_str = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
            if let Some(t) = parse_ts_ms(ts_str) {
                if t < start_time_ms || t >= end_time_ms {
                    continue;
                }
                let idx = ((t - start_time_ms) / bucket_ms) as usize;
                if idx < bucket_count {
                    buckets[idx].tokens +=
                        r.get("promptTokens").and_then(Value::as_i64).unwrap_or(0)
                            + r.get("completionTokens")
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                    buckets[idx].cost += r.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
                    buckets[idx].requests += 1;
                }
            }
        }
        return Ok(buckets);
    }

    if period == "24h" {
        let bucket_count = 24usize;
        let bucket_ms = 3_600_000i64;
        let start_time_ms = now_ms as i64 - bucket_count as i64 * bucket_ms;

        let mut buckets: Vec<ChartBucket> = (0..bucket_count)
            .map(|i| ChartBucket {
                label: locale_time_str(start_time_ms + i as i64 * bucket_ms),
                tokens: 0,
                cost: 0.0,
                requests: 0,
            })
            .collect();

        let rows = db.all(
            "SELECT timestamp, promptTokens, completionTokens, cost FROM usageHistory \
             WHERE timestamp >= ?",
            &[json!(
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(start_time_ms)
                    .unwrap()
                    .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                    .to_string()
            )],
        )?;

        for r in &rows {
            let ts_str = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
            if let Some(t) = parse_ts_ms(ts_str) {
                if t < start_time_ms || t > now_ms as i64 {
                    continue;
                }
                let idx = (((t - start_time_ms) / bucket_ms) as usize).min(bucket_count - 1);
                buckets[idx].tokens += r.get("promptTokens").and_then(Value::as_i64).unwrap_or(0)
                    + r.get("completionTokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                buckets[idx].cost += r.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
                buckets[idx].requests += 1;
            }
        }
        return Ok(buckets);
    }

    // date-bucketed periods
    let label_fn = |d: chrono::NaiveDate| locale_date_str(&d);

    if period == "all" {
        let day_rows = load_days_in_range(db, None)?;
        if day_rows.is_empty() {
            return Ok(vec![]);
        }
        let mut day_map: HashMap<String, Map<String, Value>> = HashMap::new();
        for r in &day_rows {
            let dk = r
                .get("dateKey")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let txt = r.get("data").and_then(Value::as_str);
            let data = db_core::parse_json_or(txt, json!({}))
                .as_object()
                .cloned()
                .unwrap_or_default();
            day_map.insert(dk, data);
        }

        let earliest_str = day_rows[0]
            .get("dateKey")
            .and_then(Value::as_str)
            .unwrap_or("");
        let earliest = chrono::NaiveDate::parse_from_str(earliest_str, "%Y-%m-%d")
            .unwrap_or_else(|_| Local::now().date_naive());
        let today = Local::now().date_naive();
        let diff_days = ((today - earliest).num_days() + 1).max(1) as usize;

        let mut buckets = Vec::with_capacity(diff_days);
        for i in 0..diff_days {
            let d = earliest + Duration::days(i as i64);
            let date_key = format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day());
            let day_data = day_map.get(&date_key);
            buckets.push(ChartBucket {
                label: label_fn(d),
                tokens: day_data
                    .map(|dd| {
                        dd.get("promptTokens").and_then(Value::as_i64).unwrap_or(0)
                            + dd.get("completionTokens")
                                .and_then(Value::as_i64)
                                .unwrap_or(0)
                    })
                    .unwrap_or(0),
                cost: day_data
                    .and_then(|dd| dd.get("cost").and_then(Value::as_f64))
                    .unwrap_or(0.0),
                requests: day_data
                    .and_then(|dd| dd.get("requests").and_then(Value::as_i64))
                    .unwrap_or(0),
            });
        }
        return Ok(buckets);
    }

    let bucket_count: usize = match period {
        "7d" => 7,
        "30d" => 30,
        _ => 60, // "60d"
    };
    let today = Local::now().date_naive();
    let day_rows = load_days_in_range(db, Some(bucket_count as u32))?;
    let mut day_map: HashMap<String, Map<String, Value>> = HashMap::new();
    for r in &day_rows {
        let dk = r
            .get("dateKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let txt = r.get("data").and_then(Value::as_str);
        let data = db_core::parse_json_or(txt, json!({}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        day_map.insert(dk, data);
    }

    let mut buckets = Vec::with_capacity(bucket_count);
    for i in 0..bucket_count {
        let d = today - Duration::days((bucket_count - 1 - i) as i64);
        let date_key = format!("{:04}-{:02}-{:02}", d.year(), d.month(), d.day());
        let day_data = day_map.get(&date_key);
        buckets.push(ChartBucket {
            label: label_fn(d),
            tokens: day_data
                .map(|dd| {
                    dd.get("promptTokens").and_then(Value::as_i64).unwrap_or(0)
                        + dd.get("completionTokens")
                            .and_then(Value::as_i64)
                            .unwrap_or(0)
                })
                .unwrap_or(0),
            cost: day_data
                .and_then(|dd| dd.get("cost").and_then(Value::as_f64))
                .unwrap_or(0.0),
            requests: day_data
                .and_then(|dd| dd.get("requests").and_then(Value::as_i64))
                .unwrap_or(0),
        });
    }
    Ok(buckets)
}

// ── getRecentLogs ─────────────────────────────────────────────────────────────

/// `getRecentLogs(limit)`.
pub fn get_recent_logs(db: &Database, limit: i64) -> Result<Vec<String>> {
    let rows = db.all(
        "SELECT timestamp, provider, model, connectionId, promptTokens, completionTokens, \
         status, tokens FROM usageHistory ORDER BY id DESC LIMIT ?",
        &[json!(limit)],
    )?;

    if rows.is_empty() {
        return Ok(vec![]);
    }

    // Build connection map
    let mut conn_map: HashMap<String, String> = HashMap::new();
    if let Ok(conns) = get_provider_connections(
        db,
        &ConnFilter {
            provider: None,
            is_active: None,
        },
    ) {
        for c in &conns {
            if let Some(id) = c.get("id").and_then(Value::as_str) {
                let name = c
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| c.get("email").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                conn_map.insert(id.to_string(), name);
            }
        }
    }

    Ok(rows
        .iter()
        .map(|r| {
            let ts_str = r.get("timestamp").and_then(Value::as_str).unwrap_or("");
            let ts = parse_ts_ms(ts_str)
                .map(format_log_date)
                .unwrap_or_else(|| ts_str.to_string());
            let p = r
                .get("provider")
                .and_then(Value::as_str)
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "-".to_string());
            let m = r.get("model").and_then(Value::as_str).unwrap_or("-");
            let cid = r.get("connectionId").and_then(Value::as_str).unwrap_or("");
            let account = if cid.is_empty() {
                "-".to_string()
            } else {
                conn_map
                    .get(cid)
                    .cloned()
                    .unwrap_or_else(|| cid[..8.min(cid.len())].to_string())
            };
            let tokens_txt = r.get("tokens").and_then(Value::as_str);
            let tk = db_core::parse_json_or(tokens_txt, json!({}));
            let sent: String = r
                .get("promptTokens")
                .filter(|v| !v.is_null())
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
                .or_else(|| {
                    tk.get("prompt_tokens")
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                })
                .unwrap_or_else(|| "-".to_string());
            let received: String = r
                .get("completionTokens")
                .filter(|v| !v.is_null())
                .and_then(Value::as_i64)
                .map(|n| n.to_string())
                .or_else(|| {
                    tk.get("completion_tokens")
                        .and_then(Value::as_i64)
                        .map(|n| n.to_string())
                })
                .unwrap_or_else(|| "-".to_string());
            let status = r.get("status").and_then(Value::as_str).unwrap_or("-");
            format!("{ts} | {m} | {p} | {account} | {sent} | {received} | {status}")
        })
        .collect())
}

// ── row helpers ───────────────────────────────────────────────────────────────

fn col_str(row: &db_sqlite::Row, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn col_opt_str(row: &db_sqlite::Row, key: &str) -> Option<String> {
    row.get(key)
        .filter(|v| !v.is_null())
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn col_f64(row: &db_sqlite::Row, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn col_v(row: &db_sqlite::Row, key: &str) -> Value {
    row.get(key).cloned().unwrap_or(Value::Null)
}

// ── tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mem_db() -> Database {
        let db = Database::open_in_memory().expect("open in-memory db");
        db_sqlite::migrate::migration_001_initial(&db).expect("migration 001");
        // bootstrap _meta table (migration_001_initial creates it)
        db
    }

    struct HistRow<'a> {
        ts: &'a str,
        provider: &'a str,
        model: &'a str,
        pt: i64,
        ct: i64,
        cost: f64,
        api_key: Option<&'a str>,
        endpoint: Option<&'a str>,
        status: &'a str,
    }

    fn insert_history(db: &Database, h: HistRow<'_>) {
        let tokens = json!({"prompt_tokens": h.pt, "completion_tokens": h.ct});
        let tokens_str = db_core::stringify_json(Some(&tokens));
        db.run(
            "INSERT INTO usageHistory(timestamp, provider, model, connectionId, apiKey, endpoint, \
             promptTokens, completionTokens, cost, status, tokens, meta) VALUES(?,?,?,?,?,?,?,?,?,?,?,?)",
            &[
                json!(h.ts), json!(h.provider), json!(h.model),
                Value::Null, json!(h.api_key), json!(h.endpoint),
                json!(h.pt), json!(h.ct), json!(h.cost), json!(h.status),
                json!(tokens_str), json!("{}"),
            ],
        ).unwrap();
    }

    // ── maskApiKey ──────────────────────────────────────────────────────────

    #[test]
    fn mask_api_key_null_empty() {
        assert_eq!(mask_api_key(None), None);
        assert_eq!(mask_api_key(Some("")), None);
        // `!key` is false for "   " — the trim empties it, `.charAt(0)` is "".
        assert_eq!(mask_api_key(Some("   ")), Some("***".into()));
    }

    #[test]
    fn mask_api_key_short() {
        assert_eq!(mask_api_key(Some("abc")), Some("a***".into()));
        assert_eq!(mask_api_key(Some("abcdefghijkl")), Some("a***".into())); // len 12
    }

    #[test]
    fn mask_api_key_long() {
        // len > 12 → first 8 + *** + last 4
        let key = "sk-ant-api03-XXXXXXXXXXXXXXXXXXXX1234";
        let masked = mask_api_key(Some(key)).unwrap();
        assert!(masked.starts_with("sk-ant-a"));
        assert!(masked.ends_with("1234"));
        assert!(masked.contains("***"));
    }

    // ── saveRequestUsage ────────────────────────────────────────────────────

    #[test]
    fn save_inserts_row_and_daily_and_lifetime() {
        let db = mem_db();
        let mut tracker = UsageTracker::new();
        let mut entry = UsageEntry {
            timestamp: Some("2026-11-27T10:00:00.000Z".into()),
            provider: Some("anthropic".into()),
            model: Some("claude-opus-4".into()),
            connection_id: None,
            api_key: Some("sk-ant-api03-TESTKEY00000000001234".into()),
            endpoint: Some("/v1/chat/completions".into()),
            status: Some("ok".into()),
            tokens: json!({"prompt_tokens": 100, "completion_tokens": 50}),
            cost: Some(0.001),
        };
        let inserted = save_request_usage(&mut tracker, &db, &mut entry, 0).unwrap();
        assert!(inserted);

        // history row
        let rows = db.all("SELECT * FROM usageHistory", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("provider").and_then(Value::as_str),
            Some("anthropic")
        );
        assert_eq!(
            rows[0].get("promptTokens").and_then(Value::as_i64),
            Some(100)
        );
        assert_eq!(
            rows[0].get("completionTokens").and_then(Value::as_i64),
            Some(50)
        );

        // daily aggregate
        let day_rows = db.all("SELECT * FROM usageDaily", &[]).unwrap();
        assert_eq!(day_rows.len(), 1);
        let day_data: serde_json::Value =
            serde_json::from_str(day_rows[0].get("data").and_then(Value::as_str).unwrap()).unwrap();
        assert_eq!(day_data["requests"], json!(1));
        assert_eq!(day_data["promptTokens"], json!(100));
        assert_eq!(day_data["byProvider"]["anthropic"]["requests"], json!(1));

        // lifetime counter
        let meta = db
            .get(
                "SELECT value FROM _meta WHERE key='totalRequestsLifetime'",
                &[],
            )
            .unwrap();
        assert_eq!(
            meta.unwrap().get("value").and_then(Value::as_str),
            Some("1")
        );
    }

    #[test]
    fn save_dedup_skips_identical_row() {
        let db = mem_db();
        let mut tracker = UsageTracker::new();
        let mut entry = UsageEntry {
            timestamp: Some("2026-11-27T10:00:00.000Z".into()),
            provider: Some("anthropic".into()),
            model: Some("claude-opus-4".into()),
            connection_id: None,
            api_key: None,
            endpoint: Some("/v1/chat/completions".into()),
            status: Some("ok".into()),
            tokens: json!({"prompt_tokens": 10, "completion_tokens": 5}),
            cost: Some(0.0),
        };
        save_request_usage(&mut tracker, &db, &mut entry, 0).unwrap();
        // Same entry again
        let mut entry2 = UsageEntry {
            timestamp: Some("2026-11-27T10:00:00.000Z".into()),
            provider: Some("anthropic".into()),
            model: Some("claude-opus-4".into()),
            connection_id: None,
            api_key: None,
            endpoint: Some("/v1/chat/completions".into()),
            status: Some("ok".into()),
            tokens: json!({"prompt_tokens": 10, "completion_tokens": 5}),
            cost: Some(0.0),
        };
        let inserted2 = save_request_usage(&mut tracker, &db, &mut entry2, 0).unwrap();
        assert!(!inserted2);
        let count = db
            .get("SELECT COUNT(*) AS c FROM usageHistory", &[])
            .unwrap()
            .unwrap();
        assert_eq!(count.get("c").and_then(Value::as_i64), Some(1));
    }

    #[test]
    fn save_dedup_backfills_endpoint() {
        let db = mem_db();
        let mut tracker = UsageTracker::new();
        // Insert without endpoint
        let mut entry = UsageEntry {
            timestamp: Some("2026-11-27T10:00:00.000Z".into()),
            provider: Some("openai".into()),
            model: Some("gpt-5".into()),
            connection_id: None,
            api_key: None,
            endpoint: None,
            status: Some("ok".into()),
            tokens: json!({"prompt_tokens": 10, "completion_tokens": 5}),
            cost: Some(0.0),
        };
        save_request_usage(&mut tracker, &db, &mut entry, 0).unwrap();
        // Dedup with endpoint present
        let mut entry2 = UsageEntry {
            timestamp: Some("2026-11-27T10:00:00.000Z".into()),
            provider: Some("openai".into()),
            model: Some("gpt-5".into()),
            connection_id: None,
            api_key: None,
            endpoint: Some("/v1/completions".into()),
            status: Some("ok".into()),
            tokens: json!({"prompt_tokens": 10, "completion_tokens": 5}),
            cost: Some(0.0),
        };
        save_request_usage(&mut tracker, &db, &mut entry2, 0).unwrap();
        let row = db
            .get("SELECT endpoint FROM usageHistory", &[])
            .unwrap()
            .unwrap();
        assert_eq!(
            row.get("endpoint").and_then(Value::as_str),
            Some("/v1/completions")
        );
    }

    // ── getUsageHistory ─────────────────────────────────────────────────────

    #[test]
    fn get_usage_history_filtering_and_masking() {
        let db = mem_db();
        insert_history(
            &db,
            HistRow {
                ts: "2026-11-27T10:00:00.000Z",
                provider: "anthropic",
                model: "opus",
                pt: 100,
                ct: 50,
                cost: 0.01,
                api_key: Some("sk-ant-api03-TESTKEY00001234"),
                endpoint: Some("/v1/chat"),
                status: "ok",
            },
        );
        insert_history(
            &db,
            HistRow {
                ts: "2026-11-27T11:00:00.000Z",
                provider: "openai",
                model: "gpt-5",
                pt: 200,
                ct: 100,
                cost: 0.02,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );

        // Filter by provider
        let rows = get_usage_history(
            &db,
            &HistoryFilter {
                provider: Some("anthropic"),
                model: None,
                start_date: None,
                end_date: None,
            },
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].get("provider").and_then(Value::as_str),
            Some("anthropic")
        );

        // apiKey is masked in output
        let key_masked = rows[0].get("apiKeyMasked").unwrap();
        assert!(
            key_masked
                .as_str()
                .map(|s| s.contains("***"))
                .unwrap_or(false),
            "{key_masked}"
        );

        // No filter returns all
        let all = get_usage_history(
            &db,
            &HistoryFilter {
                provider: None,
                model: None,
                start_date: None,
                end_date: None,
            },
        )
        .unwrap();
        assert_eq!(all.len(), 2);
    }

    // ── getUsageStats ───────────────────────────────────────────────────────

    #[test]
    fn get_usage_stats_all_totals() {
        let db = mem_db();
        insert_history(
            &db,
            HistRow {
                ts: "2026-11-27T10:00:00.000Z",
                provider: "anthropic",
                model: "opus",
                pt: 100,
                ct: 50,
                cost: 0.01,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );
        insert_history(
            &db,
            HistRow {
                ts: "2026-11-27T11:00:00.000Z",
                provider: "anthropic",
                model: "opus",
                pt: 200,
                ct: 100,
                cost: 0.02,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );

        // Persist to usageDaily so "all" path works
        let mut day = Map::new();
        day.insert("requests".into(), json!(2));
        day.insert("promptTokens".into(), json!(300));
        day.insert("completionTokens".into(), json!(150));
        day.insert("cachedTokens".into(), json!(0));
        day.insert("cost".into(), json!(0.03));
        day.insert("byProvider".into(), json!({"anthropic":{"requests":2,"promptTokens":300,"completionTokens":150,"cachedTokens":0,"cost":0.03}}));
        day.insert("byModel".into(), json!({}));
        day.insert("byAccount".into(), json!({}));
        day.insert("byApiKey".into(), json!({}));
        day.insert("byEndpoint".into(), json!({}));
        let day_json = db_core::stringify_json(Some(&Value::Object(day)));
        db.run(
            "INSERT INTO usageDaily(dateKey, data) VALUES(?, ?)",
            &[json!("2026-11-27"), json!(day_json)],
        )
        .unwrap();

        let tracker = UsageTracker::new();
        let stats = get_usage_stats(&tracker, &db, "all", 0).unwrap();
        assert_eq!(stats.get("totalRequests").and_then(Value::as_i64), Some(2));
        assert_eq!(
            stats.get("totalPromptTokens").and_then(Value::as_i64),
            Some(300)
        );
        assert_eq!(stats.get("totalCost").and_then(Value::as_f64), Some(0.03));
        assert!(stats
            .get("last10Minutes")
            .and_then(Value::as_array)
            .map(|a| a.len() == 10)
            .unwrap_or(false));
    }

    #[test]
    fn get_usage_stats_24h_sums_live_rows() {
        let db = mem_db();
        // timestamps within last 24h
        let now = chrono::Utc::now();
        let ts1 = (now - chrono::Duration::hours(1))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        let ts2 = (now - chrono::Duration::hours(2))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ")
            .to_string();
        insert_history(
            &db,
            HistRow {
                ts: &ts1,
                provider: "openai",
                model: "gpt-5",
                pt: 50,
                ct: 25,
                cost: 0.001,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );
        insert_history(
            &db,
            HistRow {
                ts: &ts2,
                provider: "openai",
                model: "gpt-5",
                pt: 100,
                ct: 50,
                cost: 0.002,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );

        let now_ms = now.timestamp_millis() as u64;
        let tracker = UsageTracker::new();
        let stats = get_usage_stats(&tracker, &db, "24h", now_ms).unwrap();
        // Both rows within 24h window
        assert!(
            stats
                .get("totalPromptTokens")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                >= 150
        );
        assert!(stats
            .get("byProvider")
            .and_then(Value::as_object)
            .and_then(|m| m.get("openai"))
            .is_some());
    }

    // ── getChartData ────────────────────────────────────────────────────────

    #[test]
    fn chart_data_today_has_24_buckets() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "today", now_ms).unwrap();
        assert_eq!(buckets.len(), 24);
        // All zero (no data)
        assert!(buckets.iter().all(|b| b.requests == 0));
        // Label format HH:MM
        for b in &buckets {
            assert_eq!(b.label.len(), 5, "label: {}", b.label);
            assert_eq!(&b.label[2..3], ":");
        }
    }

    #[test]
    fn chart_data_24h_has_24_buckets() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "24h", now_ms).unwrap();
        assert_eq!(buckets.len(), 24);
    }

    #[test]
    fn chart_data_7d_has_7_buckets() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "7d", now_ms).unwrap();
        assert_eq!(buckets.len(), 7);
        // Label format "Mon D"
        for b in &buckets {
            let parts: Vec<&str> = b.label.splitn(2, ' ').collect();
            assert_eq!(parts.len(), 2, "label: {}", b.label);
        }
    }

    #[test]
    fn chart_data_30d_has_30_buckets() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "30d", now_ms).unwrap();
        assert_eq!(buckets.len(), 30);
    }

    #[test]
    fn chart_data_60d_has_60_buckets() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "60d", now_ms).unwrap();
        assert_eq!(buckets.len(), 60);
    }

    #[test]
    fn chart_data_all_empty_returns_empty() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let buckets = get_chart_data(&db, "all", now_ms).unwrap();
        assert!(buckets.is_empty());
    }

    #[test]
    fn chart_data_all_counts_sums() {
        let db = mem_db();
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        // Insert a daily summary for today
        use chrono::Datelike;
        let today = Local::now().date_naive();
        let dk = format!(
            "{:04}-{:02}-{:02}",
            today.year(),
            today.month(),
            today.day()
        );
        let day = json!({"requests":3,"promptTokens":300,"completionTokens":150,"cachedTokens":0,"cost":0.03,"byProvider":{},"byModel":{},"byAccount":{},"byApiKey":{},"byEndpoint":{}});
        let day_str = db_core::stringify_json(Some(&day));
        db.run(
            "INSERT INTO usageDaily(dateKey, data) VALUES(?,?)",
            &[json!(dk), json!(day_str)],
        )
        .unwrap();

        let buckets = get_chart_data(&db, "all", now_ms).unwrap();
        assert!(!buckets.is_empty());
        let today_bucket = buckets.last().unwrap();
        assert_eq!(today_bucket.requests, 3);
        assert_eq!(today_bucket.tokens, 450);
    }

    // ── getRecentLogs ───────────────────────────────────────────────────────

    #[test]
    fn recent_logs_format() {
        let db = mem_db();
        insert_history(
            &db,
            HistRow {
                ts: "2026-11-27T10:05:30.000Z",
                provider: "anthropic",
                model: "claude-opus-4",
                pt: 100,
                ct: 50,
                cost: 0.01,
                api_key: None,
                endpoint: None,
                status: "ok",
            },
        );
        let logs = get_recent_logs(&db, 10).unwrap();
        assert_eq!(logs.len(), 1);
        let log = &logs[0];
        // Format: "DD-MM-YYYY HH:MM:SS | model | PROVIDER | account | sent | received | status"
        let parts: Vec<&str> = log.split(" | ").collect();
        assert_eq!(parts.len(), 7, "log: {log}");
        assert!(parts[0].contains("27-11-2026"), "ts: {}", parts[0]);
        assert_eq!(parts[1], "claude-opus-4");
        assert_eq!(parts[2], "ANTHROPIC");
        assert_eq!(parts[4], "100"); // sent
        assert_eq!(parts[5], "50"); // received
        assert_eq!(parts[6], "ok");
    }

    // ── trackPendingRequest ─────────────────────────────────────────────────

    #[test]
    fn track_pending_clamps_at_zero() {
        let mut tracker = UsageTracker::new();
        // Stop on a model that was never started → clamp to 0, don't go negative
        track_pending_request(
            &mut tracker,
            "gpt-5",
            Some("openai"),
            Some("conn1"),
            false,
            false,
            1000,
        );
        assert_eq!(tracker.pending_by_model.get("gpt-5 (openai)"), None);
    }

    #[test]
    fn track_pending_start_stop_lifecycle() {
        let mut tracker = UsageTracker::new();
        let now = 1_000u64;
        // Start
        track_pending_request(
            &mut tracker,
            "opus",
            Some("anthropic"),
            Some("conn1"),
            true,
            false,
            now,
        );
        assert_eq!(tracker.pending_by_model.get("opus (anthropic)"), Some(&1));
        assert!(tracker
            .pending_deadlines
            .contains_key("conn1|opus (anthropic)"));

        // Stop
        track_pending_request(
            &mut tracker,
            "opus",
            Some("anthropic"),
            Some("conn1"),
            false,
            false,
            now + 1000,
        );
        assert_eq!(tracker.pending_by_model.get("opus (anthropic)"), None);
        assert!(!tracker
            .pending_deadlines
            .contains_key("conn1|opus (anthropic)"));
    }

    #[test]
    fn track_pending_error_records_last_error_provider() {
        let mut tracker = UsageTracker::new();
        track_pending_request(
            &mut tracker,
            "opus",
            Some("Anthropic"),
            Some("conn1"),
            false,
            true,
            5000,
        );
        assert_eq!(tracker.last_error_provider, "anthropic"); // lowercased
        assert_eq!(tracker.last_error_ts, 5000);
    }

    #[test]
    fn track_pending_timeout_keys_returns_expired() {
        let mut tracker = UsageTracker::new();
        track_pending_request(
            &mut tracker,
            "opus",
            Some("anthropic"),
            Some("c1"),
            true,
            false,
            1000,
        );
        // Not yet expired
        assert!(tracker
            .pending_timeout_keys(1000 + PENDING_TIMEOUT_MS - 1)
            .is_empty());
        // Expired
        let expired = tracker.pending_timeout_keys(1000 + PENDING_TIMEOUT_MS);
        assert_eq!(expired.len(), 1);
    }

    #[test]
    fn expire_pending_zeroes_counts_and_removes_deadline() {
        let mut tracker = UsageTracker::new();
        track_pending_request(
            &mut tracker,
            "opus",
            Some("anthropic"),
            Some("c1"),
            true,
            false,
            1000,
        );
        let key = "c1|opus (anthropic)".to_string();
        tracker.expire_pending(&key);
        // JS: `pendingRequests.byModel[modelKey] = 0` — the key stays, at 0.
        assert_eq!(tracker.pending_by_model.get("opus (anthropic)"), Some(&0));
        assert_eq!(
            tracker
                .pending_by_account
                .get("c1")
                .and_then(|m| m.get("opus (anthropic)")),
            Some(&0)
        );
        assert!(!tracker.pending_deadlines.contains_key(&key));
    }
}
