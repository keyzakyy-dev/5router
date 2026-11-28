//! Port of `src/lib/db/repos/settingsRepo.js`.
//!
//! `DEFAULT_SETTINGS` is a fixed table; [`merge_with_defaults`] layers the row
//! over it and (source parity) rewrites the one legacy capacity-adapter model id
//! on read. The env value `HEADROOM_URL` is passed in rather than read globally,
//! so the defaults are testable; [`get_settings`] takes it as an argument.

use crate::*;
use db_sqlite::{Database, Result};
use serde_json::{json, Map, Value};

const DEFAULT_MITM_ROUTER_BASE: &str = "http://localhost:60606";
const DEFAULT_HEADROOM_URL: &str = "http://localhost:8787";

/// `DEFAULT_SETTINGS`, in source key order.
pub fn default_settings(headroom_url: Option<&str>) -> Value {
    let headroom = headroom_url
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_HEADROOM_URL);
    let mut m = Map::new();
    macro_rules! put {
        ($k:expr, $v:expr) => {
            m.insert($k.to_string(), json!($v));
        };
    }
    put!("cloudEnabled", false);
    put!("tunnelEnabled", false);
    put!("tunnelUrl", "");
    put!("tunnelProvider", "cloudflare");
    put!("tailscaleEnabled", false);
    put!("tailscaleUrl", "");
    put!("stickyRoundRobinLimit", 3);
    put!("providerStrategies", Value::Object(Map::new()));
    put!("quotaVisibility", Value::Object(Map::new()));
    put!("comboStrategy", "fallback");
    put!("comboStickyRoundRobinLimit", 1);
    put!("comboStrategies", Value::Object(Map::new()));
    m.insert(
        "capacityAdapter".to_string(),
        json!({
            "vision": { "enabled": true, "roundRobin": false, "models": [] },
            "pdf": { "enabled": false, "roundRobin": false, "models": [] },
            "audioInput": { "enabled": true, "roundRobin": false, "models": [] },
            "videoInput": { "enabled": false, "roundRobin": false, "models": [] },
        }),
    );
    put!("requireLogin", true);
    put!("requireApiKey", true);
    put!("tunnelDashboardAccess", true);
    put!("authMode", "password");
    put!("ssoType", "oidc");
    put!("oidcIssuerUrl", "");
    put!("oidcClientId", "");
    put!("oidcClientSecret", "");
    put!("oidcScopes", "openid profile email");
    put!("oidcLoginLabel", "Sign in with OIDC");
    put!("samlEntryPoint", "");
    put!("samlIssuer", "urn:5router:sp");
    put!("samlCert", "");
    put!("samlLoginLabel", "Sign in with SAML SSO");
    put!("samlAttributeEmail", "email");
    put!("samlAttributeName", "name");
    put!("enableObservability", false);
    put!("observabilityMaxRecords", 1000);
    put!("observabilityBatchSize", 20);
    put!("observabilityFlushIntervalMs", 5000);
    put!("observabilityMaxJsonSize", 5);
    put!("outboundProxyEnabled", false);
    put!("outboundProxyUrl", "");
    put!("outboundNoProxy", "");
    put!("mitmRouterBaseUrl", DEFAULT_MITM_ROUTER_BASE);
    put!("dnsToolEnabled", Value::Object(Map::new()));
    put!("rtkEnabled", true);
    put!("headroomEnabled", false);
    put!("headroomUrl", headroom);
    put!("headroomCompressUserMessages", false);
    put!("headroomTimeoutMs", 3000);
    put!("cavemanEnabled", false);
    put!("cavemanLevel", "full");
    put!("ponytailEnabled", false);
    put!("ponytailLevel", "full");
    put!("customPromptEnabled", false);
    put!("customPrompt", "");
    put!("reaAllowEnabled", false);
    put!("pxpipeEnabled", false);
    put!("pxpipeAutoInstall", true);
    put!("pxpipeMinChars", 25000);
    put!("pxpipeTimeoutMs", 15000);
    put!("providerOverrides", Value::Object(Map::new()));
    Value::Object(m)
}

/// `readRaw()` — `parseJson(row.data, {})`, or `{}` when there is no row.
pub fn read_raw(db: &Database) -> Result<Value> {
    let row = db.get("SELECT data FROM settings WHERE id = 1", &[])?;
    Ok(match row {
        Some(r) => db_core::parse_json_or(r.get("data").and_then(Value::as_str), json!({})),
        None => json!({}),
    })
}

/// `mergeWithDefaults(raw)`.
///
/// The source's `=== undefined` loop is unreachable for JSON input: a spread of
/// a parsed object can never introduce `undefined`, and the defaults already
/// supply every key, so a missing key cannot exist. The `outboundProxyEnabled`
/// special case is therefore dead in practice; it is kept for source parity and
/// pinned by a test asserting the dead branch stays dead.
pub fn merge_with_defaults(raw: Option<&Value>, headroom_url: Option<&str>) -> Value {
    let defaults = default_settings(headroom_url);
    let mut merged = defaults.as_object().cloned().unwrap_or_default();
    if let Some(r) = raw {
        js_spread(&mut merged, r);
    }

    // `for (const [key, defVal] of Object.entries(DEFAULT_SETTINGS))` — only an
    // absent key is filled; an explicit `null` stays `null`.
    let defaults_obj = defaults.as_object().cloned().unwrap_or_default();
    for (key, def_val) in &defaults_obj {
        if !merged.contains_key(key) {
            let auto_enable = key == "outboundProxyEnabled"
                && merged
                    .get("outboundProxyUrl")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !js_trim(s).is_empty());
            if auto_enable {
                merged.insert(key.clone(), Value::Bool(true));
            } else {
                merged.insert(key.clone(), def_val.clone());
            }
        }
    }

    // Legacy capacityAdapter model rename (`oc/mimo-v2.5-free` →
    // `oc/mimo-v2.6-flash-free`), in place, only where `models` is an array.
    if let Some(Value::Object(caps)) = merged.get_mut("capacityAdapter") {
        for (_cap, entry) in caps.iter_mut() {
            let Value::Object(entry_obj) = entry else {
                continue;
            };
            if let Some(Value::Array(models)) = entry_obj.get_mut("models") {
                for m in models.iter_mut() {
                    if m.as_str() == Some("oc/mimo-v2.5-free") {
                        *m = Value::String("oc/mimo-v2.6-flash-free".to_string());
                    }
                }
            }
        }
    }

    Value::Object(merged)
}

/// `String.prototype.trim` — JS WhiteSpace + LineTerminator.
pub(crate) fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\u{0009}'
                | '\u{000A}'
                | '\u{000B}'
                | '\u{000C}'
                | '\u{000D}'
                | '\u{0020}'
                | '\u{00A0}'
                | '\u{1680}'
                | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    })
}

/// `getSettings(headroomUrl)`.
pub fn get_settings(db: &Database, headroom_url: Option<&str>) -> Result<Value> {
    let raw = read_raw(db)?;
    Ok(merge_with_defaults(Some(&raw), headroom_url))
}

/// `updateSettings(updates)` — atomic read-merge-write.
pub fn update_settings(
    db: &Database,
    updates: &Value,
    headroom_url: Option<&str>,
) -> Result<Value> {
    let next = db.transaction(|db| {
        let row = db.get("SELECT data FROM settings WHERE id = 1", &[])?;
        let current = match row {
            Some(r) => db_core::parse_json_or(r.get("data").and_then(Value::as_str), json!({})),
            None => json!({}),
        };
        let mut next = current.as_object().cloned().unwrap_or_default();
        js_spread(&mut next, updates);
        let next = Value::Object(next);
        db.run(
            "INSERT INTO settings(id, data) VALUES(1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            &[Value::String(db_core::stringify_json(Some(&next)))],
        )?;
        Ok(next)
    })?;
    Ok(merge_with_defaults(Some(&next), headroom_url))
}

/// `isCloudEnabled()`.
pub fn is_cloud_enabled(db: &Database, headroom_url: Option<&str>) -> Result<bool> {
    let s = get_settings(db, headroom_url)?;
    Ok(s.get("cloudEnabled") == Some(&Value::Bool(true)))
}

/// `getCloudUrl()` — stored value, then `CLOUD_URL`, then `NEXT_PUBLIC_CLOUD_URL`.
pub fn get_cloud_url(
    db: &Database,
    headroom_url: Option<&str>,
    cloud_url: Option<&str>,
    public_cloud_url: Option<&str>,
) -> Result<String> {
    let s = get_settings(db, headroom_url)?;
    for c in [
        s.get("cloudUrl").and_then(Value::as_str),
        cloud_url,
        public_cloud_url,
    ]
    .into_iter()
    .flatten()
    {
        if !c.is_empty() {
            return Ok(c.to_string());
        }
    }
    Ok(String::new())
}

/// `exportSettings()` — the raw row, unmerged.
pub fn export_settings(db: &Database) -> Result<Value> {
    read_raw(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mem_db;

    #[test]
    fn defaults_match_source_shape() {
        let d = default_settings(None);
        assert_eq!(d["stickyRoundRobinLimit"], json!(3));
        assert_eq!(d["comboStickyRoundRobinLimit"], json!(1));
        assert_eq!(d["mitmRouterBaseUrl"], json!("http://localhost:60606"));
        assert_eq!(d["headroomUrl"], json!("http://localhost:8787"));
        assert_eq!(d["capacityAdapter"]["vision"]["enabled"], json!(true));
        assert_eq!(d["capacityAdapter"]["videoInput"]["enabled"], json!(false));
        assert_eq!(d["observabilityMaxJsonSize"], json!(5));
        assert_eq!(d["providerOverrides"], json!({}));
        // Key order is the source literal's order.
        let keys: Vec<&String> = d.as_object().unwrap().keys().collect();
        assert_eq!(keys.first().map(|s| s.as_str()), Some("cloudEnabled"));
        assert_eq!(keys.last().map(|s| s.as_str()), Some("providerOverrides"));
    }

    #[test]
    fn headroom_env_overrides_default_url_only_when_non_empty() {
        assert_eq!(
            default_settings(Some("http://x:1"))["headroomUrl"],
            json!("http://x:1")
        );
        assert_eq!(
            default_settings(Some(""))["headroomUrl"],
            json!("http://localhost:8787")
        );
        assert_eq!(
            default_settings(None)["headroomUrl"],
            json!("http://localhost:8787")
        );
    }

    #[test]
    fn merge_keeps_raw_extras_after_defaults() {
        let raw = json!({"cloudEnabled": true, "myExtra": 1});
        let merged = merge_with_defaults(Some(&raw), None);
        assert_eq!(merged["cloudEnabled"], json!(true));
        assert_eq!(merged["myExtra"], json!(1));
        let keys: Vec<&String> = merged.as_object().unwrap().keys().collect();
        // existing key keeps its original position; new key appended.
        assert_eq!(keys[0], "cloudEnabled");
        assert_eq!(keys.last().map(|s| s.as_str()), Some("myExtra"));
    }

    #[test]
    fn merge_fills_an_absent_key_but_keeps_explicit_null() {
        // Simulates the `=== undefined` loop for a sparse input.
        let mut raw = default_settings(None).as_object().cloned().unwrap();
        raw.remove("comboStrategy");
        let merged = merge_with_defaults(Some(&Value::Object(raw)), None);
        assert_eq!(merged["comboStrategy"], json!("fallback"));

        let raw = json!({"comboStrategy": null});
        assert_eq!(
            merge_with_defaults(Some(&raw), None)["comboStrategy"],
            json!(null)
        );
    }

    #[test]
    fn outbound_proxy_auto_enable_special_case_is_unreachable() {
        // `merged` always starts from DEFAULT_SETTINGS, so the key can never be
        // `undefined` when the loop runs — the auto-enable branch is dead code in
        // the source too. Both implementations leave the default `false`.
        let raw = json!({"outboundProxyUrl": "  http://proxy:8080 "});
        let merged = merge_with_defaults(Some(&raw), None);
        assert_eq!(merged["outboundProxyEnabled"], json!(false));
        assert_eq!(merged["outboundProxyUrl"], json!("  http://proxy:8080 "));
    }

    #[test]
    fn legacy_capacity_model_is_renamed_in_place() {
        let raw = json!({"capacityAdapter": {
            "vision": {"enabled": true, "models": ["oc/mimo-v2.5-free", "x/y"]},
            "pdf": {"enabled": false, "models": "not-an-array"}
        }});
        let merged = merge_with_defaults(Some(&raw), None);
        assert_eq!(
            merged["capacityAdapter"]["vision"]["models"],
            json!(["oc/mimo-v2.6-flash-free", "x/y"])
        );
        assert_eq!(
            merged["capacityAdapter"]["pdf"]["models"],
            json!("not-an-array")
        );
    }

    #[test]
    fn settings_round_trip_through_db() {
        let db = mem_db();
        assert_eq!(
            get_settings(&db, None).unwrap()["cloudEnabled"],
            json!(false)
        );
        let updated =
            update_settings(&db, &json!({"cloudEnabled": true, "tunnelUrl": "u"}), None).unwrap();
        assert_eq!(updated["cloudEnabled"], json!(true));
        assert_eq!(updated["tunnelUrl"], json!("u"));
        assert_eq!(
            get_settings(&db, None).unwrap()["cloudEnabled"],
            json!(true)
        );
        assert!(is_cloud_enabled(&db, None).unwrap());
    }

    #[test]
    fn update_merges_over_stored_row_not_only_defaults() {
        let db = mem_db();
        update_settings(&db, &json!({"customPrompt": "a"}), None).unwrap();
        let second = update_settings(&db, &json!({"cavemanEnabled": true}), None).unwrap();
        assert_eq!(second["customPrompt"], json!("a"));
        assert_eq!(second["cavemanEnabled"], json!(true));
    }

    #[test]
    fn cloud_url_fallback_chain() {
        let db = mem_db();
        assert_eq!(get_cloud_url(&db, None, None, None).unwrap(), "");
        assert_eq!(
            get_cloud_url(&db, None, Some("http://cloud"), Some("http://pub")).unwrap(),
            "http://cloud"
        );
        assert_eq!(
            get_cloud_url(&db, None, Some(""), Some("http://pub")).unwrap(),
            "http://pub"
        );
        update_settings(&db, &json!({"cloudUrl": "http://stored"}), None).unwrap();
        assert_eq!(
            get_cloud_url(&db, None, Some("http://cloud"), None).unwrap(),
            "http://stored"
        );
    }

    #[test]
    fn export_returns_unmerged_raw() {
        let db = mem_db();
        assert_eq!(export_settings(&db).unwrap(), json!({}));
        update_settings(&db, &json!({"a": 1}), None).unwrap();
        assert_eq!(export_settings(&db).unwrap(), json!({"a": 1}));
    }
}
