//! Port of `src/lib/db/repos/disabledModelsRepo.js`.
//!
//! One kv row per provider alias (`scope = 'disabledModels'`), value is a JSON
//! array of model ids. Both writers are atomic read-merge-write transactions.

use crate::kv;
use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

const SCOPE: &str = "disabledModels";

/// The stored list for an alias — `(parseJson(value, []) || [])`.
///
/// A missing row, an unparsable value and a stored `null` all read as `[]`.
fn read_list(db: &Database, provider_alias: &str) -> Result<Vec<Value>> {
    Ok(match kv::get(db, SCOPE, provider_alias)? {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    })
}

/// `getDisabledModels()` — `{ [alias]: string[] }`.
pub fn get_disabled_models(db: &Database) -> Result<Value> {
    let rows = db.all(
        "SELECT key, value FROM kv WHERE scope = ?",
        &[Value::from(SCOPE)],
    )?;
    let mut out = Map::new();
    for r in rows {
        let Some(Value::String(key)) = r.get("key").cloned() else {
            continue;
        };
        let parsed = db_core::parse_json_or(r.get("value").and_then(Value::as_str), json!([]));
        out.insert(key, parsed);
    }
    Ok(Value::Object(out))
}

/// `getDisabledByProvider(providerAlias)`.
pub fn get_disabled_by_provider(db: &Database, provider_alias: &str) -> Result<Vec<Value>> {
    read_list(db, provider_alias)
}

/// `disableModels(providerAlias, ids)`.
///
/// `[...new Set([...current, ...ids])]` — Set identity, so a number and its
/// string form stay distinct; no provider alias or no array is a no-op.
pub fn disable_models(db: &Database, provider_alias: &str, ids: Option<&[Value]>) -> Result<()> {
    if provider_alias.is_empty() {
        return Ok(());
    }
    let Some(ids) = ids else { return Ok(()) };
    db.transaction(|db| {
        let current = read_list(db, provider_alias)?;
        let mut merged: Vec<Value> = Vec::with_capacity(current.len() + ids.len());
        for v in current.iter().chain(ids.iter()) {
            if !merged.iter().any(|x| js_same_value_zero(x, v)) {
                merged.push(v.clone());
            }
        }
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES(?, ?, ?) ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
            &[
                Value::from(SCOPE),
                Value::from(provider_alias),
                Value::String(db_core::stringify_json(Some(&Value::Array(merged)))),
            ],
        )?;
        Ok(())
    })
}

/// `enableModels(providerAlias, ids)`.
///
/// No ids (or a non-array) drops the whole row; removing every remaining id also
/// drops it, rather than storing an empty array.
pub fn enable_models(db: &Database, provider_alias: &str, ids: Option<&[Value]>) -> Result<()> {
    if provider_alias.is_empty() {
        return Ok(());
    }
    db.transaction(|db| {
        let Some(ids) = ids.filter(|l| !l.is_empty()) else {
            return kv::remove(db, SCOPE, provider_alias);
        };
        let current = read_list(db, provider_alias)?;
        let next: Vec<Value> = current
            .into_iter()
            .filter(|c| !ids.iter().any(|x| js_same_value_zero(x, c)))
            .collect();
        if next.is_empty() {
            kv::remove(db, SCOPE, provider_alias)
        } else {
            db.run(
                "INSERT INTO kv(scope, key, value) VALUES(?, ?, ?) ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
                &[
                    Value::from(SCOPE),
                    Value::from(provider_alias),
                    Value::String(db_core::stringify_json(Some(&Value::Array(next)))),
                ],
            )?;
            Ok(())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mem_db;
    use serde_json::json;

    fn strs(v: &[&str]) -> Vec<Value> {
        v.iter().map(|s| Value::from(*s)).collect()
    }

    #[test]
    fn disable_merges_and_dedupes() {
        let db = mem_db();
        disable_models(&db, "pa", Some(&strs(&["a", "b"]))).unwrap();
        disable_models(&db, "pa", Some(&strs(&["b", "c"]))).unwrap();
        assert_eq!(
            get_disabled_by_provider(&db, "pa").unwrap(),
            strs(&["a", "b", "c"])
        );
    }

    #[test]
    fn disable_is_a_noop_without_alias_or_array() {
        let db = mem_db();
        disable_models(&db, "", Some(&strs(&["a"]))).unwrap();
        disable_models(&db, "pa", None).unwrap();
        assert_eq!(get_disabled_models(&db).unwrap(), json!({}));
    }

    #[test]
    fn enable_removes_ids_and_drops_empty_rows() {
        let db = mem_db();
        disable_models(&db, "pa", Some(&strs(&["a", "b", "c"]))).unwrap();
        enable_models(&db, "pa", Some(&strs(&["b"]))).unwrap();
        assert_eq!(
            get_disabled_by_provider(&db, "pa").unwrap(),
            strs(&["a", "c"])
        );
        enable_models(&db, "pa", Some(&strs(&["a", "c"]))).unwrap();
        assert_eq!(get_disabled_models(&db).unwrap(), json!({}));
    }

    #[test]
    fn enable_with_no_ids_deletes_the_row() {
        let db = mem_db();
        disable_models(&db, "pa", Some(&strs(&["a"]))).unwrap();
        enable_models(&db, "pa", Some(&[])).unwrap();
        assert_eq!(get_disabled_by_provider(&db, "pa").unwrap(), strs(&[]));
        disable_models(&db, "pa", Some(&strs(&["a"]))).unwrap();
        enable_models(&db, "pa", None).unwrap();
        assert_eq!(get_disabled_models(&db).unwrap(), json!({}));
    }

    #[test]
    fn corrupt_value_reads_as_empty_and_get_all_keeps_parse() {
        let db = mem_db();
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES('disabledModels', 'bad', 'not json')",
            &[],
        )
        .unwrap();
        assert_eq!(get_disabled_by_provider(&db, "bad").unwrap(), strs(&[]));
        // getDisabledModels uses parseJson(value, []) without the `|| []` guard,
        // so a literal `null` value comes back as null there.
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES('disabledModels', 'nullish', 'null')",
            &[],
        )
        .unwrap();
        let all = get_disabled_models(&db).unwrap();
        assert_eq!(all["bad"], json!([]));
        assert_eq!(all["nullish"], json!(null));
    }

    #[test]
    fn missing_provider_reads_empty() {
        let db = mem_db();
        assert_eq!(get_disabled_by_provider(&db, "nope").unwrap(), strs(&[]));
    }
}
