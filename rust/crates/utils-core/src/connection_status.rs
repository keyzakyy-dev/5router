//! Port of `src/shared/utils/connectionStatus.js`.
//!
//! Two pure helpers over a connection list. Both branch on `=== false`, so a
//! missing `isActive` counts as active — that is the behaviour, not an oversight.

use serde_json::Value;

/// JS truthiness (`if (x)`). Local copy, per ADR-008 (one copy per crate).
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `String(value)` for a JSON value (arrays join with `,`; objects are
/// `[object Object]`), used where JS coerces an object key.
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `getStatusVariant(isActive, effectiveStatus)`.
///
/// `is_active` is `Option<bool>`: `None` is JS `undefined`, which is not
/// `false`, so it falls through to the status check.
pub fn get_status_variant(is_active: Option<bool>, effective_status: Option<&str>) -> &'static str {
    if is_active == Some(false) {
        return "default";
    }
    match effective_status {
        Some("active") | Some("success") => "success",
        Some("error") | Some("expired") | Some("unavailable") => "error",
        _ => "default",
    }
}

/// `getDeactivatedProviderIds(connections)` — providers with at least one
/// connection where **every** connection has `isActive === false`.
///
/// Returned in first-seen order, mirroring `Set` insertion order in JS.
pub fn get_deactivated_provider_ids(connections: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(items)) = connections else {
        return Vec::new();
    };

    // First-seen order matters: JS keeps insertion order, not sorted order.
    let mut order: Vec<String> = Vec::new();
    let mut stats: Vec<(u32, u32)> = Vec::new(); // (total, active)

    for c in items {
        let Some(provider) = c.get("provider") else {
            continue;
        };
        // `if (!c?.provider) continue` — any falsy provider is skipped, not just
        // a missing key. `0`, `""`, `false` and `null` are all skipped.
        if !js_truthy(provider) {
            continue;
        }
        // A non-string truthy provider becomes an object key in JS via
        // `String()`. Callers pass strings; this keeps the rest reachable.
        let key = match provider {
            Value::String(s) => s.clone(),
            other => js_string(other),
        };
        let idx = match order.iter().position(|p| p == &key) {
            Some(i) => i,
            None => {
                order.push(key);
                stats.push((0, 0));
                order.len() - 1
            }
        };
        let slot = &mut stats[idx];
        slot.0 += 1;
        // `c.isActive !== false` — only an explicit false is inactive.
        if c.get("isActive") != Some(&Value::Bool(false)) {
            slot.1 += 1;
        }
    }

    order
        .into_iter()
        .zip(stats)
        .filter(|(_, (total, active))| *total > 0 && *active == 0)
        .map(|(provider, _)| provider)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_inactive_connection_is_always_default() {
        assert_eq!(get_status_variant(Some(false), Some("active")), "default");
        assert_eq!(get_status_variant(Some(false), Some("error")), "default");
    }

    #[test]
    fn active_and_success_become_success() {
        assert_eq!(get_status_variant(Some(true), Some("active")), "success");
        assert_eq!(get_status_variant(Some(true), Some("success")), "success");
        // `undefined` isActive is not `false`, so the status check runs.
        assert_eq!(get_status_variant(None, Some("success")), "success");
    }

    #[test]
    fn error_expired_unavailable_become_error() {
        for s in ["error", "expired", "unavailable"] {
            assert_eq!(get_status_variant(Some(true), Some(s)), "error", "{s}");
        }
    }

    #[test]
    fn anything_else_is_default() {
        assert_eq!(get_status_variant(Some(true), None), "default");
        assert_eq!(get_status_variant(Some(true), Some("unknown")), "default");
        assert_eq!(get_status_variant(Some(true), Some("")), "default");
    }

    #[test]
    fn a_provider_with_all_connections_inactive_is_deactivated() {
        let conns = json!([
            {"provider": "aws", "isActive": true},
            {"provider": "gh", "isActive": false},
            {"provider": "gh", "isActive": false},
        ]);
        assert_eq!(get_deactivated_provider_ids(Some(&conns)), vec!["gh"]);
    }

    #[test]
    fn a_provider_with_any_active_connection_is_not_deactivated() {
        let conns = json!([
            {"provider": "gh", "isActive": false},
            {"provider": "gh", "isActive": true},
        ]);
        assert!(get_deactivated_provider_ids(Some(&conns)).is_empty());
    }

    #[test]
    fn a_missing_is_active_counts_as_active() {
        let conns = json!([{"provider": "gh"}]);
        assert!(get_deactivated_provider_ids(Some(&conns)).is_empty());
    }

    #[test]
    fn zero_connections_is_not_deactivated() {
        assert!(get_deactivated_provider_ids(Some(&json!([]))).is_empty());
        assert!(get_deactivated_provider_ids(None).is_empty());
    }

    #[test]
    fn a_connection_without_a_provider_is_skipped() {
        let conns = json!([{"isActive": false}, {"provider": "gh", "isActive": false}]);
        assert_eq!(get_deactivated_provider_ids(Some(&conns)), vec!["gh"]);
    }

    #[test]
    fn falsy_providers_are_skipped() {
        let conns = json!([
            {"provider": "", "isActive": false},
            {"provider": 0, "isActive": false},
            {"provider": null, "isActive": false},
        ]);
        assert!(get_deactivated_provider_ids(Some(&conns)).is_empty());
    }

    #[test]
    fn order_is_first_seen() {
        let conns = json!([
            {"provider": "z", "isActive": false},
            {"provider": "a", "isActive": false},
            {"provider": "z", "isActive": false},
        ]);
        assert_eq!(get_deactivated_provider_ids(Some(&conns)), vec!["z", "a"]);
    }
}
