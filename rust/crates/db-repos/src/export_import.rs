//! Port of `exportDb()` / `importDb(payload)` from `src/lib/db/index.js`
//! (ADR-121).
//!
//! `exportDb` reads every table into one JSON object for a user-requested
//! backup; `importDb` wipes the tables and restores it inside a transaction.
//!
//! # Why the key order is written out by hand
//!
//! The source spreads `parseJson(r.data, {})` first, then the fixed columns. An
//! overwrite keeps the spread key's original position, so a column that also
//! lives in `data` (e.g. `providerSpecificData`) stays where the spread put it.
//! [`js_spread`] reproduces that; the fixed keys are inserted after.
//!
//! # Security: the import is a destructive whole-DB write
//!
//! `importDb` deletes every row before inserting. The route that exposes it
//! (`/api/settings/database`) is behind the guard; this module only performs the
//! write. `access` on an API key goes through `validateKeyAccessInput`, which
//! fails closed — a malformed backup is refused rather than restored as
//! unrestricted. That guard is why a corrupted backup cannot silently widen what a
//! key may call.

use crate::*;
use db_sqlite::{Database, Result};
use key_access_core::{
    key_access_from_columns, key_access_to_columns, validate_key_access_input, KeyAccessValidation,
};
use serde_json::{json, Map, Value};

fn read_rows(db: &Database, sql: &str) -> Result<Vec<db_sqlite::Row>> {
    db.all(sql, &[])
}

fn parsed_data(row: &db_sqlite::Row, fallback: Value) -> Value {
    db_core::parse_json_or(row.get("data").and_then(Value::as_str), fallback)
}

/// `r.isActive === 1` — only the number 1 (JSON `true` is not matched by the
/// source's `=== 1`, but `better-sqlite3` returns an integer, so `1` is the real
/// case; a `true` from a JSON dump is normalised by the import path).
fn is_one_opt(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Number(n)) if n.as_i64() == Some(1))
}

/// `exportDb()`.
pub fn export_db(db: &Database) -> Result<Value> {
    let settings = crate::settings::export_settings(db)?;

    let mut out = Map::new();
    out.insert("settings".into(), settings);

    // providerConnections
    let mut conns = Vec::new();
    for r in read_rows(db, "SELECT * FROM providerConnections")? {
        let mut m = parsed_data(&r, json!({}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        for key in ["id", "provider", "authType", "name", "email", "priority"] {
            m.insert(key.into(), col(&r, key));
        }
        m.insert(
            "isActive".into(),
            Value::Bool(is_one_opt(r.get("isActive"))),
        );
        m.insert("createdAt".into(), col(&r, "createdAt"));
        m.insert("updatedAt".into(), col(&r, "updatedAt"));
        conns.push(Value::Object(m));
    }
    out.insert("providerConnections".into(), Value::Array(conns));

    // providerNodes
    let mut nodes = Vec::new();
    for r in read_rows(db, "SELECT * FROM providerNodes")? {
        let mut m = parsed_data(&r, json!({}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        for key in ["id", "type", "name", "createdAt", "updatedAt"] {
            m.insert(key.into(), col(&r, key));
        }
        nodes.push(Value::Object(m));
    }
    out.insert("providerNodes".into(), Value::Array(nodes));

    // proxyPools
    let mut pools = Vec::new();
    for r in read_rows(db, "SELECT * FROM proxyPools")? {
        let mut m = parsed_data(&r, json!({}))
            .as_object()
            .cloned()
            .unwrap_or_default();
        m.insert("id".into(), col(&r, "id"));
        m.insert(
            "isActive".into(),
            Value::Bool(is_one_opt(r.get("isActive"))),
        );
        m.insert("testStatus".into(), col(&r, "testStatus"));
        m.insert("createdAt".into(), col(&r, "createdAt"));
        m.insert("updatedAt".into(), col(&r, "updatedAt"));
        pools.push(Value::Object(m));
    }
    out.insert("proxyPools".into(), Value::Array(pools));

    // apiKeys
    let mut keys = Vec::new();
    for r in read_rows(db, "SELECT * FROM apiKeys")? {
        let access = key_access_from_columns(&col(&r, "accessRestricted"), &col(&r, "accessAllow"));
        let mut m = Map::new();
        m.insert("id".into(), col(&r, "id"));
        m.insert("key".into(), col(&r, "key"));
        m.insert("name".into(), col(&r, "name"));
        m.insert("machineId".into(), col(&r, "machineId"));
        m.insert(
            "isActive".into(),
            Value::Bool(is_one_opt(r.get("isActive"))),
        );
        m.insert("createdAt".into(), col(&r, "createdAt"));
        m.insert(
            "access".into(),
            json!({ "restricted": access.restricted, "allow": access.allow }),
        );
        keys.push(Value::Object(m));
    }
    out.insert("apiKeys".into(), Value::Array(keys));

    // combos
    let mut combos = Vec::new();
    for r in read_rows(db, "SELECT * FROM combos")? {
        let mut m = Map::new();
        m.insert("id".into(), col(&r, "id"));
        m.insert("name".into(), col(&r, "name"));
        m.insert("kind".into(), col(&r, "kind"));
        m.insert(
            "models".into(),
            db_core::parse_json_or(r.get("models").and_then(Value::as_str), json!([])),
        );
        m.insert("createdAt".into(), col(&r, "createdAt"));
        m.insert("updatedAt".into(), col(&r, "updatedAt"));
        combos.push(Value::Object(m));
    }
    out.insert("combos".into(), Value::Array(combos));

    out.insert("modelAliases".into(), json!({}));
    out.insert("customModels".into(), json!([]));
    out.insert("mitmAlias".into(), json!({}));
    out.insert("pricing".into(), json!({}));

    // kv scopes: modelAliases / customModels (array) / mitmAlias / pricing (objects).
    let mut model_aliases = Map::new();
    let mut custom_models = Vec::new();
    let mut mitm = Map::new();
    let mut pricing = Map::new();
    for r in db.all(
        "SELECT scope, key, value FROM kv WHERE scope IN ('modelAliases','customModels','mitmAlias','pricing')",
        &[],
    )? {
        let key = r.get("key").and_then(Value::as_str).unwrap_or("").to_string();
        let value = db_core::parse_json(r.get("value").and_then(Value::as_str), None).unwrap_or(Value::Null);
        // The source runs four separate queries; the grouping is by `scope`, so
        // it must be in the projection (it is not read by the row converters).
        match r.get("scope").and_then(Value::as_str) {
            Some("modelAliases") => {
                model_aliases.insert(key, value);
            }
            Some("customModels") => custom_models.push(value),
            Some("mitmAlias") => {
                mitm.insert(key, value);
            }
            Some("pricing") => {
                pricing.insert(key, value);
            }
            _ => {}
        }
    }
    out.insert("modelAliases".into(), Value::Object(model_aliases));
    out.insert("customModels".into(), Value::Array(custom_models));
    out.insert("mitmAlias".into(), Value::Object(mitm));
    out.insert("pricing".into(), Value::Object(pricing));

    Ok(Value::Object(out))
}

/// Objects in a payload array, or an empty list when absent / not an array.
fn array_field<'a>(payload: &'a Value, key: &str) -> &'a [Value] {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn obj_field<'a>(payload: &'a Value, key: &str) -> Option<&'a Map<String, Value>> {
    payload.get(key).and_then(Value::as_object)
}

/// Drop the named keys from a copy of an object, returning the rest as JSON text.
fn rest_json(obj: Option<&Value>, drop: &[&str]) -> String {
    let mut m = obj.and_then(Value::as_object).cloned().unwrap_or_default();
    for k in drop {
        m.shift_remove(*k);
    }
    db_core::stringify_json(Some(&Value::Object(m)))
}

fn opt_json(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

fn or_now(v: Option<&Value>, now_iso: &str) -> Value {
    match v {
        Some(Value::Null) | None => Value::from(now_iso),
        Some(other) => other.clone(),
    }
}

/// `importDb(payload)` — wipes and restores, then returns [`export_db`].
///
/// The row validation that can refuse the payload (`apiKeys[].access`) runs
/// **before** the transaction commits, so a bad backup leaves the tables as they
/// were: the delete and insert are in one transaction that rolls back.
pub fn import_db(db: &Database, payload: &Value, now_iso: &str) -> Result<Value> {
    if !payload.is_object() {
        return Err(db_sqlite::DbError("Invalid database payload".into()));
    }

    db.transaction(|db| {
        for sql in [
            "DELETE FROM settings",
            "DELETE FROM providerConnections",
            "DELETE FROM providerNodes",
            "DELETE FROM proxyPools",
            "DELETE FROM apiKeys",
            "DELETE FROM combos",
            "DELETE FROM kv WHERE scope IN ('modelAliases', 'customModels', 'mitmAlias', 'pricing')",
        ] {
            db.run(sql, &[])?;
        }

        if let Some(settings) = payload.get("settings").filter(|v| js_truthy(v)) {
            db.run(
                "INSERT INTO settings(id, data) VALUES(1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
                &[Value::String(db_core::stringify_json(Some(settings)))],
            )?;
        }

        for c in array_field(payload, "providerConnections") {
            let is_active = if c.get("isActive") == Some(&Value::Bool(false)) {
                0
            } else {
                1
            };
            db.run(
                "INSERT OR REPLACE INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    opt_json(c.get("id")),
                    opt_json(c.get("provider")),
                    or_default(c.get("authType"), "oauth"),
                    or_null_opt(c.get("name")),
                    or_null_opt(c.get("email")),
                    or_null_opt(c.get("priority")),
                    Value::from(is_active),
                    Value::String(rest_json(
                        Some(c),
                        &["id", "provider", "authType", "name", "email", "priority", "isActive", "createdAt", "updatedAt"],
                    )),
                    or_now(c.get("createdAt"), now_iso),
                    or_now(c.get("updatedAt"), now_iso),
                ],
            )?;
        }

        for n in array_field(payload, "providerNodes") {
            db.run(
                "INSERT OR REPLACE INTO providerNodes(id, type, name, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                &[
                    opt_json(n.get("id")),
                    or_null_opt(n.get("type")),
                    or_null_opt(n.get("name")),
                    Value::String(rest_json(Some(n), &["id", "type", "name", "createdAt", "updatedAt"])),
                    or_now(n.get("createdAt"), now_iso),
                    or_now(n.get("updatedAt"), now_iso),
                ],
            )?;
        }

        for p in array_field(payload, "proxyPools") {
            let is_active = if p.get("isActive") == Some(&Value::Bool(false)) {
                0
            } else {
                1
            };
            db.run(
                "INSERT OR REPLACE INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                &[
                    opt_json(p.get("id")),
                    Value::from(is_active),
                    or_default(p.get("testStatus"), "unknown"),
                    Value::String(rest_json(
                        Some(p),
                        &["id", "isActive", "testStatus", "createdAt", "updatedAt"],
                    )),
                    or_now(p.get("createdAt"), now_iso),
                    or_now(p.get("updatedAt"), now_iso),
                ],
            )?;
        }

        for k in array_field(payload, "apiKeys") {
            let access = match k.get("access") {
                None => key_access_core::key_access_unrestricted(),
                Some(input) => match validate_key_access_input(input) {
                    KeyAccessValidation::Ok(v) => v,
                    KeyAccessValidation::Err(e) => {
                        let id = k.get("id").and_then(Value::as_str).unwrap_or("");
                        return Err(db_sqlite::DbError(format!("apiKeys {id}: {e}")));
                    }
                },
            };
            let cols = key_access_to_columns(Some(&access));
            let is_active = if k.get("isActive") == Some(&Value::Bool(false)) {
                0
            } else {
                1
            };
            db.run(
                "INSERT OR REPLACE INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow) VALUES(?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    opt_json(k.get("id")),
                    opt_json(k.get("key")),
                    or_null_opt(k.get("name")),
                    or_null_opt(k.get("machineId")),
                    Value::from(is_active),
                    or_now(k.get("createdAt"), now_iso),
                    Value::from(cols.0),
                    Value::from(cols.1),
                ],
            )?;
        }

        for c in array_field(payload, "combos") {
            let models = or_else(c.get("models"), json!([]));
            db.run(
                "INSERT OR REPLACE INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                &[
                    opt_json(c.get("id")),
                    opt_json(c.get("name")),
                    or_null_opt(c.get("kind")),
                    Value::String(db_core::stringify_json(Some(&models))),
                    or_now(c.get("createdAt"), now_iso),
                    or_now(c.get("updatedAt"), now_iso),
                ],
            )?;
        }

        if let Some(aliases) = obj_field(payload, "modelAliases") {
            for (a, m) in aliases {
                db.run(
                    "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('modelAliases', ?, ?)",
                    &[Value::from(a.as_str()), Value::String(db_core::stringify_json(Some(m)))],
                )?;
            }
        }
        for m in array_field(payload, "customModels") {
            let key = format!(
                "{}|{}|{}",
                m.get("providerAlias").and_then(Value::as_str).unwrap_or(""),
                m.get("id").and_then(Value::as_str).unwrap_or(""),
                m.get("type").and_then(Value::as_str).unwrap_or("llm"),
            );
            db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('customModels', ?, ?)",
                &[Value::from(key), Value::String(db_core::stringify_json(Some(m)))],
            )?;
        }
        if let Some(mitm) = obj_field(payload, "mitmAlias") {
            for (tool, mappings) in mitm {
                let v = or_else(Some(mappings), json!({}));
                db.run(
                    "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('mitmAlias', ?, ?)",
                    &[Value::from(tool.as_str()), Value::String(db_core::stringify_json(Some(&v)))],
                )?;
            }
        }
        if let Some(pricing) = obj_field(payload, "pricing") {
            for (provider, models) in pricing {
                let v = or_else(Some(models), json!({}));
                db.run(
                    "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('pricing', ?, ?)",
                    &[Value::from(provider.as_str()), Value::String(db_core::stringify_json(Some(&v)))],
                )?;
            }
        }

        Ok(())
    })?;

    export_db(db)
}

fn or_default(v: Option<&Value>, default: &str) -> Value {
    match v.and_then(Value::as_str) {
        Some(s) if !s.is_empty() => Value::from(s),
        _ => Value::from(default),
    }
}

fn or_null_opt(v: Option<&Value>) -> Value {
    match v {
        Some(v) if js_truthy(v) => v.clone(),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mem_db;
    use serde_json::json;

    const NOW: &str = "2026-01-01T00:00:00.000Z";

    fn seed(db: &Database) {
        db.run(
            "INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt, accessRestricted, accessAllow) VALUES('k1','sk-m-1-crc','Main','m',1,?,0,'[]')",
            &[Value::from(NOW)],
        )
        .unwrap();
        db.run(
            "INSERT INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES('c1','main',NULL,'[\"a/b\"]',?,?)",
            &[Value::from(NOW), Value::from(NOW)],
        )
        .unwrap();
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES('modelAliases','fast','\"gpt-x\"')",
            &[],
        )
        .unwrap();
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES('pricing','anthropic','{\"x\":1}')",
            &[],
        )
        .unwrap();
    }

    #[test]
    fn export_reads_every_table_into_the_source_shape() {
        let db = mem_db();
        seed(&db);
        let out = export_db(&db).unwrap();
        assert_eq!(out["apiKeys"][0]["id"], json!("k1"));
        assert_eq!(out["apiKeys"][0]["isActive"], json!(true));
        assert_eq!(
            out["apiKeys"][0]["access"],
            json!({"restricted": false, "allow": []})
        );
        assert_eq!(out["combos"][0]["models"], json!(["a/b"]));
        assert_eq!(out["modelAliases"]["fast"], json!("gpt-x"));
        assert_eq!(out["pricing"]["anthropic"], json!({"x": 1}));
        // Fixed top-level key order matches the source object literal.
        let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "settings",
                "providerConnections",
                "providerNodes",
                "proxyPools",
                "apiKeys",
                "combos",
                "modelAliases",
                "customModels",
                "mitmAlias",
                "pricing"
            ]
        );
    }

    #[test]
    fn import_round_trips_an_export() {
        let src = mem_db();
        seed(&src);
        let payload = export_db(&src).unwrap();

        let dst = mem_db();
        let restored = import_db(&dst, &payload, NOW).unwrap();
        assert_eq!(restored["apiKeys"][0]["id"], json!("k1"));
        assert_eq!(restored["combos"][0]["name"], json!("main"));
        assert_eq!(restored["modelAliases"]["fast"], json!("gpt-x"));
    }

    #[test]
    fn import_wipes_existing_rows_first() {
        let db = mem_db();
        seed(&db);
        db.run("INSERT INTO apiKeys(id, key, name, machineId, isActive, createdAt) VALUES('old','k','Old','m',1,?)", &[Value::from(NOW)])
            .unwrap();
        import_db(&db, &json!({"apiKeys": []}), NOW).unwrap();
        assert_eq!(db.all("SELECT * FROM apiKeys", &[]).unwrap().len(), 0);
    }

    #[test]
    fn malformed_payload_is_rejected() {
        let db = mem_db();
        let err = import_db(&db, &json!([1, 2]), NOW).unwrap_err();
        assert_eq!(err.to_string(), "Invalid database payload");
    }

    #[test]
    fn a_bad_access_refuses_the_whole_import() {
        let db = mem_db();
        seed(&db);
        // `restricted` not a boolean → validation error, transaction rolls back,
        // so the seeded key is still there.
        let bad = json!({"apiKeys": [{"id": "bad", "key": "k", "access": {"restricted": "yes"}}]});
        let err = import_db(&db, &bad, NOW).unwrap_err();
        assert!(err.to_string().starts_with("apiKeys bad:"), "{err}");
        assert_eq!(db.all("SELECT * FROM apiKeys", &[]).unwrap().len(), 1);
    }

    #[test]
    fn key_without_access_restores_unrestricted() {
        let db = mem_db();
        let payload = json!({"apiKeys": [{"id": "k9", "key": "sk", "name": "n"}]});
        let out = import_db(&db, &payload, NOW).unwrap();
        assert_eq!(
            out["apiKeys"][0]["access"],
            json!({"restricted": false, "allow": []})
        );
    }
}
