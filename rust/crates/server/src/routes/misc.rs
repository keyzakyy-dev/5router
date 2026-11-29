//! `/api/settings`, `/api/pricing`, `/api/tags`, `/api/version` (ADR-131).
//!
//! | JS | Rust |
//! |---|---|
//! | `src/app/api/settings/route.js` | [`settings_router`] |
//! | `src/app/api/pricing/route.js` | [`pricing_router`] |
//! | `src/app/api/tags/route.js` | [`tags_router`] |
//! | `src/app/api/version/route.js` | [`version_router`] |
//!
//! # Security notes
//!
//! * `GET /api/settings` never returns `password` or `oidcClientSecret`; it
//!   reports `hasPassword` / `oidcConfigured` booleans instead. That is the
//!   source's contract and the reason a settings payload is safe to hand to the
//!   dashboard.
//! * `PATCH /api/settings` strips `password` and `mitmSudoEncrypted` from the
//!   body **before** anything else reads it (CWE-915 mass assignment). A new
//!   password requires the current one whenever one is already set.
//! * `/api/version` reaches the npm registry. It never sends credentials, and a
//!   failed lookup degrades to `latestVersion: null` rather than an error.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn settings_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/settings", get(get_settings).patch(patch_settings))
}

pub fn pricing_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/pricing",
        get(get_pricing).patch(patch_pricing).delete(delete_pricing),
    )
}

pub fn tags_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/tags", get(get_tags).options(tags_options))
}

/// `OPTIONS /api/tags` — the source answers the same CORS set as `GET`.
async fn tags_options() -> Response {
    let mut res = StatusCode::NO_CONTENT.into_response();
    for (name, value) in [
        (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
        (header::ACCESS_CONTROL_ALLOW_METHODS, "GET, OPTIONS"),
        (header::ACCESS_CONTROL_ALLOW_HEADERS, "*"),
    ] {
        res.headers_mut().insert(name, value.parse().unwrap());
    }
    res
}

pub fn version_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/version", get(get_version))
}

/// `Cache-Control: no-store` on both settings verbs.
fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res
}

/// `PROTECTED_SETTING_KEYS` — never accepted from a request body.
const PROTECTED_SETTING_KEYS: [&str; 2] = ["password", "mitmSudoEncrypted"];

/// The response shape: everything except the two secrets, plus the two derived
/// booleans and the two env flags.
fn settings_payload(settings: &Value) -> Value {
    let mut out = settings.as_object().cloned().unwrap_or_default();
    let password = out.shift_remove("password").unwrap_or(Value::Null);
    let secret = out.shift_remove("oidcClientSecret").unwrap_or(Value::Null);

    let has_value = |key: &str| {
        out.get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    };
    out.insert(
        "oidcConfigured".into(),
        Value::Bool(has_value("oidcIssuerUrl") && has_value("oidcClientId") && !secret.is_null()),
    );
    out.insert(
        "enableRequestLogs".into(),
        Value::Bool(std::env::var("ENABLE_REQUEST_LOGS").as_deref() == Ok("true")),
    );
    out.insert(
        "enableTranslator".into(),
        Value::Bool(std::env::var("ENABLE_TRANSLATOR").as_deref() == Ok("true")),
    );
    out.insert("hasPassword".into(), Value::Bool(!password.is_null()));
    Value::Object(out)
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Response {
    match db_repos::settings::get_settings(&state.db, None) {
        Ok(settings) => no_store(Json(settings_payload(&settings)).into_response()),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": err.to_string()})),
        )
            .into_response(),
    }
}

async fn patch_settings(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let Ok(mut body) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid JSON body"})),
        )
            .into_response();
    };
    let Some(map) = body.as_object_mut() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid JSON body"})),
        )
            .into_response();
    };

    // Mass-assignment guard: these two are dropped before anything reads them.
    for key in PROTECTED_SETTING_KEYS {
        map.shift_remove(key);
    }

    if let Some(new_password) = map
        .get("newPassword")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    {
        let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
        let current_hash = settings.get("password").and_then(Value::as_str);
        let current = map
            .get("currentPassword")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        match current_hash {
            Some(hash) if !hash.is_empty() => {
                if current.is_empty() {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"error": "Current password required"})),
                    )
                        .into_response();
                }
                // bcrypt verification; an unreadable hash fails closed.
                if !bcrypt::verify(&current, hash).unwrap_or(false) {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "Invalid current password"})),
                    )
                        .into_response();
                }
            }
            _ => {
                // First password: the source accepts an empty field or the
                // documented default, nothing else.
                if !current.is_empty() && current != "123456" {
                    return (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error": "Invalid current password"})),
                    )
                        .into_response();
                }
            }
        }

        let hashed = match bcrypt::hash(&new_password, 10) {
            Ok(h) => h,
            Err(_) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": "Failed to update settings"})),
                )
                    .into_response()
            }
        };
        map.insert("password".into(), Value::String(hashed));
        map.shift_remove("newPassword");
        map.shift_remove("currentPassword");
    }

    // An empty OIDC secret means "leave the stored one alone".
    if map
        .get("oidcClientSecret")
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().is_empty())
    {
        map.shift_remove("oidcClientSecret");
    }

    match db_repos::settings::update_settings(&state.db, &body, None) {
        // PATCH answers the `safeSettings` shape: secrets and `oidcConfigured`
        // only. The two env flags and `hasPassword` are GET-only additions
        // (`settings/route.js:108-110` vs `:19-28`).
        Ok(settings) => {
            let mut out = settings.as_object().cloned().unwrap_or_default();
            let secret = out.shift_remove("oidcClientSecret").unwrap_or(Value::Null);
            out.shift_remove("password");
            let has_value = |key: &str| {
                out.get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            };
            out.insert(
                "oidcConfigured".into(),
                Value::Bool(
                    has_value("oidcIssuerUrl") && has_value("oidcClientId") && !secret.is_null(),
                ),
            );
            no_store(Json(Value::Object(out)).into_response())
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": err.to_string()})),
        )
            .into_response(),
    }
}

async fn get_pricing(State(state): State<Arc<AppState>>) -> Response {
    match db_repos::pricing::get_pricing(&state.db) {
        Ok(pricing) => Json(pricing).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to fetch pricing"})),
        )
            .into_response(),
    }
}

/// `PATCH /api/pricing` — validated field-by-field before it is stored.
async fn patch_pricing(State(state): State<Arc<AppState>>, body: axum::body::Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid pricing data format"})),
        )
            .into_response();
    };
    let Some(providers) = body.as_object() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "Invalid pricing data format"})),
        )
            .into_response();
    };

    const VALID_FIELDS: [&str; 5] = ["input", "output", "cached", "reasoning", "cache_creation"];

    for (provider, models) in providers {
        let Some(models) = models.as_object() else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("Invalid pricing for provider: {provider}")})),
            )
                .into_response();
        };
        for (model, pricing) in models {
            let Some(pricing) = pricing.as_object() else {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": format!("Invalid pricing for model: {provider}/{model}")
                    })),
                )
                    .into_response();
            };
            for (key, value) in pricing {
                if !VALID_FIELDS.contains(&key.as_str()) {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": format!(
                                "Invalid pricing field: {key} for {provider}/{model}"
                            )
                        })),
                    )
                        .into_response();
                }
                let valid = value.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0);
                if !valid {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({
                            "error": format!(
                                "Invalid pricing value for {key} in {provider}/{model}: must be non-negative number"
                            )
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

    match db_repos::pricing::update_pricing(&state.db, &body) {
        Ok(pricing) => Json(pricing).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to update pricing"})),
        )
            .into_response(),
    }
}

async fn delete_pricing(
    State(state): State<Arc<AppState>>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let provider = params.get("provider").filter(|s| !s.is_empty());
    let model = params.get("model").filter(|s| !s.is_empty());
    let result = match (provider, model) {
        (Some(p), Some(m)) => db_repos::pricing::reset_pricing(&state.db, Some(p), Some(m)),
        (Some(p), None) => db_repos::pricing::reset_pricing(&state.db, Some(p), None),
        _ => db_repos::pricing::reset_all_pricing(&state.db),
    };
    match result.and_then(|_| db_repos::pricing::get_pricing(&state.db)) {
        Ok(pricing) => Json(pricing).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "Failed to reset pricing"})),
        )
            .into_response(),
    }
}

/// `GET /api/tags` — the Ollama tag list, CORS-open like the source.
async fn get_tags() -> Response {
    let mut res = Json(config_core::ollama_models::ollama_tags_json()).into_response();
    res.headers_mut()
        .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*".parse().unwrap());
    res.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, OPTIONS".parse().unwrap(),
    );
    res
}

/// `VERSION_CACHE_TTL_MS`.
const VERSION_CACHE_TTL_MS: u128 = 3_600_000;

/// `GET /api/version` — current vs npm latest, one hour of caching.
///
/// A failed lookup is not an error: `latestVersion: null` and `hasUpdate:false`.
async fn get_version(State(state): State<Arc<AppState>>) -> Response {
    let current = state.config.app_version.clone();
    let latest = latest_npm_version(&state).await;
    let has_update = latest
        .as_deref()
        .is_some_and(|l| compare_versions(l, &current) > 0);
    Json(json!({
        "currentVersion": current,
        "latestVersion": latest,
        "hasUpdate": has_update,
    }))
    .into_response()
}

/// `compareVersions(a, b)` — numeric, first three components.
fn compare_versions(a: &str, b: &str) -> i32 {
    let parse =
        |s: &str| -> Vec<Option<i64>> { s.split('.').map(|p| p.parse::<i64>().ok()).collect() };
    let (pa, pb) = (parse(a), parse(b));
    for i in 0..3 {
        let x = pa.get(i).and_then(|v| *v).unwrap_or(0);
        let y = pb.get(i).and_then(|v| *v).unwrap_or(0);
        if x > y {
            return 1;
        }
        if x < y {
            return -1;
        }
    }
    0
}

/// The npm lookup, cached for an hour in the app state.
async fn latest_npm_version(state: &AppState) -> Option<String> {
    if let Ok(cache) = state.version_cache.lock() {
        if let (Some(value), Some(fetched_at)) = (&cache.value, cache.fetched_at) {
            if now_ms().saturating_sub(fetched_at) < VERSION_CACHE_TTL_MS {
                return Some(value.clone());
            }
        }
    }

    let response = state
        .http
        .get("https://registry.npmjs.org/5router/latest")
        .timeout(std::time::Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    let body: Value = response.json().await.ok()?;
    let version = body
        .get("version")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    if let Ok(mut cache) = state.version_cache.lock() {
        cache.value = Some(version.clone());
        cache.fetched_at = Some(now_ms());
    }
    Some(version)
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_payload_hides_both_secrets_and_reports_booleans() {
        let settings = json!({
            "password": "$2b$10$hash",
            "oidcClientSecret": "shh",
            "oidcIssuerUrl": "https://idp",
            "oidcClientId": "cid",
        });
        let out = settings_payload(&settings);
        assert!(out.get("password").is_none());
        assert!(out.get("oidcClientSecret").is_none());
        assert_eq!(out["hasPassword"], json!(true));
        assert_eq!(out["oidcConfigured"], json!(true));
    }

    #[test]
    fn a_missing_oidc_secret_is_not_configured() {
        let out = settings_payload(&json!({"oidcIssuerUrl": "u", "oidcClientId": "c"}));
        assert_eq!(out["oidcConfigured"], json!(false));
        assert_eq!(out["hasPassword"], json!(false));
    }

    #[test]
    fn version_comparison_is_numeric_per_component() {
        assert_eq!(compare_versions("0.5.124", "0.5.123"), 1);
        assert_eq!(compare_versions("0.5.123", "0.5.124"), -1);
        assert_eq!(compare_versions("0.5.123", "0.5.123"), 0);
        // "10" > "9" numerically even though "10" < "9" as text.
        assert_eq!(compare_versions("0.10.0", "0.9.0"), 1);
    }

    #[test]
    fn protected_keys_are_named_exactly() {
        assert_eq!(PROTECTED_SETTING_KEYS, ["password", "mitmSudoEncrypted"]);
    }
}
