//! Port of `src/lib/db/repos/combosRepo.js`.

use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

/// `rowToCombo(row)`.
pub fn row_to_combo(row: Option<&db_sqlite::Row>) -> Option<Value> {
    let row = row?;
    let mut m = Map::new();
    m.insert("id".into(), col(row, "id"));
    m.insert("name".into(), col(row, "name"));
    m.insert("kind".into(), col(row, "kind"));
    m.insert(
        "models".into(),
        db_core::parse_json_or(row.get("models").and_then(Value::as_str), json!([])),
    );
    m.insert("createdAt".into(), col(row, "createdAt"));
    m.insert("updatedAt".into(), col(row, "updatedAt"));
    Some(Value::Object(m))
}

/// `getCombos()`.
pub fn get_combos(db: &Database) -> Result<Vec<Value>> {
    let rows = db.all("SELECT * FROM combos ORDER BY createdAt ASC", &[])?;
    Ok(rows.iter().filter_map(|r| row_to_combo(Some(r))).collect())
}

/// `getComboById(id)`.
pub fn get_combo_by_id(db: &Database, id: &str) -> Result<Option<Value>> {
    let row = db.get("SELECT * FROM combos WHERE id = ?", &[Value::from(id)])?;
    Ok(row_to_combo(row.as_ref()))
}

/// `getComboByName(name)`.
pub fn get_combo_by_name(db: &Database, name: &str) -> Result<Option<Value>> {
    let row = db.get("SELECT * FROM combos WHERE name = ?", &[Value::from(name)])?;
    Ok(row_to_combo(row.as_ref()))
}

/// `createCombo(data)` — `kind` defaults to `null`, `models` to `[]`.
pub fn create_combo(db: &Database, data: &Value, now_iso: &str) -> Result<Value> {
    let field = |k: &str| data.get(k).cloned().unwrap_or(Value::Null);
    let name = field("name");
    let kind = or_null(&field("kind"));
    let models = or_else(data.get("models"), json!([]));

    let mut m = Map::new();
    m.insert("id".into(), Value::from(new_id()));
    m.insert("name".into(), name);
    m.insert("kind".into(), kind);
    m.insert("models".into(), models);
    m.insert("createdAt".into(), Value::from(now_iso));
    m.insert("updatedAt".into(), Value::from(now_iso));
    let combo = Value::Object(m);

    db.run(
        "INSERT INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
        &[
            combo["id"].clone(),
            combo["name"].clone(),
            combo["kind"].clone(),
            Value::String(db_core::stringify_json(combo.get("models"))),
            combo["createdAt"].clone(),
            combo["updatedAt"].clone(),
        ],
    )?;
    Ok(combo)
}

/// `updateCombo(id, data)`.
///
/// The source's `result` is the merged object (not a re-read), and it is only
/// set inside the transaction when the row exists.
pub fn update_combo(db: &Database, id: &str, data: &Value, now_iso: &str) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get("SELECT * FROM combos WHERE id = ?", &[Value::from(id)])?;
        let Some(row) = row else { return Ok(None) };
        let existing = row_to_combo(Some(&row)).expect("row exists");
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        js_spread(&mut merged, data);
        merged.insert("updatedAt".into(), Value::from(now_iso));
        let merged = Value::Object(merged);

        let models = merged.get("models").cloned().unwrap_or(Value::Null);
        // `JSON.stringify(merged.models || [])` — a falsy models value writes `[]`.
        let models_text = if js_truthy(&models) {
            db_core::stringify_json(Some(&models))
        } else {
            db_core::stringify_json(Some(&json!([])))
        };

        db.run(
            "UPDATE combos SET name = ?, kind = ?, models = ?, updatedAt = ? WHERE id = ?",
            &[
                merged.get("name").cloned().unwrap_or(Value::Null),
                merged.get("kind").cloned().unwrap_or(Value::Null),
                Value::String(models_text),
                merged["updatedAt"].clone(),
                Value::from(id),
            ],
        )?;
        Ok(Some(merged))
    })
}

/// `deleteCombo(id)`.
pub fn delete_combo(db: &Database, id: &str) -> Result<bool> {
    let n = db.run("DELETE FROM combos WHERE id = ?", &[Value::from(id)])?;
    Ok(n > 0)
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
    fn create_defaults_kind_and_models() {
        let db = mem_db();
        let c = create_combo(&db, &json!({"name": "a"}), T1).unwrap();
        assert_eq!(c["kind"], json!(null));
        assert_eq!(c["models"], json!([]));
        assert_eq!(c["createdAt"], json!(T1));
        assert_eq!(c["updatedAt"], json!(T1));
        assert_eq!(
            key_order(&c),
            ["id", "name", "kind", "models", "createdAt", "updatedAt"]
        );
    }

    #[test]
    fn create_stores_models_as_json_text() {
        let db = mem_db();
        let c = create_combo(
            &db,
            &json!({"name": "a", "kind": "fallback", "models": ["x/y", "z/w"]}),
            T1,
        )
        .unwrap();
        let row = db.get("SELECT * FROM combos", &[]).unwrap().unwrap();
        assert_eq!(row["models"], json!("[\"x/y\",\"z/w\"]"));
        assert_eq!(row["kind"], json!("fallback"));
        assert_eq!(row_to_combo(Some(&row)).unwrap(), c);
    }

    #[test]
    fn get_by_id_and_name() {
        let db = mem_db();
        let c = create_combo(&db, &json!({"name": "n1"}), T1).unwrap();
        let id = c["id"].as_str().unwrap();
        assert_eq!(get_combo_by_id(&db, id).unwrap().unwrap(), c);
        assert_eq!(get_combo_by_name(&db, "n1").unwrap().unwrap(), c);
        assert!(get_combo_by_id(&db, "nope").unwrap().is_none());
        assert!(get_combo_by_name(&db, "nope").unwrap().is_none());
    }

    #[test]
    fn list_orders_by_created_at_asc() {
        let db = mem_db();
        let a = create_combo(&db, &json!({"name": "a"}), T2).unwrap();
        let b = create_combo(&db, &json!({"name": "b"}), T1).unwrap();
        let all = get_combos(&db).unwrap();
        assert_eq!(all[0]["id"], b["id"]);
        assert_eq!(all[1]["id"], a["id"]);
    }

    #[test]
    fn update_merges_and_bumps_updated_at() {
        let db = mem_db();
        let c = create_combo(&db, &json!({"name": "a", "models": ["m1"]}), T1).unwrap();
        let id = c["id"].as_str().unwrap().to_string();
        let updated = update_combo(&db, &id, &json!({"name": "b"}), T2)
            .unwrap()
            .unwrap();
        assert_eq!(updated["name"], json!("b"));
        assert_eq!(updated["models"], json!(["m1"]));
        assert_eq!(updated["updatedAt"], json!(T2));
        assert_eq!(updated["createdAt"], json!(T1));
        assert_eq!(get_combo_by_id(&db, &id).unwrap().unwrap(), updated);
    }

    #[test]
    fn update_with_falsy_models_writes_empty_array() {
        let db = mem_db();
        let c = create_combo(&db, &json!({"name": "a", "models": ["m1"]}), T1).unwrap();
        let id = c["id"].as_str().unwrap();
        let updated = update_combo(&db, id, &json!({"models": null}), T2)
            .unwrap()
            .unwrap();
        let row = db.get("SELECT * FROM combos", &[]).unwrap().unwrap();
        assert_eq!(row["models"], json!("[]"));
        assert_eq!(updated["models"], json!(null));
    }

    #[test]
    fn update_missing_is_none() {
        let db = mem_db();
        assert!(update_combo(&db, "nope", &json!({}), T2).unwrap().is_none());
    }

    #[test]
    fn delete_reports_row_count() {
        let db = mem_db();
        let c = create_combo(&db, &json!({"name": "a"}), T1).unwrap();
        let id = c["id"].as_str().unwrap();
        assert!(delete_combo(&db, id).unwrap());
        assert!(!delete_combo(&db, id).unwrap());
    }
}
