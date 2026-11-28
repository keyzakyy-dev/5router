//! Port of `src/lib/db/repos/*` (ADR-113).
//!
//! One module per source file. The repositories are thin SQL over the
//! [`db_sqlite::Database`] adapter: keep the SQL text, the column lists, the
//! `ORDER BY` and the JS coercions byte-identical, because the `sqlite3 .dump`
//! comparison and the route bodies read these shapes directly.
//!
//! # Return shapes
//!
//! Every function that returned a JS object returns [`serde_json::Value`] built
//! with [`js_spread`], not a Rust struct. The source builds rows as
//! `{ ...extra, id, provider, ... }`, and the column order of those keys is part
//! of the contract (`.dump` diffs, golden responses). `serde_json`'s
//! `preserve_order` keeps insertion order, and re-inserting an existing key keeps
//! its position — the same rule JS object spread uses for an overwrite.
//!
//! # Async → sync
//!
//! The JS functions are `async` only because `getAdapter()` is. Every function
//! here takes `&Database` and is plain sync.
//!
//! # Clocks and randomness
//!
//! `new Date().toISOString()` became an injected `now_iso: &str` where the value
//! ends up in a row; [`now_iso`] is the production convenience wrapper. Row ids
//! use `uuid` v4 exactly as the source's `uuidv4()`.

use serde_json::{Map, Value};

pub mod alias;
pub mod api_keys;
pub mod combos;
pub mod connections;
pub mod disabled_models;
pub mod export_import;
pub mod kv;
pub mod nodes;
pub mod pricing;
pub mod proxy_pools;
pub mod request_details;
pub mod settings;

/// `new Date().toISOString()` — UTC, millisecond precision, `Z` suffix.
pub fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A fresh `uuidv4()` string.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// `Boolean(value)` / `if (x)` truthiness.
pub fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `x || null`.
pub fn or_null(v: &Value) -> Value {
    if js_truthy(v) {
        v.clone()
    } else {
        Value::Null
    }
}

/// `x || fallback` where the fallback is a JSON literal.
pub fn or_else(v: Option<&Value>, fallback: Value) -> Value {
    match v {
        Some(v) if js_truthy(v) => v.clone(),
        _ => fallback,
    }
}

/// `Number(x)` over the values a JSON column can hold (ECMAScript `ToNumber`).
pub fn js_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => str_to_number(s),
        // `Array.prototype.toString` joins with "," — `[]` -> "" -> 0.
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [only] => str_to_number(&js_string(only)),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

fn str_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace());
    if t.is_empty() {
        return 0.0;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `{ ...target, ...src }` — mutates `target` in place, keeping each existing
/// key's original position (JS spread overwrite) and appending new keys.
pub fn js_spread(target: &mut Map<String, Value>, src: &Value) {
    match src {
        Value::Object(map) => {
            for (k, v) in map {
                target.insert(k.clone(), v.clone());
            }
        }
        Value::Array(items) => {
            for (i, v) in items.iter().enumerate() {
                target.insert(i.to_string(), v.clone());
            }
        }
        // `{..."ab" }` spreads by UTF-16 code unit; Rust has no lone surrogates,
        // so chars are the faithful stand-in (documented deviation).
        Value::String(s) => {
            for (i, c) in s.chars().enumerate() {
                target.insert(i.to_string(), Value::String(c.to_string()));
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// `new Date(v)` in milliseconds; `NaN` when the value is not a date.
///
/// Strings are parsed as RFC 3339 (the shape the repos store); every other
/// type goes through `ToNumber`, matching `new Date(0)` / `new Date(null)`.
pub fn date_ms(v: &Value) -> f64 {
    match v {
        Value::String(s) => s
            .parse::<chrono::DateTime<chrono::FixedOffset>>()
            .map(|d| d.timestamp_millis() as f64)
            .unwrap_or(f64::NAN),
        other => js_number(other),
    }
}

/// `a - b` for a sort comparator: `NaN` compares equal, as ES2019 mandates.
pub fn cmp_numbers(a: f64, b: f64) -> std::cmp::Ordering {
    a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal)
}

/// `x === y` for the JSON values the repos compare (strings, numbers, null).
/// Numbers compare by value (JS `1 === 1.0`).
pub fn js_same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        },
        _ => a == b,
    }
}

/// A JS number as JSON: whole values stay integers (`1`, not `1.0`), which is
/// what `JSON.stringify(1)` prints and what `.dump` comparisons expect.
pub fn json_number_js(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        Value::from(v as i64)
    } else {
        serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// Read a column as an owned [`Value`]; a missing column is `NULL`.
pub fn col(row: &db_sqlite::Row, name: &str) -> Value {
    row.get(name).cloned().unwrap_or(Value::Null)
}

/// `parseInt(raw, 10)` — trimmed, optional sign, leading digits.
pub fn parse_int(raw: &str, fallback: i64) -> i64 {
    let s = raw.trim_start_matches(|c: char| c.is_whitespace());
    let bytes = s.as_bytes();
    let mut i = 0;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == start {
        return fallback;
    }
    s[..i].parse::<i64>().unwrap_or(fallback)
}

/// The key order of a returned object — what the `.dump`/golden comparisons see.
#[cfg(test)]
pub(crate) fn key_order(v: &Value) -> Vec<String> {
    v.as_object().expect("object").keys().cloned().collect()
}

#[cfg(test)]
pub(crate) mod test_support {
    /// In-memory DB with the full schema, for the repository tests.
    pub fn mem_db() -> db_sqlite::Database {
        let db = db_sqlite::Database::open_in_memory().expect("open in-memory db");
        db_sqlite::migrate::migration_001_initial(&db).expect("migration 001");
        db
    }
}
