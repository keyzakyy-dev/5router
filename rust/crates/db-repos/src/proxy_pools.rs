//! Port of `src/lib/db/repos/proxyPoolsRepo.js`.

use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

/// `rowToPool(row)`.
pub fn row_to_pool(row: Option<&db_sqlite::Row>) -> Option<Value> {
    let row = row?;
    let extra = db_core::parse_json_or(row.get("data").and_then(Value::as_str), json!({}));
    let mut m = extra.as_object().cloned().unwrap_or_default();
    let active = col(row, "isActive");
    m.insert("id".into(), col(row, "id"));
    m.insert(
        "isActive".into(),
        Value::Bool(
            active == Value::Bool(true) || active.as_f64() == Some(1.0) && active.is_number(),
        ),
    );
    m.insert("testStatus".into(), col(row, "testStatus"));
    m.insert("createdAt".into(), col(row, "createdAt"));
    m.insert("updatedAt".into(), col(row, "updatedAt"));
    Some(Value::Object(m))
}

/// `poolToRow(p)`.
fn pool_to_row(pool: &Value) -> Value {
    let mut rest = pool.as_object().cloned().unwrap_or_default();
    let id = rest.shift_remove("id").unwrap_or(Value::Null);
    let is_active = rest.shift_remove("isActive").unwrap_or(Value::Null);
    let test_status = rest.shift_remove("testStatus").unwrap_or(Value::Null);
    let created = rest.shift_remove("createdAt").unwrap_or(Value::Null);
    let updated = rest.shift_remove("updatedAt").unwrap_or(Value::Null);
    json!({
        "id": id,
        // `isActive === false ? 0 : 1` — anything but literal false is 1.
        "isActive": if is_active == Value::Bool(false) { 0 } else { 1 },
        "testStatus": test_status,
        "data": db_core::stringify_json(Some(&Value::Object(rest))),
        "createdAt": created,
        "updatedAt": updated,
    })
}

fn upsert(db: &Database, pool: &Value) -> Result<()> {
    let r = pool_to_row(pool);
    db.run(
        "INSERT INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt)
     VALUES(?, ?, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       isActive=excluded.isActive, testStatus=excluded.testStatus,
       data=excluded.data, updatedAt=excluded.updatedAt",
        &[
            r["id"].clone(),
            r["isActive"].clone(),
            r["testStatus"].clone(),
            r["data"].clone(),
            r["createdAt"].clone(),
            r["updatedAt"].clone(),
        ],
    )?;
    Ok(())
}

/// The `isActive`/`testStatus` filters of `getProxyPools(filter)`.
#[derive(Default)]
pub struct PoolFilter<'a> {
    pub is_active: Option<bool>,
    pub test_status: Option<&'a str>,
}

/// `getProxyPools(filter)` — SQL order is undefined; the result is re-sorted by
/// `updatedAt DESC` with `new Date(x || 0)`, and `NaN` dates compare equal.
pub fn get_proxy_pools(db: &Database, filter: &PoolFilter<'_>) -> Result<Vec<Value>> {
    let mut where_clauses: Vec<&str> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(active) = filter.is_active {
        where_clauses.push("isActive = ?");
        params.push(Value::from(if active { 1 } else { 0 }));
    }
    if let Some(status) = filter.test_status.filter(|s| !s.is_empty()) {
        where_clauses.push("testStatus = ?");
        params.push(Value::from(status));
    }
    let sql = if where_clauses.is_empty() {
        "SELECT * FROM proxyPools".to_string()
    } else {
        format!(
            "SELECT * FROM proxyPools WHERE {}",
            where_clauses.join(" AND ")
        )
    };
    let rows = db.all(&sql, &params)?;
    let mut list: Vec<Value> = rows.iter().filter_map(|r| row_to_pool(Some(r))).collect();
    // `(a, b) => new Date(b.updatedAt || 0) - new Date(a.updatedAt || 0)`
    list.sort_by(|a, b| {
        let ka = date_ms(&or_else(a.get("updatedAt"), json!(0)));
        let kb = date_ms(&or_else(b.get("updatedAt"), json!(0)));
        cmp_numbers(kb, ka)
    });
    Ok(list)
}

/// `getProxyPoolById(id)`.
pub fn get_proxy_pool_by_id(db: &Database, id: &str) -> Result<Option<Value>> {
    let row = db.get("SELECT * FROM proxyPools WHERE id = ?", &[Value::from(id)])?;
    Ok(row_to_pool(row.as_ref()))
}

/// `createProxyPool(data)`.
pub fn create_proxy_pool(db: &Database, data: &Value, now_iso: &str) -> Result<Value> {
    let id = match data.get("id") {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::from(new_id()),
    };
    let is_active = match data.get("isActive") {
        Some(v) => v.clone(),
        None => Value::Bool(true),
    };
    let mut m = Map::new();
    m.insert("id".into(), id);
    // `data.name` / `data.proxyUrl` are `undefined` when absent, so neither the
    // stored `data` nor the serialised object carries the key.
    if let Some(v) = data.get("name").filter(|v| !v.is_null()) {
        m.insert("name".into(), v.clone());
    }
    if let Some(v) = data.get("proxyUrl").filter(|v| !v.is_null()) {
        m.insert("proxyUrl".into(), v.clone());
    }
    m.insert("noProxy".into(), or_else(data.get("noProxy"), json!("")));
    m.insert("type".into(), or_else(data.get("type"), json!("http")));
    m.insert("isActive".into(), is_active);
    m.insert(
        "strictProxy".into(),
        Value::Bool(data.get("strictProxy") == Some(&Value::Bool(true))),
    );
    m.insert(
        "testStatus".into(),
        or_else(data.get("testStatus"), json!("unknown")),
    );
    m.insert(
        "lastTestedAt".into(),
        or_null(&data.get("lastTestedAt").cloned().unwrap_or(Value::Null)),
    );
    m.insert(
        "lastError".into(),
        or_null(&data.get("lastError").cloned().unwrap_or(Value::Null)),
    );
    m.insert("createdAt".into(), Value::from(now_iso));
    m.insert("updatedAt".into(), Value::from(now_iso));
    let pool = Value::Object(m);
    upsert(db, &pool)?;
    Ok(pool)
}

/// `updateProxyPool(id, data)`.
pub fn update_proxy_pool(
    db: &Database,
    id: &str,
    data: &Value,
    now_iso: &str,
) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get("SELECT * FROM proxyPools WHERE id = ?", &[Value::from(id)])?;
        let Some(row) = row else { return Ok(None) };
        let existing = row_to_pool(Some(&row)).expect("row exists");
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        js_spread(&mut merged, data);
        merged.insert("updatedAt".into(), Value::from(now_iso));
        let merged = Value::Object(merged);
        upsert(db, &merged)?;
        Ok(Some(merged))
    })
}

/// `deleteProxyPool(id)`.
pub fn delete_proxy_pool(db: &Database, id: &str) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get("SELECT * FROM proxyPools WHERE id = ?", &[Value::from(id)])?;
        let Some(row) = row else { return Ok(None) };
        let removed = row_to_pool(Some(&row));
        db.run("DELETE FROM proxyPools WHERE id = ?", &[Value::from(id)])?;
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
    const T3: &str = "2026-03-01T00:00:00.000Z";

    #[test]
    fn create_applies_source_defaults() {
        let db = mem_db();
        let p = create_proxy_pool(&db, &json!({"name": "p1", "proxyUrl": "http://p"}), T1).unwrap();
        assert_eq!(p["noProxy"], json!(""));
        assert_eq!(p["type"], json!("http"));
        assert_eq!(p["isActive"], json!(true));
        assert_eq!(p["strictProxy"], json!(false));
        assert_eq!(p["testStatus"], json!("unknown"));
        assert_eq!(p["lastTestedAt"], json!(null));
        assert_eq!(p["lastError"], json!(null));
        assert_eq!(
            key_order(&p),
            [
                "id",
                "name",
                "proxyUrl",
                "noProxy",
                "type",
                "isActive",
                "strictProxy",
                "testStatus",
                "lastTestedAt",
                "lastError",
                "createdAt",
                "updatedAt"
            ]
        );
    }

    #[test]
    fn strict_proxy_requires_literal_true() {
        let db = mem_db();
        let p = create_proxy_pool(&db, &json!({"strictProxy": 1}), T1).unwrap();
        assert_eq!(p["strictProxy"], json!(false));
        let p = create_proxy_pool(&db, &json!({"strictProxy": true}), T1).unwrap();
        assert_eq!(p["strictProxy"], json!(true));
    }

    #[test]
    fn list_sorts_by_updated_at_desc_and_filters() {
        let db = mem_db();
        create_proxy_pool(&db, &json!({"id": "a", "name": "a"}), T1).unwrap();
        create_proxy_pool(&db, &json!({"id": "b", "name": "b"}), T2).unwrap();
        create_proxy_pool(&db, &json!({"id": "c", "name": "c", "isActive": false}), T3).unwrap();

        let all = get_proxy_pools(&db, &PoolFilter::default()).unwrap();
        let ids: Vec<&str> = all.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["c", "b", "a"]);

        let active = get_proxy_pools(
            &db,
            &PoolFilter {
                is_active: Some(true),
                test_status: None,
            },
        )
        .unwrap();
        let ids: Vec<&str> = active.iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["b", "a"]);

        let inactive = get_proxy_pools(
            &db,
            &PoolFilter {
                is_active: Some(false),
                test_status: None,
            },
        )
        .unwrap();
        assert_eq!(inactive.len(), 1);
        assert_eq!(inactive[0]["isActive"], json!(false));

        let by_status = get_proxy_pools(
            &db,
            &PoolFilter {
                is_active: None,
                test_status: Some("unknown"),
            },
        )
        .unwrap();
        assert_eq!(by_status.len(), 3);
        let none = get_proxy_pools(
            &db,
            &PoolFilter {
                is_active: None,
                test_status: Some(""),
            },
        )
        .unwrap();
        assert_eq!(none.len(), 3); // empty testStatus filter is falsy → ignored
    }

    #[test]
    fn update_resorts_and_persists() {
        let db = mem_db();
        create_proxy_pool(&db, &json!({"id": "a", "name": "a"}), T1).unwrap();
        create_proxy_pool(&db, &json!({"id": "b", "name": "b"}), T2).unwrap();
        update_proxy_pool(
            &db,
            "a",
            &json!({"testStatus": "ok", "isActive": false}),
            T3,
        )
        .unwrap();
        let all = get_proxy_pools(&db, &PoolFilter::default()).unwrap();
        assert_eq!(all[0]["id"], json!("a"));
        assert_eq!(all[0]["testStatus"], json!("ok"));
        assert_eq!(all[0]["isActive"], json!(false));
        let row = db
            .get("SELECT * FROM proxyPools WHERE id = 'a'", &[])
            .unwrap()
            .unwrap();
        assert_eq!(row["isActive"], json!(0));
        assert_eq!(row["testStatus"], json!("ok"));
    }

    #[test]
    fn update_missing_is_none() {
        let db = mem_db();
        assert!(update_proxy_pool(&db, "x", &json!({}), T2)
            .unwrap()
            .is_none());
    }

    #[test]
    fn delete_returns_removed_pool() {
        let db = mem_db();
        create_proxy_pool(&db, &json!({"id": "a", "name": "a"}), T1).unwrap();
        let removed = delete_proxy_pool(&db, "a").unwrap().unwrap();
        assert_eq!(removed["name"], json!("a"));
        assert!(get_proxy_pool_by_id(&db, "a").unwrap().is_none());
        assert!(delete_proxy_pool(&db, "a").unwrap().is_none());
    }

    #[test]
    fn data_column_carries_only_the_extras() {
        let db = mem_db();
        create_proxy_pool(
            &db,
            &json!({"id": "a", "name": "a", "proxyUrl": "http://p"}),
            T1,
        )
        .unwrap();
        let row = db.get("SELECT data FROM proxyPools", &[]).unwrap().unwrap();
        let data: Value = serde_json::from_str(row["data"].as_str().unwrap()).unwrap();
        // The source's literal always writes these (with defaults), so they live
        // in `data`; only `name`/`proxyUrl` are `undefined`-when-absent.
        assert_eq!(
            data,
            json!({"name": "a", "proxyUrl": "http://p", "noProxy": "", "type": "http",
                   "strictProxy": false, "lastTestedAt": null, "lastError": null})
        );
    }
}
