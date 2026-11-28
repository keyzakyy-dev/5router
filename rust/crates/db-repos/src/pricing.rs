//! Port of `src/lib/db/repos/pricingRepo.js`.
//!
//! # No cache
//!
//! The source keeps a module-level `{ value, expiresAt }` cache with a 5 s TTL,
//! invalidated by `updatePricing`/`resetPricing`/`resetAllPricing`. That cache is
//! process-global mutable state whose only job is to avoid one indexed kv scan;
//! here the scan happens on each call. This is a deliberate deviation: the cache
//! cannot leak a stale value across a write, and the reads are cheap. Add a
//! cache (holding the `expires_at` alongside the value) only if profiling shows
//! the scan mattering on the hot path.
//!
//! The resolver chain itself lives in `pricing-core` (`open-sse/providers/pricing.js`).

use crate::kv;
use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

const SCOPE: &str = "pricing";

/// `getUserPricing()` — `{ provider: { model: pricing } }` from kv.
pub fn get_user_pricing(db: &Database) -> Result<Map<String, Value>> {
    kv::get_all(db, SCOPE)
}

/// `getPricing()` — defaults spread with the user's overrides.
pub fn get_pricing(db: &Database) -> Result<Value> {
    let user = get_user_pricing(db)?;
    let defaults = pricing_core::default_pricing_json();
    let mut merged: Map<String, Value> = Map::new();

    for (provider, models) in defaults.as_object().cloned().unwrap_or_default() {
        let mut provider_entry = models.as_object().cloned().unwrap_or_default();
        if let Some(Value::Object(overrides)) = user.get(&provider) {
            for (model, pricing) in overrides {
                // base exists → `{ ...base, ...pricing }`; else the override alone.
                let next = match provider_entry.get(model) {
                    Some(Value::Object(base)) => {
                        let mut m = base.clone();
                        js_spread(&mut m, pricing);
                        Value::Object(m)
                    }
                    _ => pricing.clone(),
                };
                provider_entry.insert(model.clone(), next);
            }
        }
        merged.insert(provider, Value::Object(provider_entry));
    }

    // Providers present only in the user's table are appended whole.
    for (provider, models) in &user {
        match merged.get_mut(provider) {
            None => {
                merged.insert(provider.clone(), models.clone());
            }
            Some(entry) => {
                if let (Some(entry), Some(models)) = (entry.as_object_mut(), models.as_object()) {
                    for (model, pricing) in models {
                        if !entry.contains_key(model) {
                            entry.insert(model.clone(), pricing.clone());
                        }
                    }
                }
            }
        }
    }

    Ok(Value::Object(merged))
}

/// `getPricingForModel(provider, model)` — the user's row wins, else the
/// built-in chain. A falsy model is `None` before any lookup.
pub fn get_pricing_for_model(
    db: &Database,
    provider: Option<&str>,
    model: Option<&str>,
) -> Result<Option<Value>> {
    let Some(model) = model.filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    let user = get_user_pricing(db)?;
    if let Some(provider) = provider.filter(|p| !p.is_empty()) {
        if let Some(Value::Object(models)) = user.get(provider) {
            // `if (... userPricing[provider][model])` — a falsy stored value
            // (null/false/0) falls through to the built-in chain.
            if let Some(pricing) = models.get(model).filter(|v| js_truthy(v)) {
                return Ok(Some(pricing.clone()));
            }
        }
    }
    Ok(pricing_core::get_pricing_json(provider, Some(model)))
}

/// `updatePricing(pricingData)` — per-provider read-modify-write, then the full
/// user table (what the source returns after invalidating the cache).
pub fn update_pricing(db: &Database, pricing_data: &Value) -> Result<Value> {
    let result = db.transaction(|db| {
        if let Value::Object(providers) = pricing_data {
            for (provider, models) in providers {
                let current = kv::get(db, SCOPE, provider)?;
                let mut merged = match current {
                    Some(Value::Object(m)) => m,
                    _ => Map::new(),
                };
                js_spread(&mut merged, models);
                kv::set(db, SCOPE, provider, &Value::Object(merged))?;
            }
        }
        Ok(())
    });
    result?;
    Ok(Value::Object(get_user_pricing(db)?))
}

/// `resetPricing(provider, model)` — drop one model or the whole provider;
/// no provider returns the user table untouched.
pub fn reset_pricing(db: &Database, provider: Option<&str>, model: Option<&str>) -> Result<Value> {
    let Some(provider) = provider.filter(|p| !p.is_empty()) else {
        return Ok(Value::Object(get_user_pricing(db)?));
    };
    db.transaction(|db| {
        let Some(model) = model.filter(|m| !m.is_empty()) else {
            return kv::remove(db, SCOPE, provider);
        };
        let current = kv::get(db, SCOPE, provider)?;
        let mut current = match current {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        current.shift_remove(model);
        if current.is_empty() {
            kv::remove(db, SCOPE, provider)
        } else {
            kv::set(db, SCOPE, provider, &Value::Object(current))
        }
    })?;
    Ok(Value::Object(get_user_pricing(db)?))
}

/// `resetAllPricing()` — clears the scope and returns `{}`.
pub fn reset_all_pricing(db: &Database) -> Result<Value> {
    kv::clear(db, SCOPE)?;
    Ok(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mem_db;
    use serde_json::json;

    #[test]
    fn defaults_are_returned_with_no_user_rows() {
        let db = mem_db();
        let all = get_pricing(&db).unwrap();
        // `gh` is the first provider in the generated table.
        assert!(all.get("gh").is_some());
        assert_eq!(all["gh"]["gpt-5.3-codex"]["input"], json!(1.75));
    }

    #[test]
    fn user_rows_merge_over_defaults_field_by_field() {
        let db = mem_db();
        update_pricing(
            &db,
            &json!({"gh": {"gpt-5.3-codex": {"input": 9, "brandNew": true}}}),
        )
        .unwrap();
        let all = get_pricing(&db).unwrap();
        // overwritten field, surviving siblings, appended new field
        assert_eq!(all["gh"]["gpt-5.3-codex"]["input"], json!(9));
        assert_eq!(all["gh"]["gpt-5.3-codex"]["output"], json!(14));
        assert_eq!(all["gh"]["gpt-5.3-codex"]["brandNew"], json!(true));
    }

    #[test]
    fn new_model_and_new_provider_are_added() {
        let db = mem_db();
        update_pricing(
            &db,
            &json!({
                "gh": {"custom-model": {"input": 1}},
                "myprovider": {"m": {"output": 2}}
            }),
        )
        .unwrap();
        let all = get_pricing(&db).unwrap();
        assert_eq!(all["gh"]["custom-model"], json!({"input": 1}));
        assert_eq!(all["myprovider"]["m"], json!({"output": 2}));
    }

    #[test]
    fn user_pricing_reads_back_without_cache_staleness() {
        let db = mem_db();
        assert_eq!(
            update_pricing(&db, &json!({"p": {"m": {"input": 1}}})).unwrap(),
            json!({"p": {"m": {"input": 1}}})
        );
        // Second write is visible immediately (no TTL cache in this port).
        assert_eq!(
            update_pricing(&db, &json!({"p": {"m": {"input": 2}}})).unwrap(),
            json!({"p": {"m": {"input": 2}}})
        );
        assert_eq!(
            get_user_pricing(&db).unwrap()["p"],
            json!({"m": {"input": 2}})
        );
    }

    #[test]
    fn get_pricing_for_model_prefers_user_row_then_falls_back() {
        let db = mem_db();
        update_pricing(&db, &json!({"gh": {"gpt-5.3-codex": {"input": 42}}})).unwrap();
        assert_eq!(
            get_pricing_for_model(&db, Some("gh"), Some("gpt-5.3-codex")).unwrap(),
            Some(json!({"input": 42}))
        );
        // Not overridden → built-in table value.
        let builtin = get_pricing_for_model(&db, Some("gh"), Some("gpt-5.3-codex"))
            .unwrap()
            .unwrap();
        assert_eq!(builtin["input"], json!(42));
        let sonnet = get_pricing_for_model(&db, Some("anthropic"), Some("claude-sonnet-4-6"))
            .unwrap()
            .unwrap();
        assert_eq!(sonnet["input"], json!(3));
        assert_eq!(
            get_pricing_for_model(&db, Some("gh"), Some("")).unwrap(),
            None
        );
        assert_eq!(get_pricing_for_model(&db, Some("gh"), None).unwrap(), None);
        assert_eq!(
            get_pricing_for_model(&db, Some("gh"), Some("no-such-model")).unwrap(),
            None
        );
    }

    #[test]
    fn reset_one_model_then_whole_provider() {
        let db = mem_db();
        update_pricing(
            &db,
            &json!({"p": {"a": {"input": 1}, "b": {"input": 2}}, "q": {"z": {}}}),
        )
        .unwrap();
        let after = reset_pricing(&db, Some("p"), Some("a")).unwrap();
        assert_eq!(after, json!({"p": {"b": {"input": 2}}, "q": {"z": {}}}));
        let after = reset_pricing(&db, Some("p"), None).unwrap();
        assert_eq!(after, json!({"q": {"z": {}}}));
        // removing the last model drops the provider row
        let after = reset_pricing(&db, Some("q"), Some("z")).unwrap();
        assert_eq!(after, json!({}));
    }

    #[test]
    fn reset_without_provider_is_a_noop() {
        let db = mem_db();
        update_pricing(&db, &json!({"p": {"a": {}}})).unwrap();
        assert_eq!(
            reset_pricing(&db, None, Some("a")).unwrap(),
            json!({"p": {"a": {}}})
        );
        assert_eq!(
            reset_pricing(&db, Some(""), None).unwrap(),
            json!({"p": {"a": {}}})
        );
    }

    #[test]
    fn reset_all_clears_everything() {
        let db = mem_db();
        update_pricing(&db, &json!({"p": {"a": {}}, "q": {"b": {}}})).unwrap();
        assert_eq!(reset_all_pricing(&db).unwrap(), json!({}));
        assert_eq!(get_user_pricing(&db).unwrap().len(), 0);
    }
}
