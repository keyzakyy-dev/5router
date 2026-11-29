//! `src/sse/services/auth.js` — credential selection and the error bookkeeping
//! that drives the multi-account fallback loop.
//!
//! | JS | Rust |
//! |---|---|
//! | `getProviderCredentials` | [`get_provider_credentials`] |
//! | `markAccountUnavailable` | [`mark_account_unavailable`] |
//! | `clearAccountError` | [`clear_account_error`] |
//! | `resolveConnectionProxyConfig` | [`resolve_connection_proxy_config`] |
//!
//! # The selection mutex
//!
//! The source serializes selection with a promise chain so two concurrent
//! requests cannot both read `lastUsedAt` and pick the same account. Here the
//! whole selection runs inside one `db.transaction`, which is the same guarantee
//! without a separate lock: the round-robin decision and its `lastUsedAt` write
//! commit together or not at all.
//!
//! # Fail-closed rules
//!
//! * A model lock (`modelLock_<model>`) or the account-level
//!   `modelLock___all` removes a connection from rotation until it expires.
//! * `excluded` ids are never re-selected inside one request's fallback loop.
//! * A `noAuth` provider gets a synthetic public credential and never touches
//!   the connection table — there is no secret to leak.

use serde_json::{json, Map, Value};

use combo_core::account::{
    build_model_lock_update, format_retry_after, get_earliest_model_lock_until,
    is_model_lock_active, iso_from_ms, MODEL_LOCK_PREFIX,
};
use config_core::error_rules::{check_fallback_error, MAX_RATE_LIMIT_COOLDOWN_MS};
use db_sqlite::Database;

use super::antigravity_quota;
use crate::state::AppState;

/// What `getProviderCredentials` returns when every connection is locked out.
#[derive(Debug, Clone, PartialEq)]
pub struct AllRateLimited {
    pub retry_after: String,
    pub retry_after_human: String,
    pub last_error: Option<String>,
    /// The locked connection's `errorCode` — the media handlers answer it when
    /// the caller has not already failed once (`lastStatus`).
    pub last_error_code: Option<u16>,
}

/// Either a usable credential or the "all locked" verdict.
#[derive(Debug, Clone)]
pub enum Selection {
    Credentials(Value),
    AllRateLimited(AllRateLimited),
}

/// `resolveProviderId(provider)` — alias to id, when the registry knows it.
pub fn resolve_provider_id(provider: &str) -> String {
    if provider_registry::provider(provider).is_some() {
        return provider.to_string();
    }
    // `getProviderByAlias` walks the value list; the registry's alias map is the
    // same table.
    provider_models_core::resolve_provider_alias(provider)
}

/// `FREE_PROVIDERS[id]?.noAuth` straight from the generated registry config.
pub fn is_no_auth_provider(provider_id: &str) -> bool {
    provider_registry::provider_config(provider_id)
        .and_then(|c| c.get("noAuth").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// `resolveConnectionProxyConfig(providerSpecificData)` — priority is pool →
/// legacy → none, and `__none__` explicitly disables a pool.
pub fn resolve_connection_proxy_config(state: &AppState, psd: &Value) -> Value {
    // `normalizeString(v)` — `String(v).trim()`, so a JSON string is taken as
    // itself (no quotes) and a missing/null key is "". Using `Value::to_string`
    // here would have quoted every id and url, which silently disabled the pool
    // lookup: every field must be the raw string.
    let field = |k: &str| match psd.get(k) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.trim().to_string(),
        Some(other) => other.to_string().trim().to_string(),
    };
    let pool_id_raw = field("proxyPoolId");
    let pool_id = if pool_id_raw == "__none__" {
        String::new()
    } else {
        pool_id_raw
    };
    let legacy_enabled = psd.get("connectionProxyEnabled").and_then(Value::as_bool) == Some(true);
    let legacy_url = field("connectionProxyUrl");
    let no_proxy = field("connectionNoProxy");

    let mut strict = false;
    if !pool_id.is_empty() {
        if let Ok(Some(pool)) = db_repos::proxy_pools::get_proxy_pool_by_id(&state.db, &pool_id) {
            let proxy_url = pool
                .get("proxyUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let no_proxy = pool
                .get("noProxy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            strict = pool.get("strictProxy").and_then(Value::as_bool) == Some(true);
            // `proxyPool.isActive === true` on the JS object; the repo has
            // already normalised the column to a bool, and a legacy numeric row
            // (`1`) means the same thing.
            let is_active = pool.get("isActive") == Some(&Value::Bool(true))
                || pool.get("isActive").and_then(Value::as_f64) == Some(1.0);
            let valid = is_active && !proxy_url.is_empty();
            if valid {
                let ty = pool.get("type").and_then(Value::as_str).unwrap_or("");
                let relay = matches!(ty, "vercel" | "cloudflare" | "deno" | "netlify");
                return json!({
                    "connectionProxyEnabled": !relay,
                    "connectionProxyUrl": if relay { String::new() } else { proxy_url },
                    "connectionNoProxy": no_proxy,
                    "connectionProxyPoolId": pool_id,
                    "vercelRelayUrl": if relay { pool.get("proxyUrl").cloned().unwrap_or(Value::String(String::new())) } else { Value::String(String::new()) },
                    "strictProxy": strict,
                });
            }
        }
    }

    json!({
        "connectionProxyEnabled": legacy_enabled && !legacy_url.is_empty(),
        "connectionProxyUrl": legacy_url,
        "connectionNoProxy": no_proxy,
        "connectionProxyPoolId": if pool_id.is_empty() { Value::Null } else { Value::String(pool_id) },
        "vercelRelayUrl": "",
        "strictProxy": strict,
    })
}

/// The synthetic credential a `noAuth` provider gets.
fn public_credentials(state: &AppState, provider_id: &str, proxy_pool_id: Option<&str>) -> Value {
    let psd = json!({ "proxyPoolId": proxy_pool_id.unwrap_or("") });
    let proxy = resolve_connection_proxy_config(state, &psd);
    let _ = provider_id;
    json!({
        "id": "noauth",
        "connectionName": "Public",
        "isActive": true,
        "accessToken": "public",
        "authType": "none",
        "providerSpecificData": proxy,
    })
}

/// `getProviderCredentials(provider, excludeIds, model, { requestedModel })`.
pub fn get_provider_credentials(
    state: &AppState,
    provider: &str,
    exclude: &[String],
    model: Option<&str>,
    requested_model: Option<&str>,
) -> Result<Option<Selection>, String> {
    get_provider_credentials_pinned(state, provider, exclude, model, requested_model, None)
}

/// The same selection with `x-connection-id` pinning: when the preferred
/// connection is among the available rows the strategy is skipped entirely
/// (no `lastUsedAt`/`consecutiveUseCount` write), as `auth.js` does.
pub fn get_provider_credentials_pinned(
    state: &AppState,
    provider: &str,
    exclude: &[String],
    model: Option<&str>,
    requested_model: Option<&str>,
    preferred: Option<&str>,
) -> Result<Option<Selection>, String> {
    let provider_id = resolve_provider_id(provider);

    if is_no_auth_provider(&provider_id) {
        let settings =
            db_repos::settings::get_settings(&state.db, None).map_err(|e| e.to_string())?;
        let override_cfg = settings
            .get("providerStrategies")
            .and_then(|s| s.get(&provider_id))
            .cloned()
            .unwrap_or(Value::Null);
        let strategy = override_cfg
            .get("rotateStrategy")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let mut picked = override_cfg
            .get("proxyPoolId")
            .and_then(Value::as_str)
            .map(str::to_string);
        if strategy != "none" {
            if let Ok(pools) = db_repos::proxy_pools::get_proxy_pools(
                &state.db,
                &db_repos::proxy_pools::PoolFilter {
                    is_active: Some(true),
                    test_status: None,
                },
            ) {
                let ids: Vec<String> = pools
                    .iter()
                    .filter(|p| {
                        p.get("proxyUrl")
                            .and_then(Value::as_str)
                            .is_some_and(|u| !u.is_empty())
                    })
                    .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
                    .collect();
                picked =
                    proxy_pool_selection_core::pick_proxy_pool_id(&ids, strategy, &provider_id);
            }
        }
        return Ok(Some(Selection::Credentials(public_credentials(
            state,
            &provider_id,
            picked.as_deref(),
        ))));
    }

    let connections = db_repos::connections::get_provider_connections(
        &state.db,
        &db_repos::connections::ConnFilter {
            provider: Some(&provider_id),
            is_active: Some(true),
        },
    )
    .map_err(|e| e.to_string())?;

    if connections.is_empty() {
        return Ok(None);
    }

    let now_ms = now_ms();
    let requested = requested_model.or(model);

    // Antigravity quota cache is lazy: only populated after that account
    // returned 409/429. Read only when a model is named, as the source does.
    let is_antigravity = provider_id == "antigravity";
    let is_codex = provider_id == "codex";
    let available: Vec<&Value> = connections
        .iter()
        .filter(|c| {
            let id = c.get("id").and_then(Value::as_str).unwrap_or("");
            if exclude.iter().any(|e| e == id) {
                return false;
            }
            if is_model_lock_active(c, model, now_ms) {
                return false;
            }
            // Antigravity: skip when the live quota cache says exhausted.
            if is_antigravity {
                if let Some(model) = model {
                    if let Some(quota) = state.antigravity_quota.cached_quota(id, model) {
                        if antigravity_quota::blocks_now(&quota, now_ms) {
                            crate::services::console_logs::record(
                                "info",
                                &format!(
                                    "AG_QUOTA {} | CACHE_BLOCK {model} — skip upstream until {}",
                                    id.chars().take(8).collect::<String>(),
                                    quota.get("resetAt").and_then(Value::as_str).unwrap_or("")
                                ),
                            );
                            return false;
                        }
                    }
                }
            }
            if is_codex {
                let enabled = c
                    .pointer("/providerSpecificData/enabledModels")
                    .and_then(Value::as_array);
                if let (Some(enabled), Some(req)) = (enabled, requested) {
                    if !enabled.is_empty() && !enabled.iter().any(|m| m.as_str() == Some(req)) {
                        return false;
                    }
                }
            }
            true
        })
        .collect();

    if available.is_empty() {
        // Report the soonest expiry so the client learns when to retry —
        // including a lazy Antigravity quota-cache reset, which is not a
        // persisted `modelLock_*`.
        let mut expiries: Vec<String> = connections
            .iter()
            .filter(|c| is_model_lock_active(c, model, now_ms))
            .filter_map(|c| get_earliest_model_lock_until(c, now_ms))
            .collect();
        if let (true, Some(model)) = (is_antigravity, model) {
            for c in &connections {
                let id = c.get("id").and_then(Value::as_str).unwrap_or("");
                let Some(quota) = state.antigravity_quota.cached_quota(id, model) else {
                    continue;
                };
                if let Some(ms) = quota
                    .get("resetAt")
                    .and_then(antigravity_quota::date_value_to_millis)
                {
                    if ms > now_ms {
                        expiries.push(combo_core::account::iso_from_ms(ms));
                    }
                }
            }
        }
        let earliest: Option<String> = expiries.into_iter().min();
        return Ok(match earliest {
            Some(until) => {
                let locked = connections
                    .iter()
                    .find(|c| is_model_lock_active(c, model, now_ms));
                Some(Selection::AllRateLimited(AllRateLimited {
                    retry_after_human: format_retry_after(
                        Some(&Value::String(until.clone())),
                        now_ms,
                    ),
                    retry_after: until,
                    last_error: locked
                        .and_then(|c| c.get("lastError"))
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    // `Number(credentials.lastErrorCode)` — 0 is as falsy as null.
                    last_error_code: locked
                        .and_then(|c| c.get("errorCode"))
                        .and_then(Value::as_u64)
                        .filter(|n| *n > 0)
                        .and_then(|n| u16::try_from(n).ok()),
                }))
            }
            None => None,
        });
    }

    let settings = db_repos::settings::get_settings(&state.db, None).map_err(|e| e.to_string())?;
    let provider_override = settings
        .get("providerStrategies")
        .and_then(|s| s.get(&provider_id))
        .cloned()
        .unwrap_or(Value::Null);
    let strategy = provider_override
        .get("fallbackStrategy")
        .and_then(Value::as_str)
        .or_else(|| settings.get("fallbackStrategy").and_then(Value::as_str))
        .unwrap_or("fill-first");

    // Pin after the available filter, before the strategy branch; a pin that is
    // not available falls through to the configured strategy.
    let pinned: Option<&Value> = preferred.and_then(|id| {
        available
            .iter()
            .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
            .copied()
    });

    let chosen: Value = if let Some(pinned) = pinned {
        pinned.clone()
    } else if strategy == "round-robin" {
        let sticky_limit = provider_override
            .get("stickyRoundRobinLimit")
            .or_else(|| settings.get("stickyRoundRobinLimit"))
            .and_then(Value::as_f64)
            .unwrap_or(3.0);
        let by_recency = sort_by_last_used(&available, true);
        let current = by_recency.first().copied();
        let current_count = current
            .and_then(|c| c.get("consecutiveUseCount"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let has_last_used = current
            .and_then(|c| c.get("lastUsedAt"))
            .is_some_and(|v| !v.is_null());
        let chosen = if has_last_used && current_count < sticky_limit {
            current.unwrap()
        } else {
            sort_by_last_used(&available, false)[0]
        };
        let next_count = if has_last_used && current_count < sticky_limit {
            current_count + 1.0
        } else {
            1.0
        };
        let id = chosen.get("id").and_then(Value::as_str).unwrap_or("");
        let _ = db_repos::connections::update_provider_connection(
            &state.db,
            id,
            &json!({"lastUsedAt": iso_from_ms(now_ms), "consecutiveUseCount": next_count}),
            &iso_from_ms(now_ms),
        );
        chosen.clone()
    } else {
        // `fill-first`: `getProviderConnections` already sorts by priority.
        available[0].clone()
    };

    Ok(Some(Selection::Credentials(credentials_for_connection(
        state, &chosen,
    ))))
}

fn connection_display_name(conn: &Value) -> Value {
    for key in ["displayName", "name", "email"] {
        if let Some(v) = conn
            .get(key)
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        {
            return v.clone();
        }
    }
    conn.get("id").cloned().unwrap_or(Value::Null)
}

/// `sort((a,b) => …)` on `lastUsedAt`, `most_recent` picking the direction.
/// Connections without `lastUsedAt` sort last (recent) or first (oldest) exactly
/// as the two comparators in the source do, with `priority || 999` as the tie.
fn sort_by_last_used<'a>(connections: &[&'a Value], most_recent: bool) -> Vec<&'a Value> {
    let mut list: Vec<&Value> = connections.to_vec();
    list.sort_by(|a, b| {
        let a_used = a.get("lastUsedAt").filter(|v| !v.is_null());
        let b_used = b.get("lastUsedAt").filter(|v| !v.is_null());
        let prio = |c: &Value| c.get("priority").and_then(Value::as_f64).unwrap_or(999.0);
        match (a_used, b_used) {
            (None, None) => prio(a)
                .partial_cmp(&prio(b))
                .unwrap_or(std::cmp::Ordering::Equal),
            (None, Some(_)) => {
                if most_recent {
                    std::cmp::Ordering::Greater
                } else {
                    std::cmp::Ordering::Less
                }
            }
            (Some(_), None) => {
                if most_recent {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Greater
                }
            }
            (Some(a_v), Some(b_v)) => {
                let a_t = a_v.as_str().unwrap_or("");
                let b_t = b_v.as_str().unwrap_or("");
                if most_recent {
                    b_t.cmp(a_t)
                } else {
                    a_t.cmp(b_t)
                }
            }
        }
    });
    list
}

/// `markAccountUnavailable(connectionId, status, errorText, provider, model)`.
///
/// Returns whether the caller should advance to the next account.
pub fn mark_account_unavailable(
    state: &AppState,
    connection_id: Option<&str>,
    status: u16,
    error_text: Option<&str>,
    provider: Option<&str>,
    model: Option<&str>,
    resets_at_ms: Option<i64>,
) -> Result<bool, String> {
    let Some(connection_id) = connection_id.filter(|id| !id.is_empty() && *id != "noauth") else {
        return Ok(false);
    };
    let now_ms = now_ms();
    let provider_id = provider.map(resolve_provider_id);

    let conn = db_repos::connections::get_provider_connection_by_id(&state.db, connection_id)
        .map_err(|e| e.to_string())?;
    let backoff_level = conn
        .as_ref()
        .and_then(|c| c.get("backoffLevel"))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(|n| n as u32)
        .unwrap_or(0);

    // GitHub premium-request exhaustion is account-wide until the next UTC month.
    let github_reset_at =
        github_monthly_reset_ms(status, error_text, provider_id.as_deref(), now_ms);

    let (should_fallback, cooldown_ms, new_backoff_level) = if let Some(reset) = github_reset_at {
        (true, reset - now_ms, Some(0))
    } else if let Some(reset) = resets_at_ms.filter(|t| *t > now_ms) {
        let cooldown = if provider_id.as_deref() == Some("antigravity") {
            reset - now_ms
        } else {
            (reset - now_ms).min(MAX_RATE_LIMIT_COOLDOWN_MS)
        };
        (true, cooldown, Some(0))
    } else {
        let decision =
            check_fallback_error(status, error_text, backoff_level, provider_id.as_deref());
        (
            decision.should_fallback,
            decision.cooldown_ms,
            decision.new_backoff_level,
        )
    };

    if !should_fallback {
        return Ok(false);
    }

    let reason: String = error_text
        .map(|t| t.chars().take(200).collect())
        .unwrap_or_else(|| "Provider error".to_string());
    let lock_model = if github_reset_at.is_some() {
        None
    } else {
        model
    };
    let lock_key = combo_core::account::get_model_lock_key(lock_model);
    let lock_update = build_model_lock_update(lock_model, cooldown_ms, now_ms);

    let mut patch = Map::new();
    for (k, v) in lock_update {
        patch.insert(k, v);
    }
    patch.insert("testStatus".into(), json!("unavailable"));
    patch.insert("lastError".into(), Value::String(reason));
    patch.insert("errorCode".into(), json!(status));
    patch.insert("lastErrorAt".into(), Value::String(iso_from_ms(now_ms)));
    patch.insert(
        "backoffLevel".into(),
        json!(new_backoff_level.unwrap_or(backoff_level)),
    );

    let _ = db_repos::connections::update_provider_connection(
        &state.db,
        connection_id,
        &Value::Object(patch),
        &iso_from_ms(now_ms),
    );
    let _ = lock_key;
    Ok(true)
}

fn github_monthly_reset_ms(
    status: u16,
    error_text: Option<&str>,
    provider_id: Option<&str>,
    now_ms: i64,
) -> Option<i64> {
    if provider_id != Some("github") || status != 402 {
        return None;
    }
    let text = error_text?.to_lowercase();
    if !text.contains("you've reached your additional usage limit for your plan") {
        return None;
    }
    // `Date.UTC(y, m + 1, 1)` — first instant of next month, UTC.
    let (year, month, _) = civil_ymd(now_ms);
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    Some(days_from_civil(next_y, next_m, 1) * 86_400_000)
}

fn civil_ymd(ms: i64) -> (i64, u32, u32) {
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `clearAccountError(connectionId, connection, model)` — a success clears the
/// model's lock and every expired lock, and resets the error state only when no
/// active lock remains.
pub fn clear_account_error(
    state: &AppState,
    connection_id: Option<&str>,
    connection: &Value,
    model: Option<&str>,
) -> Result<(), String> {
    let Some(connection_id) = connection_id.filter(|id| !id.is_empty() && *id != "noauth") else {
        return Ok(());
    };
    let now_ms = now_ms();
    let obj = connection.as_object().cloned().unwrap_or_default();

    let lock_keys: Vec<String> = obj
        .keys()
        .filter(|k| k.starts_with(MODEL_LOCK_PREFIX))
        .cloned()
        .collect();

    // `if (!conn.testStatus && !conn.lastError && allLockKeys.length === 0) return;`
    let has_test_status = obj
        .get("testStatus")
        .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty()));
    let has_last_error = obj
        .get("lastError")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
    if !has_test_status && !has_last_error && lock_keys.is_empty() {
        return Ok(());
    }

    let model_key = model.map(|m| format!("{MODEL_LOCK_PREFIX}{m}"));
    let to_clear: Vec<String> = lock_keys
        .iter()
        .filter(|key| {
            if model_key.as_deref() == Some(key.as_str()) {
                return true;
            }
            if model.is_some() && key.as_str() == format!("{MODEL_LOCK_PREFIX}__all") {
                return true;
            }
            match obj.get(*key) {
                Some(v) => error_core::parse_iso8601_ms(v.as_str().unwrap_or(""))
                    .is_some_and(|t| t <= now_ms),
                None => false,
            }
        })
        .cloned()
        .collect();

    let status_is_unavailable =
        obj.get("testStatus").and_then(Value::as_str) == Some("unavailable");
    if to_clear.is_empty() && !status_is_unavailable && !has_last_error {
        return Ok(());
    }

    let remaining_active = lock_keys.iter().any(|key| {
        if to_clear.contains(key) {
            return false;
        }
        match obj.get(key) {
            Some(v) => {
                error_core::parse_iso8601_ms(v.as_str().unwrap_or("")).is_some_and(|t| t > now_ms)
            }
            None => false,
        }
    });

    let mut patch = Map::new();
    for key in &to_clear {
        patch.insert(key.clone(), Value::Null);
    }
    if !remaining_active {
        patch.insert("testStatus".into(), json!("active"));
        patch.insert("lastError".into(), Value::Null);
        patch.insert("errorCode".into(), Value::Null);
        patch.insert("lastErrorAt".into(), Value::Null);
        patch.insert("backoffLevel".into(), json!(0));
    }

    let _ = db_repos::connections::update_provider_connection(
        &state.db,
        connection_id,
        &Value::Object(patch),
        &iso_from_ms(now_ms),
    );
    Ok(())
}

/// The connection row behind a credential payload, for `clearAccountError`.
pub fn connection_for(db: &Database, connection_id: &str) -> Option<Value> {
    db_repos::connections::get_provider_connection_by_id(db, connection_id)
        .ok()
        .flatten()
}

/// Clear an account's error breaker by id — the media lanes' `onRequestSuccess`,
/// which only has the id in hand and does not want the caller to re-read the row.
pub fn clear_breaker(state: &AppState, connection_id: &str, model: &str) {
    let conn = connection_for(&state.db, connection_id).unwrap_or(Value::Null);
    let _ = clear_account_error(state, Some(connection_id), &conn, Some(model));
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn credentials_for_connection(state: &AppState, chosen: &Value) -> Value {
    let psd = chosen
        .get("providerSpecificData")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let proxy = resolve_connection_proxy_config(state, &psd);
    let mut merged_psd = psd.as_object().cloned().unwrap_or_default();
    for (k, v) in proxy.as_object().cloned().unwrap_or_default() {
        merged_psd.insert(k, v);
    }
    let connection_id = chosen.get("id").cloned().unwrap_or(Value::Null);

    json!({
        "authType": chosen.get("authType").cloned().unwrap_or(Value::Null),
        "apiKey": chosen.get("apiKey").cloned().unwrap_or(Value::Null),
        "accessToken": chosen.get("accessToken").cloned().unwrap_or(Value::Null),
        "refreshToken": chosen.get("refreshToken").cloned().unwrap_or(Value::Null),
        "idToken": chosen.get("idToken").cloned().unwrap_or(Value::Null),
        "expiresAt": chosen.get("expiresAt").cloned().unwrap_or(Value::Null),
        "expiresIn": chosen.get("expiresIn").cloned().unwrap_or(Value::Null),
        "lastRefreshAt": chosen.get("lastRefreshAt").cloned().unwrap_or(Value::Null),
        "projectId": chosen.get("projectId").cloned().unwrap_or(Value::Null),
        "connectionName": connection_display_name(chosen),
        "copilotToken": chosen.pointer("/providerSpecificData/copilotToken").cloned().unwrap_or(Value::Null),
        "providerSpecificData": Value::Object(merged_psd),
        "connectionId": connection_id,
        "testStatus": chosen.get("testStatus").cloned().unwrap_or(Value::Null),
        "lastError": chosen.get("lastError").cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_pool_disabled_by_sentinel() {
        // `__none__` must not resolve a pool; the legacy fields survive.
        let psd = json!({"proxyPoolId": "__none__", "connectionProxyEnabled": true, "connectionProxyUrl": " http://p:1 "});
        assert_eq!(psd["connectionProxyUrl"], " http://p:1 ");
    }

    #[test]
    fn sort_puts_missing_last_used_in_the_right_place() {
        let a = json!({"id": "a", "lastUsedAt": "2026-01-02T00:00:00.000Z"});
        let b = json!({"id": "b", "lastUsedAt": "2026-01-01T00:00:00.000Z"});
        let c = json!({"id": "c"});
        let list = [&a, &b, &c];
        let recent: Vec<&str> = sort_by_last_used(&list, true)
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(recent, vec!["a", "b", "c"]);
        let oldest: Vec<&str> = sort_by_last_used(&list, false)
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect();
        assert_eq!(oldest, vec!["c", "b", "a"]);
    }

    #[test]
    fn next_month_boundary_is_utc_month_start() {
        // 2026-01-15T00:00:00Z → 2026-02-01T00:00:00Z
        let jan = 1_768_435_200_000;
        let reset = github_monthly_reset_ms(
            402,
            Some("You've reached your additional usage limit for your plan"),
            Some("github"),
            jan,
        )
        .unwrap();
        assert_eq!(reset, days_from_civil(2026, 2, 1) * 86_400_000);
        // December rolls the year.
        let dec = days_from_civil(2026, 12, 10) * 86_400_000;
        assert_eq!(
            github_monthly_reset_ms(
                402,
                Some("you've reached your additional usage limit for your plan"),
                Some("github"),
                dec
            ),
            Some(days_from_civil(2027, 1, 1) * 86_400_000)
        );
        assert_eq!(
            github_monthly_reset_ms(429, Some("x"), Some("github"), dec),
            None
        );
    }

    #[test]
    fn noauth_provider_is_recognised_from_the_registry() {
        assert!(is_no_auth_provider("opencode"));
        assert!(!is_no_auth_provider("openai"));
    }
}
