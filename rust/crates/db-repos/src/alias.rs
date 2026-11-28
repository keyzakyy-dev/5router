//! Port of `src/lib/db/repos/aliasRepo.js` — the `modelAliases`, `customModels`
//! and `mitmAlias` kv scopes.

use crate::kv;
use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

const MODEL_ALIASES: &str = "modelAliases";
const CUSTOM_MODELS: &str = "customModels";
const MITM_ALIAS: &str = "mitmAlias";

/// `getModelAliases()`.
pub fn get_model_aliases(db: &Database) -> Result<Value> {
    Ok(Value::Object(kv::get_all(db, MODEL_ALIASES)?))
}

/// `setModelAlias(alias, model)`.
pub fn set_model_alias(db: &Database, alias: &str, model: &Value) -> Result<()> {
    kv::set(db, MODEL_ALIASES, alias, model)
}

/// `deleteModelAlias(alias)`.
pub fn delete_model_alias(db: &Database, alias: &str) -> Result<()> {
    kv::remove(db, MODEL_ALIASES, alias)
}

// ---------------------------------------------------------------------------
// customModels
// ---------------------------------------------------------------------------

/// `customKey(providerAlias, id, type)` — `${providerAlias}|${id}|${type}`.
pub fn custom_key(provider_alias: &str, id: &str, ty: &str) -> String {
    format!("{provider_alias}|{id}|{ty}")
}

/// `getCustomModels()` — the values in kv row order.
pub fn get_custom_models(db: &Database) -> Result<Vec<Value>> {
    Ok(kv::get_all(db, CUSTOM_MODELS)?.into_values().collect())
}

/// The known fields of `addCustomModel`'s destructured argument.
#[derive(Default, Debug, Clone)]
pub struct CustomModelInput<'a> {
    pub provider_alias: &'a str,
    pub id: &'a str,
    /// `type = "llm"` default.
    pub ty: Option<&'a str>,
    pub name: Option<&'a str>,
    pub caps: Option<&'a Value>,
    pub transport: Option<&'a Value>,
    pub upstream_model_id: Option<&'a str>,
}

/// `addCustomModel({...})` — `true` when a new row was inserted, `false` when an
/// existing row was merged into.
///
/// The merge keeps the previous object's key order and appends any new keys; a
/// field left out of the request keeps its stored value.
pub fn add_custom_model(db: &Database, input: &CustomModelInput<'_>) -> Result<bool> {
    let ty = input.ty.unwrap_or("llm");
    let key = custom_key(input.provider_alias, input.id, ty);
    let clean_upstream = input
        .upstream_model_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    db.transaction(|db| {
        if let Some(prev) = kv::get(db, CUSTOM_MODELS, &key)? {
            let mut next = match prev {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            if let Some(name) = input.name.filter(|s| !s.is_empty()) {
                next.insert("name".into(), Value::from(name));
            }
            if let Some(caps) = input.caps.filter(|v| js_truthy(v)) {
                next.insert("caps".into(), caps.clone());
            }
            if let Some(transport) = input.transport.filter(|v| js_truthy(v)) {
                next.insert("transport".into(), transport.clone());
            }
            if let Some(up) = clean_upstream {
                next.insert("upstreamModelId".into(), Value::from(up));
            }
            kv::set(db, CUSTOM_MODELS, &key, &Value::Object(next))?;
            return Ok(false);
        }
        let mut value = Map::new();
        value.insert("providerAlias".into(), Value::from(input.provider_alias));
        value.insert("id".into(), Value::from(input.id));
        value.insert("type".into(), Value::from(ty));
        // `name || id`
        value.insert(
            "name".into(),
            match input.name {
                Some(n) if !n.is_empty() => Value::from(n),
                _ => Value::from(input.id),
            },
        );
        if let Some(caps) = input.caps.filter(|v| js_truthy(v)) {
            value.insert("caps".into(), caps.clone());
        }
        if let Some(transport) = input.transport.filter(|v| js_truthy(v)) {
            value.insert("transport".into(), transport.clone());
        }
        if let Some(up) = clean_upstream {
            value.insert("upstreamModelId".into(), Value::from(up));
        }
        kv::set(db, CUSTOM_MODELS, &key, &Value::Object(value))?;
        Ok(true)
    })
}

/// `deleteCustomModel({ providerAlias, id, type = "llm" })`.
pub fn delete_custom_model(
    db: &Database,
    provider_alias: &str,
    id: &str,
    ty: Option<&str>,
) -> Result<()> {
    let key = custom_key(provider_alias, id, ty.unwrap_or("llm"));
    kv::remove(db, CUSTOM_MODELS, &key)
}

// ---------------------------------------------------------------------------
// mitmAlias
// ---------------------------------------------------------------------------

/// `getMitmAlias(toolName)` — one mapping object, or every one when no name.
pub fn get_mitm_alias(db: &Database, tool_name: Option<&str>) -> Result<Value> {
    match tool_name.filter(|s| !s.is_empty()) {
        // `v || {}` — a falsy stored value reads as an empty object.
        Some(name) => Ok(or_else(kv::get(db, MITM_ALIAS, name)?.as_ref(), json!({}))),
        None => Ok(Value::Object(kv::get_all(db, MITM_ALIAS)?)),
    }
}

/// `setMitmAliasAll(toolName, mappings)` — `mappings || {}`.
pub fn set_mitm_alias_all(db: &Database, tool_name: &str, mappings: &Value) -> Result<()> {
    kv::set(
        db,
        MITM_ALIAS,
        tool_name,
        &or_else(Some(mappings), json!({})),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_order;
    use crate::test_support::mem_db;
    use serde_json::json;

    #[test]
    fn alias_round_trip() {
        let db = mem_db();
        assert_eq!(get_model_aliases(&db).unwrap(), json!({}));
        set_model_alias(&db, "fast", &json!("gpt-4o-mini")).unwrap();
        set_model_alias(&db, "slow", &json!("gpt-4o")).unwrap();
        let all = get_model_aliases(&db).unwrap();
        assert_eq!(all["fast"], json!("gpt-4o-mini"));
        assert_eq!(all["slow"], json!("gpt-4o"));
        set_model_alias(&db, "fast", &json!("new")).unwrap();
        assert_eq!(get_model_aliases(&db).unwrap()["fast"], json!("new"));
        delete_model_alias(&db, "fast").unwrap();
        assert_eq!(get_model_aliases(&db).unwrap(), json!({"slow": "gpt-4o"}));
    }

    #[test]
    fn custom_key_format() {
        assert_eq!(custom_key("pa", "id1", "llm"), "pa|id1|llm");
    }

    #[test]
    fn add_custom_model_inserts_then_merges() {
        let db = mem_db();
        let added = add_custom_model(
            &db,
            &CustomModelInput {
                provider_alias: "pa",
                id: "m1",
                name: Some("Name"),
                caps: Some(&json!({"vision": true})),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(added);
        let all = get_custom_models(&db).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(
            all[0],
            json!({"providerAlias": "pa", "id": "m1", "type": "llm", "name": "Name",
                   "caps": {"vision": true}})
        );
        assert_eq!(
            key_order(&all[0]),
            ["providerAlias", "id", "type", "name", "caps"]
        );

        // merge: omitted fields survive, new ones appended, still one row
        let added = add_custom_model(
            &db,
            &CustomModelInput {
                provider_alias: "pa",
                id: "m1",
                transport: Some(&json!({"http": 1})),
                upstream_model_id: Some("  real-model  "),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!added);
        let all = get_custom_models(&db).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["name"], json!("Name"));
        assert_eq!(all[0]["caps"], json!({"vision": true}));
        assert_eq!(all[0]["transport"], json!({"http": 1}));
        assert_eq!(all[0]["upstreamModelId"], json!("real-model"));
        // stored key order preserved (name/caps before the new keys)
        assert_eq!(
            key_order(&all[0]),
            [
                "providerAlias",
                "id",
                "type",
                "name",
                "caps",
                "transport",
                "upstreamModelId"
            ]
        );
    }

    #[test]
    fn name_defaults_to_id_and_blank_upstream_is_dropped() {
        let db = mem_db();
        add_custom_model(
            &db,
            &CustomModelInput {
                provider_alias: "pa",
                id: "m1",
                upstream_model_id: Some("   "),
                ..Default::default()
            },
        )
        .unwrap();
        let all = get_custom_models(&db).unwrap();
        assert_eq!(all[0]["name"], json!("m1"));
        assert!(!all[0].as_object().unwrap().contains_key("upstreamModelId"));
    }

    #[test]
    fn type_partitions_the_key() {
        let db = mem_db();
        add_custom_model(
            &db,
            &CustomModelInput {
                provider_alias: "pa",
                id: "m1",
                ..Default::default()
            },
        )
        .unwrap();
        add_custom_model(
            &db,
            &CustomModelInput {
                provider_alias: "pa",
                id: "m1",
                ty: Some("embedding"),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(get_custom_models(&db).unwrap().len(), 2);
        delete_custom_model(&db, "pa", "m1", None).unwrap();
        let all = get_custom_models(&db).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0]["type"], json!("embedding"));
    }

    #[test]
    fn mitm_alias_reads_empty_object_for_falsy() {
        let db = mem_db();
        // stored "null" parses to null, which is falsy → {}
        db.run(
            "INSERT INTO kv(scope, key, value) VALUES('mitmAlias', 'tool', 'null')",
            &[],
        )
        .unwrap();
        assert_eq!(get_mitm_alias(&db, Some("tool")).unwrap(), json!({}));
        assert_eq!(get_mitm_alias(&db, Some("missing")).unwrap(), json!({}));
        set_mitm_alias_all(&db, "tool", &json!({"a": "b"})).unwrap();
        assert_eq!(
            get_mitm_alias(&db, Some("tool")).unwrap(),
            json!({"a": "b"})
        );
        set_mitm_alias_all(&db, "other", &json!(null)).unwrap();
        assert_eq!(get_mitm_alias(&db, Some("other")).unwrap(), json!({}));
        let all = get_mitm_alias(&db, None).unwrap();
        assert_eq!(all["tool"], json!({"a": "b"}));
        assert_eq!(all["other"], json!({}));
    }
}
