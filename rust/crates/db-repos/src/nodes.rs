//! Port of `src/lib/db/repos/nodesRepo.js`.
//!
//! A node row stores every field except the five fixed columns inside `data`;
//! [`row_to_node`] spreads that JSON first, so extra keys keep their order and
//! the fixed columns overwrite them in place — the source's `{ ...extra, id }`.

use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

/// `rowToNode(row)`.
pub fn row_to_node(row: Option<&db_sqlite::Row>) -> Option<Value> {
    let row = row?;
    let extra = db_core::parse_json_or(row.get("data").and_then(Value::as_str), json!({}));
    let mut m = extra.as_object().cloned().unwrap_or_default();
    m.insert("id".into(), col(row, "id"));
    m.insert("type".into(), col(row, "type"));
    m.insert("name".into(), col(row, "name"));
    m.insert("createdAt".into(), col(row, "createdAt"));
    m.insert("updatedAt".into(), col(row, "updatedAt"));
    Some(Value::Object(m))
}

/// `nodeToRow(n)` — pulls out the fixed columns, stringifies the rest.
fn node_to_row(node: &Value) -> Value {
    let mut rest = node.as_object().cloned().unwrap_or_default();
    let id = rest.shift_remove("id").unwrap_or(Value::Null);
    let ty = rest.shift_remove("type").unwrap_or(Value::Null);
    let name = rest.shift_remove("name").unwrap_or(Value::Null);
    let created = rest.shift_remove("createdAt").unwrap_or(Value::Null);
    let updated = rest.shift_remove("updatedAt").unwrap_or(Value::Null);
    json!({
        "id": id,
        "type": ty,
        "name": name,
        "data": db_core::stringify_json(Some(&Value::Object(rest))),
        "createdAt": created,
        "updatedAt": updated,
    })
}

/// `upsert(db, n)`.
fn upsert(db: &Database, node: &Value) -> Result<()> {
    let r = node_to_row(node);
    db.run(
        "INSERT INTO providerNodes(id, type, name, data, createdAt, updatedAt)
     VALUES(?, ?, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       type=excluded.type, name=excluded.name, data=excluded.data, updatedAt=excluded.updatedAt",
        &[
            r["id"].clone(),
            r["type"].clone(),
            r["name"].clone(),
            r["data"].clone(),
            r["createdAt"].clone(),
            r["updatedAt"].clone(),
        ],
    )?;
    Ok(())
}

/// `getProviderNodes(filter)` — `filter.type` is the only condition.
pub fn get_provider_nodes(db: &Database, filter_type: Option<&str>) -> Result<Vec<Value>> {
    let (sql, params) = match filter_type {
        Some(t) if !t.is_empty() => (
            "SELECT * FROM providerNodes WHERE type = ?".to_string(),
            vec![Value::from(t)],
        ),
        _ => ("SELECT * FROM providerNodes".to_string(), Vec::new()),
    };
    let rows = db.all(&sql, &params)?;
    Ok(rows.iter().filter_map(|r| row_to_node(Some(r))).collect())
}

/// `getProviderNodeById(id)`.
pub fn get_provider_node_by_id(db: &Database, id: &str) -> Result<Option<Value>> {
    let row = db.get(
        "SELECT * FROM providerNodes WHERE id = ?",
        &[Value::from(id)],
    )?;
    Ok(row_to_node(row.as_ref()))
}

/// `createProviderNode(data)` — `id` is the caller's when truthy, else a UUID.
///
/// Only `id/type/name/prefix/apiType/baseUrl` are taken; every other field in
/// `data` is dropped, exactly as the source's literal does. A missing field is
/// omitted from both the returned object and `data`.
pub fn create_provider_node(db: &Database, data: &Value, now_iso: &str) -> Result<Value> {
    let id = match data.get("id") {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::from(new_id()),
    };
    let mut m = Map::new();
    m.insert("id".into(), id);
    // An absent field is `undefined` in the source literal: kept out of the
    // object entirely, so `JSON.stringify` never writes it into `data`.
    for key in ["type", "name", "prefix", "apiType", "baseUrl"] {
        if let Some(v) = data.get(key).filter(|v| !v.is_null()) {
            m.insert(key.to_string(), v.clone());
        }
    }
    m.insert("createdAt".into(), Value::from(now_iso));
    m.insert("updatedAt".into(), Value::from(now_iso));
    let node = Value::Object(m);
    upsert(db, &node)?;
    Ok(node)
}

/// `updateProviderNode(id, data)`.
pub fn update_provider_node(
    db: &Database,
    id: &str,
    data: &Value,
    now_iso: &str,
) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get(
            "SELECT * FROM providerNodes WHERE id = ?",
            &[Value::from(id)],
        )?;
        let Some(row) = row else { return Ok(None) };
        let existing = row_to_node(Some(&row)).expect("row exists");
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        js_spread(&mut merged, data);
        merged.insert("updatedAt".into(), Value::from(now_iso));
        let merged = Value::Object(merged);
        upsert(db, &merged)?;
        Ok(Some(merged))
    })
}

/// `deleteProviderNode(id)` — removes the node and its `customModels` kv rows.
///
/// Returns the node as it was before the delete, or `None`.
pub fn delete_provider_node(db: &Database, id: &str) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get(
            "SELECT * FROM providerNodes WHERE id = ?",
            &[Value::from(id)],
        )?;
        let Some(row) = row else { return Ok(None) };
        let removed = row_to_node(Some(&row));
        db.run("DELETE FROM providerNodes WHERE id = ?", &[Value::from(id)])?;
        db.run(
            "DELETE FROM kv WHERE scope = 'customModels' AND key LIKE ?",
            &[Value::from(format!("{id}|%"))],
        )?;
        Ok(removed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_order;
    use crate::test_support::mem_db;
    use serde_json::json;

    const T1: &str = "2026-01-01T00:00:00.000Z";
    const T2: &str = "2026-02-01T00:00:00.000Z";

    #[test]
    fn create_takes_only_the_known_fields() {
        let db = mem_db();
        let n = create_provider_node(
            &db,
            &json!({"id": "custom-1", "type": "openai", "name": "N", "prefix": "p",
                    "apiType": "a", "baseUrl": "http://x", "ignored": true}),
            T1,
        )
        .unwrap();
        assert_eq!(n["id"], json!("custom-1"));
        assert_eq!(n["ignored"], json!(null)); // key absent → null in JSON view
        assert!(!n.as_object().unwrap().contains_key("ignored"));
        assert_eq!(
            key_order(&n),
            [
                "id",
                "type",
                "name",
                "prefix",
                "apiType",
                "baseUrl",
                "createdAt",
                "updatedAt"
            ]
        );
    }

    #[test]
    fn create_generates_uuid_when_id_is_falsy() {
        let db = mem_db();
        let n = create_provider_node(&db, &json!({"id": ""}), T1).unwrap();
        let id = n["id"].as_str().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(id.chars().nth(14), Some('4'));
    }

    #[test]
    fn row_shape_spreads_extra_data_first() {
        let db = mem_db();
        create_provider_node(&db, &json!({"id": "n1", "type": "t", "name": "N"}), T1).unwrap();
        // Write extra data directly to simulate a row from an older version.
        db.run(
            "UPDATE providerNodes SET data = ? WHERE id = 'n1'",
            &[json!("{\"zeta\":1,\"name\":\"overwritten\",\"alpha\":2}")],
        )
        .unwrap();
        let n = get_provider_node_by_id(&db, "n1").unwrap().unwrap();
        // extra keys first, in data order; fixed columns overwrite in place.
        assert_eq!(
            key_order(&n),
            [
                "zeta",
                "name",
                "alpha",
                "id",
                "type",
                "createdAt",
                "updatedAt"
            ]
        );
        assert_eq!(n["name"], json!("N"));
        assert_eq!(n["zeta"], json!(1));
    }

    #[test]
    fn filter_by_type_and_get_all() {
        let db = mem_db();
        create_provider_node(&db, &json!({"type": "a", "name": "1"}), T1).unwrap();
        create_provider_node(&db, &json!({"type": "b", "name": "2"}), T1).unwrap();
        assert_eq!(get_provider_nodes(&db, None).unwrap().len(), 2);
        assert_eq!(get_provider_nodes(&db, Some("")).unwrap().len(), 2);
        let a = get_provider_nodes(&db, Some("a")).unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0]["name"], json!("1"));
    }

    #[test]
    fn update_merges_and_upserts() {
        let db = mem_db();
        create_provider_node(&db, &json!({"id": "n1", "type": "t", "name": "N"}), T1).unwrap();
        let u = update_provider_node(&db, "n1", &json!({"name": "M", "prefix": "pp"}), T2)
            .unwrap()
            .unwrap();
        assert_eq!(u["name"], json!("M"));
        assert_eq!(u["prefix"], json!("pp"));
        assert_eq!(u["createdAt"], json!(T1));
        assert_eq!(u["updatedAt"], json!(T2));
        assert_eq!(get_provider_node_by_id(&db, "n1").unwrap().unwrap(), u);
        // data column holds only the non-fixed fields
        let row = db
            .get("SELECT data FROM providerNodes", &[])
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(row["data"].as_str().unwrap()).unwrap();
        // `apiType`/`baseUrl` were never set, so the source's literal carries them
        // as `undefined` — absent after serialisation — not as `null`.
        assert_eq!(data, json!({"prefix": "pp"}));
        assert!(!u.as_object().unwrap().contains_key("apiType"));
    }

    #[test]
    fn update_missing_is_none() {
        let db = mem_db();
        assert!(update_provider_node(&db, "x", &json!({}), T2)
            .unwrap()
            .is_none());
    }

    #[test]
    fn delete_removes_node_and_its_custom_models() {
        let db = mem_db();
        create_provider_node(&db, &json!({"id": "n1", "name": "N"}), T1).unwrap();
        for key in ["n1|m1|llm", "n1|m2|llm", "n2|m1|llm"] {
            db.run(
                "INSERT INTO kv(scope, key, value) VALUES('customModels', ?, '{}')",
                &[json!(key)],
            )
            .unwrap();
        }
        let removed = delete_provider_node(&db, "n1").unwrap().unwrap();
        assert_eq!(removed["name"], json!("N"));
        assert!(get_provider_node_by_id(&db, "n1").unwrap().is_none());
        let keys: Vec<String> = db
            .all("SELECT key FROM kv WHERE scope = 'customModels'", &[])
            .unwrap()
            .iter()
            .map(|r| r["key"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(keys, ["n2|m1|llm"]);
        assert!(delete_provider_node(&db, "n1").unwrap().is_none());
    }
}
