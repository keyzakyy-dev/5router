//! The pure half of credential freshness (ADR-144).
//!
//! | JS | Rust |
//! |---|---|
//! | `oauthCredentialManager.parseTimeMs` | [`parse_time_ms`] |
//! | `oauthCredentialManager.getCredentialExpiryMs` | [`credential_expiry_ms`] |
//! | `oauthCredentialManager.getCredentialLastRefreshMs` | [`credential_last_refresh_ms`] |
//! | `oauthCredentialManager.shouldRefreshCredentials` | [`should_refresh_credentials`] |
//! | `oauthCredentialManager.mergeRefreshedCredentials` | [`merge_refreshed_credentials`] |
//! | `backgroundTokenRefresh.selectConnectionsNeedingRefresh` | [`select_connections_needing_refresh`] |
//!
//! # What is *not* here
//!
//! The network half (`refreshTokenByProvider`, per-provider `REFRESH_HANDLERS`)
//! reads a clock and performs I/O, so it lives beside the caller in `server`.
//! This crate answers "does this credential need a refresh, and what does the
//! merged record look like" with the clock passed in — the same split ADR-013
//! used for `expiresAt`.
//!
//! # Fidelity
//!
//! * `parseTimeMs` treats a number below 1e12 as seconds, anything else as
//!   milliseconds — a stored `expiresAt` of `1700000000` is 2023, not 1970.
//! * `shouldRefreshCredentials` checks *expiry lead* first, then the codex-style
//!   `maxRefreshAgeMs` staleness rule.
//! * `mergeRefreshedCredentials` keeps the previous refresh token when the
//!   response omits it (OpenAI rotates it; most others do not).

use serde_json::{json, Map, Value};

/// `BACKGROUND_REFRESH_LEAD_MS`.
pub const BACKGROUND_REFRESH_LEAD_MS: u64 = 30 * 60 * 1000;

/// `parseTimeMs(value)`.
///
/// A number below `1e12` is Unix **seconds**; anything else is milliseconds. A
/// string goes through `new Date(value).getTime()`.
pub fn parse_time_ms(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    match value {
        Value::Number(n) => {
            let raw = n.as_f64()?;
            if !raw.is_finite() {
                return None;
            }
            Some(if raw < 1e12 {
                (raw * 1000.0) as i64
            } else {
                raw as i64
            })
        }
        Value::String(text) => {
            if text.is_empty() {
                return None;
            }
            // `Date.parse` accepts the ISO forms the DB stores.
            error_core_parse_iso(text)
        }
        _ => None,
    }
}

/// `new Date(iso).getTime()` for the ISO-8601 shapes the DB writes.
fn error_core_parse_iso(text: &str) -> Option<i64> {
    // Delegates to the same parser the rest of the server uses for retryAfter.
    error_core::parse_iso8601_ms(text).or_else(|| {
        // A bare `YYYY-MM-DD` also parses in JS (midnight UTC).
        if text.len() == 10 && text.as_bytes().get(4) == Some(&b'-') {
            error_core::parse_iso8601_ms(&format!("{text}T00:00:00.000Z"))
        } else {
            None
        }
    })
}

/// `getCredentialExpiryMs(credentials)`.
pub fn credential_expiry_ms(credentials: &Value) -> Option<i64> {
    parse_time_ms(
        credentials
            .get("expiresAt")
            .or_else(|| credentials.get("tokenExpiresAt")),
    )
}

/// `getCredentialLastRefreshMs(credentials)`.
pub fn credential_last_refresh_ms(credentials: &Value) -> Option<i64> {
    parse_time_ms(
        credentials
            .get("lastRefreshAt")
            .or_else(|| credentials.get("lastRefresh"))
            .or_else(|| credentials.pointer("/providerSpecificData/lastRefreshAt")),
    )
}

/// `getRefreshLeadMs(provider)` — the provider's own lead, else the default.
pub fn refresh_lead_ms(provider: &str) -> u64 {
    oauth_core::refresh_lead_ms(provider)
}

/// `PROVIDER_OAUTH[provider].maxRefreshAgeMs`.
pub fn max_refresh_age_ms(provider: &str) -> Option<u64> {
    provider_registry::oauth_config(provider)
        .and_then(|cfg| cfg.get("maxRefreshAgeMs").and_then(Value::as_u64))
}

/// `isCodexRefreshStale(credentials, now, maxAge)`.
pub fn is_refresh_stale(credentials: &Value, now_ms: i64, max_age_ms: u64) -> bool {
    match credential_last_refresh_ms(credentials) {
        None => true,
        Some(last) => now_ms - last >= max_age_ms as i64,
    }
}

/// `shouldRefreshCredentials(provider, credentials, now)`.
pub fn should_refresh_credentials(provider: &str, credentials: &Value, now_ms: i64) -> bool {
    if !credentials.is_object() {
        return false;
    }
    if let Some(expires_at) = credential_expiry_ms(credentials) {
        if (expires_at - now_ms) < refresh_lead_ms(provider) as i64 {
            return true;
        }
    }
    let has_refresh_token = credentials
        .get("refreshToken")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty());
    match max_refresh_age_ms(provider) {
        Some(max_age) if has_refresh_token => is_refresh_stale(credentials, now_ms, max_age),
        _ => false,
    }
}

/// `toExpiresAt(expiresIn, now)` — an ISO stamp, or `None` for a falsy duration.
fn to_expires_at(expires_in: i64, now_ms: i64) -> Option<String> {
    if expires_in == 0 {
        return None;
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms + expires_in * 1000)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

/// `mergeRefreshedCredentials(provider, current, refreshed, now)`.
///
/// `None` when the response is not an object. An unrecoverable error payload is
/// returned unchanged so the caller can surface it.
pub fn merge_refreshed_credentials(
    provider: &str,
    current: Option<&Value>,
    refreshed: &Value,
    now_ms: i64,
) -> Option<Value> {
    if !refreshed.is_object() {
        return None;
    }
    if oauth_core::is_unrecoverable_refresh_error(refreshed) {
        return Some(refreshed.clone());
    }
    let mut next = Map::new();
    for key in ["accessToken", "apiKey", "token"] {
        if let Some(v) = refreshed.get(key).filter(|v| truthy(v)) {
            next.insert(key.into(), v.clone());
        }
    }
    let refresh_token = refreshed
        .get("refreshToken")
        .filter(|v| truthy(v))
        .cloned()
        .or_else(|| current.and_then(|c| c.get("refreshToken")).cloned());
    if let Some(v) = refresh_token.filter(truthy) {
        next.insert("refreshToken".into(), v);
    }
    let id_token = refreshed
        .get("idToken")
        .filter(|v| truthy(v))
        .cloned()
        .or_else(|| current.and_then(|c| c.get("idToken")).cloned());
    if let Some(v) = id_token.filter(truthy) {
        next.insert("idToken".into(), v);
    }

    if let Some(expires_in) = refreshed
        .get("expiresIn")
        .and_then(Value::as_i64)
        .filter(|v| *v != 0)
    {
        next.insert("expiresIn".into(), json!(expires_in));
        if let Some(at) = to_expires_at(expires_in, now_ms) {
            next.insert("expiresAt".into(), json!(at));
        }
    } else if let Some(at) = refreshed.get("expiresAt").filter(|v| truthy(v)) {
        next.insert("expiresAt".into(), at.clone());
    }
    if let Some(p) = refreshed.get("projectId").filter(|v| truthy(v)) {
        next.insert("projectId".into(), p.clone());
    }
    if let Some(psd) = refreshed
        .get("providerSpecificData")
        .filter(|v| v.is_object())
    {
        let mut merged = current
            .and_then(|c| c.get("providerSpecificData"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if let Some(incoming) = psd.as_object() {
            for (k, v) in incoming {
                merged.insert(k.clone(), v.clone());
            }
        }
        next.insert("providerSpecificData".into(), Value::Object(merged));
    }
    for key in ["copilotToken", "copilotTokenExpiresAt"] {
        if let Some(v) = refreshed.get(key).filter(|v| truthy(v)) {
            next.insert(key.into(), v.clone());
        }
    }

    // `trackRefreshAt` providers (codex) always stamp the refresh time.
    let track = provider_registry::oauth_config(provider)
        .and_then(|cfg| cfg.get("trackRefreshAt").and_then(Value::as_bool))
        .unwrap_or(false);
    if track || next.contains_key("accessToken") {
        if let Some(stamp) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        {
            next.insert("lastRefreshAt".into(), json!(stamp));
        }
    }
    Some(Value::Object(next))
}

fn truthy(v: &Value) -> bool {
    !matches!(v, Value::Null | Value::Bool(false)) && v.as_str() != Some("")
}

/// `selectConnectionsNeedingRefresh(connections, now)`.
///
/// Only an `authType` of `oauth` (any case, `_`/`-` ignored) with a non-empty
/// refresh token and a known expiry can be selected. The lead is
/// `max(provider lead, BACKGROUND_REFRESH_LEAD_MS)`.
pub fn select_connections_needing_refresh(connections: &[Value], now_ms: i64) -> Vec<Value> {
    let mut out = Vec::new();
    for conn in connections {
        let auth_type = conn
            .get("authType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase()
            .replace(['_', '-'], "");
        if auth_type != "oauth" {
            continue;
        }
        if conn
            .get("refreshToken")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
        {
            continue;
        }
        let Some(expires_at) = credential_expiry_ms(conn) else {
            continue;
        };
        let provider = conn.get("provider").and_then(Value::as_str).unwrap_or("");
        let lead = refresh_lead_ms(provider).max(BACKGROUND_REFRESH_LEAD_MS) as i64;
        if expires_at - now_ms < lead {
            out.push(conn.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_are_recognised_below_1e12() {
        assert_eq!(
            parse_time_ms(Some(&json!(1_700_000_000))),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            parse_time_ms(Some(&json!(1_700_000_000_000i64))),
            Some(1_700_000_000_000)
        );
        assert_eq!(parse_time_ms(None), None);
        assert_eq!(parse_time_ms(Some(&json!(""))), None);
    }

    #[test]
    fn iso_strings_parse_to_the_same_instant() {
        assert_eq!(
            parse_time_ms(Some(&json!("2026-01-01T00:00:00.000Z"))),
            Some(1_767_225_600_000)
        );
        assert_eq!(
            parse_time_ms(Some(&json!("2026-01-01"))),
            Some(1_767_225_600_000)
        );
    }

    #[test]
    fn an_expiring_oauth_credential_needs_a_refresh() {
        let now = 1_700_000_000_000i64;
        let soon = json!({
            "authType": "oauth",
            "refreshToken": "r",
            "expiresAt": "2023-11-14T00:00:00.000Z", // well past `now`
        });
        assert!(should_refresh_credentials("openai", &soon, now));
        let later = json!({
            "authType": "oauth",
            "refreshToken": "r",
            "expiresAt": "2030-01-01T00:00:00.000Z",
        });
        assert!(!should_refresh_credentials("openai", &later, now));
    }

    #[test]
    fn an_api_key_without_expiry_never_refreshes() {
        assert!(!should_refresh_credentials(
            "openai",
            &json!({"apiKey": "k"}),
            0
        ));
        assert!(!should_refresh_credentials("openai", &Value::Null, 0));
    }

    #[test]
    fn selection_requires_oauth_and_a_refresh_token() {
        let now = 1_700_000_000_000i64;
        let expiring = json!({"authType": "OAuth", "refreshToken": "r", "expiresAt": now});
        let apikey = json!({"authType": "apikey", "refreshToken": "r", "expiresAt": now});
        let no_token = json!({"authType": "oauth", "expiresAt": now});
        let no_expiry = json!({"authType": "oauth", "refreshToken": "r"});
        let out = select_connections_needing_refresh(&[expiring, apikey, no_token, no_expiry], now);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["authType"], "OAuth");
    }

    #[test]
    fn merging_keeps_the_previous_refresh_token() {
        let current = json!({
            "accessToken": "old",
            "refreshToken": "keep",
            "providerSpecificData": {"a": 1},
        });
        let refreshed = json!({
            "accessToken": "new",
            "expiresIn": 3600,
            "providerSpecificData": {"b": 2},
        });
        let merged = merge_refreshed_credentials("openai", Some(&current), &refreshed, 0).unwrap();
        assert_eq!(merged["accessToken"], "new");
        assert_eq!(merged["refreshToken"], "keep");
        assert_eq!(merged["expiresIn"], 3600);
        assert_eq!(merged["providerSpecificData"], json!({"a": 1, "b": 2}));
        assert!(merged["expiresAt"].is_string());
    }

    #[test]
    fn an_unrecoverable_error_payload_is_returned_unchanged() {
        let refreshed = json!({"error": "invalid_grant"});
        let merged = merge_refreshed_credentials("openai", None, &refreshed, 0).unwrap();
        assert_eq!(merged, refreshed);
    }
}
