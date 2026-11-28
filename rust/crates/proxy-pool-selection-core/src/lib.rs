//! Port of `src/shared/utils/proxyPoolSelection.js` (ADR-019).
//!
//! Three exports, all pure, all ported; the module has no imports. The only
//! caller is `src/app/(dashboard)/dashboard/proxy-pools/page.js`, which passes
//! `proxyPools` from `/api/proxy-pools` (ids are SQLite TEXT, so strings) and
//! `selectedIds`/`selectedPoolIds` from React state (always arrays).
//!
//! # Identity is not observable
//!
//! `filterProxyPools` returns the **same array reference** for status `"all"`
//! and for any unrecognised status. No caller compares references — `page.js`
//! only reads `.length`, `.map` and `.filter` — so this returns a new `Vec`
//! with the same contents. Recorded as a deviation, not a bug.
//!
//! # Two different equality rules, both reproduced
//!
//! * `Set` / `has` use SameValueZero: a pool id `1` matches a selected `1.0`,
//!   and `NaN` matches `NaN`.
//! * `Array.prototype.indexOf` uses **strict** equality: `NaN` never matches,
//!   and `1` never matches `"1"`. That is why a click on an id the visible list
//!   does not contain returns the reconciled selection instead of a range.
//!
//! # Reproduced quirks
//!
//! * `filterProxyPools` compares `isActive === true`: `1` and `"true"` are
//!   **not** active. Everything that is not `true` counts as disabled,
//!   including a missing field and `"false"`.
//! * `updateProxyPoolSelection` returns `ids.filter(...)`, so a pools array
//!   holding the same id twice yields that id twice.
//! * A shift range is `ids.slice(min, max+1)`, so the anchor and the clicked id
//!   may come in either order.
//! * `checked` and `shiftKey` are read for truthiness, not identity.

use serde_json::Value;

/// JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// SameValueZero — what `Set#has` uses.
fn same_value_zero(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        let (x, y) = (x.as_f64(), y.as_f64());
        return match (x, y) {
            (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
            _ => false,
        };
    }
    a == b
}

/// Strict equality — what `Array.prototype.indexOf` uses. `NaN` never matches.
fn strict_eq(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        return match (x.as_f64(), y.as_f64()) {
            (Some(x), Some(y)) => x == y,
            _ => false,
        };
    }
    a == b
}

fn contains(list: &[Value], needle: &Value) -> bool {
    list.iter().any(|v| same_value_zero(v, needle))
}

fn index_of(list: &[Value], needle: Option<&Value>) -> Option<usize> {
    let needle = needle?;
    list.iter().position(|v| strict_eq(v, needle))
}

fn id_of(pool: &Value) -> Value {
    pool.as_object()
        .and_then(|o| o.get("id"))
        .cloned()
        .unwrap_or(Value::Null)
}

/// `filterProxyPools(pools, status)`.
///
/// `"enabled"` keeps `isActive === true`; `"disabled"` keeps everything else;
/// any other status keeps the whole list.
pub fn filter_proxy_pools(pools: &[Value], status: &Value) -> Vec<Value> {
    match status.as_str() {
        Some("enabled") => pools
            .iter()
            .filter(|p| p.as_object().and_then(|o| o.get("isActive")) == Some(&Value::Bool(true)))
            .cloned()
            .collect(),
        Some("disabled") => pools
            .iter()
            .filter(|p| p.as_object().and_then(|o| o.get("isActive")) != Some(&Value::Bool(true)))
            .cloned()
            .collect(),
        _ => pools.to_vec(),
    }
}

/// `getVisibleProxyPoolSelection(pools, selectedIds)` — the selected ids that
/// are still visible, in pool order.
pub fn get_visible_proxy_pool_selection(pools: &[Value], selected_ids: &[Value]) -> Vec<Value> {
    pools
        .iter()
        .map(id_of)
        .filter(|id| contains(selected_ids, id))
        .collect()
}

/// `updateProxyPoolSelection(pools, selectedIds, { id, anchorId, checked, shiftKey })`.
///
/// Returns the reconciled selection in pool order. `id`/`anchor_id` are
/// `Option` because the source's destructuring leaves them `undefined` when
/// absent; `undefined` matches no id under strict equality.
pub fn update_proxy_pool_selection(
    pools: &[Value],
    selected_ids: &[Value],
    id: Option<&Value>,
    anchor_id: Option<&Value>,
    checked: &Value,
    shift_key: &Value,
) -> Vec<Value> {
    let ids: Vec<Value> = pools.iter().map(id_of).collect();
    let mut selected = get_visible_proxy_pool_selection(pools, selected_ids);

    let Some(index) = index_of(&ids, id) else {
        return selected;
    };

    let anchor = if js_truthy(shift_key) {
        index_of(&ids, anchor_id)
    } else {
        None
    };

    let range: Vec<Value> = match anchor {
        None => vec![ids[index].clone()],
        Some(anchor) => {
            let (lo, hi) = if anchor < index {
                (anchor, index)
            } else {
                (index, anchor)
            };
            ids[lo..=hi].to_vec()
        }
    };

    let add = js_truthy(checked);
    for target in &range {
        if add {
            if !contains(&selected, target) {
                selected.push(target.clone());
            }
        } else {
            selected.retain(|v| !same_value_zero(v, target));
        }
    }

    // `ids.filter(target => selected.has(target))` — duplicates kept.
    ids.into_iter()
        .filter(|target| contains(&selected, target))
        .collect()
}

/// The option object the source destructures (`{ id, anchorId, checked, shiftKey }`).
pub fn selection_options(opts: &Value) -> (Option<Value>, Option<Value>, Value, Value) {
    let get = |k: &str| opts.as_object().and_then(|o| o.get(k)).cloned();
    (
        get("id"),
        get("anchorId"),
        get("checked").unwrap_or(Value::Null),
        get("shiftKey").unwrap_or(Value::Null),
    )
}

/// A convenience wrapper matching the caller's single object argument.
pub fn update_from_options(pools: &[Value], selected_ids: &[Value], opts: &Value) -> Vec<Value> {
    let (id, anchor_id, checked, shift_key) = selection_options(opts);
    update_proxy_pool_selection(
        pools,
        selected_ids,
        id.as_ref(),
        anchor_id.as_ref(),
        &checked,
        &shift_key,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pools() -> Vec<Value> {
        vec![
            json!({"id": "a", "isActive": true}),
            json!({"id": "b", "isActive": false}),
            json!({"id": "c", "isActive": true}),
            json!({"id": "d", "isActive": false}),
            json!({"id": "e", "isActive": false}),
        ]
    }

    /// Pool ids for the whole pools table (`filterProxyPools` returns pools).
    fn pool_ids(list: Vec<Value>) -> Vec<String> {
        list.iter()
            .map(|v| v["id"].as_str().unwrap_or("?").to_string())
            .collect()
    }

    /// Ids for the selection helpers (they already return ids).
    fn ids(list: Vec<Value>) -> Vec<String> {
        list.iter()
            .map(|v| v.as_str().unwrap_or("?").to_string())
            .collect()
    }

    #[test]
    fn filters_without_reordering() {
        assert_eq!(
            pool_ids(filter_proxy_pools(&pools(), &json!("all"))),
            ["a", "b", "c", "d", "e"]
        );
        assert_eq!(
            pool_ids(filter_proxy_pools(&pools(), &json!("enabled"))),
            ["a", "c"]
        );
        assert_eq!(
            pool_ids(filter_proxy_pools(&pools(), &json!("disabled"))),
            ["b", "d", "e"]
        );
    }

    #[test]
    fn is_active_must_be_exactly_true() {
        let list = vec![
            json!({"id": "x", "isActive": 1}),
            json!({"id": "y", "isActive": "true"}),
        ];
        assert!(filter_proxy_pools(&list, &json!("enabled")).is_empty());
        assert_eq!(filter_proxy_pools(&list, &json!("disabled")).len(), 2);
    }

    #[test]
    fn visible_selection_reconciles_against_pool_order() {
        let visible = filter_proxy_pools(&pools(), &json!("disabled"));
        let sel = vec![json!("a"), json!("b"), json!("gone"), json!("e")];
        assert_eq!(
            ids(get_visible_proxy_pool_selection(&visible, &sel)),
            ["b", "e"]
        );
    }

    #[test]
    fn shift_range_works_in_both_directions() {
        let visible = filter_proxy_pools(&pools(), &json!("disabled"));
        let forward = update_proxy_pool_selection(
            &visible,
            &[],
            Some(&json!("e")),
            Some(&json!("b")),
            &json!(true),
            &json!(true),
        );
        let backward = update_proxy_pool_selection(
            &visible,
            &[],
            Some(&json!("b")),
            Some(&json!("e")),
            &json!(true),
            &json!(true),
        );
        assert_eq!(ids(forward.clone()), ["b", "d", "e"]);
        assert_eq!(ids(backward), ["b", "d", "e"]);
    }

    #[test]
    fn deselects_range_and_keeps_outside_selection() {
        let all = vec![json!("a"), json!("b"), json!("c"), json!("d"), json!("e")];
        let out = update_proxy_pool_selection(
            &pools(),
            &all,
            Some(&json!("b")),
            Some(&json!("d")),
            &json!(false),
            &json!(true),
        );
        assert_eq!(ids(out), ["a", "e"]);
    }

    #[test]
    fn unknown_click_id_returns_the_reconciled_selection() {
        let out = update_proxy_pool_selection(
            &pools(),
            &[json!("a"), json!("gone")],
            Some(&json!("gone")),
            None,
            &json!(true),
            &json!(true),
        );
        assert_eq!(ids(out), ["a"]);
    }

    #[test]
    fn duplicate_pool_ids_are_preserved() {
        let list = vec![json!({"id": "a"}), json!({"id": "b"}), json!({"id": "a"})];
        let out = update_proxy_pool_selection(
            &list,
            &[json!("b")],
            Some(&json!("a")),
            Some(&json!("b")),
            &json!(true),
            &json!(true),
        );
        assert_eq!(ids(out), ["a", "b", "a"]);
    }
}

// ── `src/lib/network/connectionProxy.js`: `pickProxyPoolId` ──────────────────
//
// Rotation state is in-memory and per provider, exactly as the source's module
// `Map`. It resets on restart, which the source documents as acceptable.

use std::cell::RefCell;
use std::collections::HashMap;

thread_local! {
    static ROTATE_INDEX: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
}

/// `pickProxyPoolId(poolIds, strategy, providerId)`.
///
/// `round-robin` advances a per-provider cursor, `random` picks uniformly, and
/// anything else (including `"none"`) takes the first id. An empty list is null.
pub fn pick_proxy_pool_id(
    pool_ids: &[String],
    strategy: &str,
    provider_id: &str,
) -> Option<String> {
    if pool_ids.is_empty() {
        return None;
    }
    if pool_ids.len() == 1 {
        return Some(pool_ids[0].clone());
    }
    match strategy {
        "round-robin" => ROTATE_INDEX.with(|cell| {
            let mut map = cell.borrow_mut();
            let index = map.get(provider_id).copied().unwrap_or(0);
            let next = (index + 1) % pool_ids.len();
            map.insert(provider_id.to_string(), next);
            // `state.index = (state.index + 1) % len; return poolIds[state.index]`
            Some(pool_ids[next].clone())
        }),
        "random" => {
            let index = (pseudo_random() % pool_ids.len() as u64) as usize;
            Some(pool_ids[index].clone())
        }
        _ => Some(pool_ids[0].clone()),
    }
}

/// A uniform-enough random for rotation. Not a security decision.
fn pseudo_random() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mut x = nanos ^ 0x9e37_79b9_7f4a_7c15;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

#[cfg(test)]
mod pick_tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn single_pool_is_always_picked() {
        assert_eq!(
            pick_proxy_pool_id(&ids(&["p1"]), "round-robin", "x").as_deref(),
            Some("p1")
        );
        assert_eq!(pick_proxy_pool_id(&[], "round-robin", "x"), None);
    }

    #[test]
    fn round_robin_advances_per_provider() {
        let pools = ids(&["a", "b", "c"]);
        assert_eq!(
            pick_proxy_pool_id(&pools, "round-robin", "prov").as_deref(),
            Some("b")
        );
        assert_eq!(
            pick_proxy_pool_id(&pools, "round-robin", "prov").as_deref(),
            Some("c")
        );
        assert_eq!(
            pick_proxy_pool_id(&pools, "round-robin", "prov").as_deref(),
            Some("a")
        );
        // A different provider has its own cursor.
        assert_eq!(
            pick_proxy_pool_id(&pools, "round-robin", "other").as_deref(),
            Some("b")
        );
    }

    #[test]
    fn none_strategy_takes_the_first() {
        assert_eq!(
            pick_proxy_pool_id(&ids(&["a", "b"]), "none", "p").as_deref(),
            Some("a")
        );
        assert_eq!(
            pick_proxy_pool_id(&ids(&["a", "b"]), "weird", "p").as_deref(),
            Some("a")
        );
    }
}
