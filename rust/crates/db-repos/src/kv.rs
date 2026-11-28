//! The `kv` table helpers — port of `makeKv(scope)` from
//! `src/lib/db/helpers/kvStore.js`.
//!
//! Shared by `alias`, `disabled_models` and `pricing`. `set_many` has no caller
//! in the source repos ported here, so it is not ported.

use db_core::{parse_json, stringify_json};
use db_sqlite::{Database, Result};
use serde_json::{Map, Value};

/// `kv.get(key)`.
pub(crate) fn get(db: &Database, scope: &str, key: &str) -> Result<Option<Value>> {
    let row = db.get(
        "SELECT value FROM kv WHERE scope = ? AND key = ?",
        &[Value::from(scope), Value::from(key)],
    )?;
    Ok(row.and_then(|r| parse_json(r.get("value").and_then(Value::as_str), None)))
}

/// `kv.getAll()` — `{ key: value }`; a `null` parse result is kept as `null`,
/// exactly as the source's loop assigns it.
pub(crate) fn get_all(db: &Database, scope: &str) -> Result<Map<String, Value>> {
    let rows = db.all(
        "SELECT key, value FROM kv WHERE scope = ?",
        &[Value::from(scope)],
    )?;
    let mut out = Map::new();
    for r in rows {
        let Some(Value::String(key)) = r.get("key").cloned() else {
            continue;
        };
        let parsed =
            parse_json(r.get("value").and_then(Value::as_str), None).unwrap_or(Value::Null);
        out.insert(key, parsed);
    }
    Ok(out)
}

/// `kv.set(key, value)`.
pub(crate) fn set(db: &Database, scope: &str, key: &str, value: &Value) -> Result<()> {
    db.run(
        "INSERT INTO kv(scope, key, value) VALUES(?, ?, ?) ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
        &[
            Value::from(scope),
            Value::from(key),
            Value::String(stringify_json(Some(value))),
        ],
    )?;
    Ok(())
}

/// `kv.remove(key)`.
pub(crate) fn remove(db: &Database, scope: &str, key: &str) -> Result<()> {
    db.run(
        "DELETE FROM kv WHERE scope = ? AND key = ?",
        &[Value::from(scope), Value::from(key)],
    )?;
    Ok(())
}

/// `kv.clear()`.
pub(crate) fn clear(db: &Database, scope: &str) -> Result<()> {
    db.run("DELETE FROM kv WHERE scope = ?", &[Value::from(scope)])?;
    Ok(())
}
