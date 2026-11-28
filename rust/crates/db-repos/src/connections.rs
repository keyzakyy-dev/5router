//! Port of `src/lib/db/repos/connectionsRepo.js`.
//!
//! This is the provider-pool repository: OAuth and API-key connections for every
//! provider, with identity de-duplication, health-state reset, and contiguous
//! priority renumbering. Every write that touches more than one row runs inside a
//! single [`db_sqlite::Database::transaction`] — the source wraps each in
//! `db.transaction`, and this port never nests one.

use crate::*;
use db_sqlite::{Database, DbError, Result};
use serde_json::{json, Map, Value};

/// Written into `data` when present and non-null, in this order.
const OPTIONAL_FIELDS: &[&str] = &[
    "displayName",
    "email",
    "globalPriority",
    "defaultModel",
    "accessToken",
    "refreshToken",
    "expiresAt",
    "tokenType",
    "scope",
    "projectId",
    "apiKey",
    "testStatus",
    "lastTested",
    "lastError",
    "lastErrorAt",
    "rateLimitedUntil",
    "expiresIn",
    "errorCode",
    "consecutiveUseCount",
    "idToken",
    "lastRefreshAt",
];

const MODEL_LOCK_PREFIX: &str = "modelLock_";

/// The source's `err` with `code`/`existingId`/`existingName` attached.
///
/// `message` is byte-identical to the JS string so a caller that forwards the
/// response body sees no change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameConflict {
    pub message: String,
    pub existing_id: String,
    pub existing_name: String,
}

/// `createProviderConnection` can fail with either a DB error or the typed name
/// conflict. Every other function in this module uses `Result<_, DbError>`.
#[derive(Debug)]
pub enum ConnectionError {
    Db(DbError),
    NameConflict(NameConflict),
}

impl std::fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectionError::Db(e) => e.fmt(f),
            ConnectionError::NameConflict(c) => f.write_str(&c.message),
        }
    }
}

impl std::error::Error for ConnectionError {}

impl From<DbError> for ConnectionError {
    fn from(e: DbError) -> Self {
        ConnectionError::Db(e)
    }
}

/// `rowToConn(row)`.
pub fn row_to_conn(row: Option<&db_sqlite::Row>) -> Option<Value> {
    let row = row?;
    let extra = db_core::parse_json_or(row.get("data").and_then(Value::as_str), json!({}));
    let mut m = extra.as_object().cloned().unwrap_or_default();
    let active = col(row, "isActive");
    m.insert("id".into(), col(row, "id"));
    m.insert("provider".into(), col(row, "provider"));
    m.insert("authType".into(), col(row, "authType"));
    m.insert("name".into(), col(row, "name"));
    m.insert("email".into(), col(row, "email"));
    m.insert("priority".into(), col(row, "priority"));
    m.insert(
        "isActive".into(),
        Value::Bool(
            active == Value::Bool(true) || active.as_f64() == Some(1.0) && active.is_number(),
        ),
    );
    m.insert("createdAt".into(), col(row, "createdAt"));
    m.insert("updatedAt".into(), col(row, "updatedAt"));
    Some(Value::Object(m))
}

/// `connToRow(c)`.
fn conn_to_row(conn: &Value) -> Value {
    let mut rest = conn.as_object().cloned().unwrap_or_default();
    let id = rest.shift_remove("id").unwrap_or(Value::Null);
    let provider = rest.shift_remove("provider").unwrap_or(Value::Null);
    let auth_type = rest.shift_remove("authType").unwrap_or(Value::Null);
    let name = rest.shift_remove("name").unwrap_or(Value::Null);
    let email = rest.shift_remove("email").unwrap_or(Value::Null);
    let priority = rest.shift_remove("priority").unwrap_or(Value::Null);
    let is_active = rest.shift_remove("isActive").unwrap_or(Value::Null);
    let created = rest.shift_remove("createdAt").unwrap_or(Value::Null);
    let updated = rest.shift_remove("updatedAt").unwrap_or(Value::Null);
    json!({
        "id": id,
        "provider": provider,
        "authType": auth_type,
        // `name ?? null`: an absent key and an explicit null both store null.
        "name": if name.is_null() { Value::Null } else { name },
        "email": if email.is_null() { Value::Null } else { email },
        "priority": if priority.is_null() { Value::Null } else { priority },
        // `isActive === false ? 0 : 1`
        "isActive": if is_active == Value::Bool(false) { 0 } else { 1 },
        "data": db_core::stringify_json(Some(&Value::Object(rest))),
        "createdAt": created,
        "updatedAt": updated,
    })
}

/// `upsert(db, c)`.
fn upsert(db: &Database, conn: &Value) -> Result<()> {
    let r = conn_to_row(conn);
    db.run(
        "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
     VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
     ON CONFLICT(id) DO UPDATE SET
       provider=excluded.provider, authType=excluded.authType, name=excluded.name,
       email=excluded.email, priority=excluded.priority, isActive=excluded.isActive,
       data=excluded.data, updatedAt=excluded.updatedAt",
        &[
            r["id"].clone(),
            r["provider"].clone(),
            r["authType"].clone(),
            r["name"].clone(),
            r["email"].clone(),
            r["priority"].clone(),
            r["isActive"].clone(),
            r["data"].clone(),
            r["createdAt"].clone(),
            r["updatedAt"].clone(),
        ],
    )?;
    Ok(())
}

/// `deriveConnectionName(data, fallbackName)`.
fn derive_connection_name(data: &Value, fallback: Value) -> Value {
    let psd = data.get("providerSpecificData");
    let pick = |k: &str| psd.and_then(|p| p.get(k));
    if data.get("provider").and_then(Value::as_str) == Some("github") {
        for candidate in [
            pick("githubLogin"),
            pick("githubEmail"),
            data.get("email"),
            pick("githubName"),
        ]
        .into_iter()
        .flatten()
        {
            if js_truthy(candidate) {
                return candidate.clone();
            }
        }
        return fallback;
    }
    fallback
}

/// `resetHealthStateOnActivation(existing, patch)`.
///
/// On activation only: clear the error/backoff/rate-limit state and null every
/// `modelLock_*` key the existing connection had. `lastError`/`lastErrorAt` keep
/// the caller's value when the patch carries the key (`Object.hasOwn`), else null.
fn reset_health_state_on_activation(existing: Option<&Value>, patch: &Value) -> Value {
    let mut out = patch.as_object().cloned().unwrap_or_default();
    if patch.get("testStatus").and_then(Value::as_str) != Some("active") {
        return Value::Object(out);
    }
    out.insert("testStatus".into(), json!("active"));
    let has = |k: &str| patch.as_object().is_some_and(|m| m.contains_key(k));
    out.insert(
        "lastError".into(),
        if has("lastError") {
            patch.get("lastError").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    out.insert(
        "lastErrorAt".into(),
        if has("lastErrorAt") {
            patch.get("lastErrorAt").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        },
    );
    out.insert("errorCode".into(), Value::Null);
    out.insert("rateLimitedUntil".into(), Value::Null);
    out.insert("backoffLevel".into(), json!(0));

    if let Some(Value::Object(existing)) = existing {
        for key in existing.keys() {
            if key.starts_with(MODEL_LOCK_PREFIX) {
                out.insert(key.clone(), Value::Null);
            }
        }
    }
    Value::Object(out)
}

/// The `provider` / `isActive` filters of `getProviderConnections(filter)`.
#[derive(Default)]
pub struct ConnFilter<'a> {
    pub provider: Option<&'a str>,
    pub is_active: Option<bool>,
}

/// `getProviderConnections(filter)` — stable sort by `priority` (`|| 999`).
pub fn get_provider_connections(db: &Database, filter: &ConnFilter<'_>) -> Result<Vec<Value>> {
    let mut clauses: Vec<&str> = Vec::new();
    let mut params: Vec<Value> = Vec::new();
    if let Some(provider) = filter.provider.filter(|s| !s.is_empty()) {
        clauses.push("provider = ?");
        params.push(Value::from(provider));
    }
    if let Some(active) = filter.is_active {
        clauses.push("isActive = ?");
        params.push(Value::from(if active { 1 } else { 0 }));
    }
    let sql = if clauses.is_empty() {
        "SELECT * FROM providerConnections".to_string()
    } else {
        format!(
            "SELECT * FROM providerConnections WHERE {}",
            clauses.join(" AND ")
        )
    };
    let rows = db.all(&sql, &params)?;
    let mut list: Vec<Value> = rows.iter().filter_map(|r| row_to_conn(Some(r))).collect();
    // `(a.priority || 999) - (b.priority || 999)` — 0/null/absent tie at 999.
    list.sort_by(|a, b| {
        let pa = priority_or(a.get("priority"), 999.0);
        let pb = priority_or(b.get("priority"), 999.0);
        cmp_numbers(pa, pb)
    });
    Ok(list)
}

fn priority_or(v: Option<&Value>, fallback: f64) -> f64 {
    match v {
        Some(v) if js_truthy(v) => js_number(v),
        _ => fallback,
    }
}

/// `getProviderConnectionById(id)`.
pub fn get_provider_connection_by_id(db: &Database, id: &str) -> Result<Option<Value>> {
    let row = db.get(
        "SELECT * FROM providerConnections WHERE id = ?",
        &[Value::from(id)],
    )?;
    Ok(row_to_conn(row.as_ref()))
}

/// `reorderInTx(db, providerId)` — must be called inside a transaction.
///
/// Normalizes priorities to a contiguous 1..N after a delete or an explicit
/// reorder. Deliberately not called on insert: a fresh row already sits at
/// `MAX(priority)+1`, so the rewrite would be pure cost (see
/// [`create_provider_connection`]).
fn reorder_in_tx(db: &Database, provider_id: &Value) -> Result<()> {
    let rows = db.all(
        "SELECT * FROM providerConnections WHERE provider = ?",
        std::slice::from_ref(provider_id),
    )?;
    let mut list: Vec<Value> = rows.iter().filter_map(|r| row_to_conn(Some(r))).collect();
    list.sort_by(|a, b| {
        let pa = priority_or(a.get("priority"), 0.0);
        let pb = priority_or(b.get("priority"), 0.0);
        let diff = cmp_numbers(pa, pb);
        if diff != std::cmp::Ordering::Equal {
            return diff;
        }
        // tie → newer updatedAt first
        let da = date_ms(&or_else(a.get("updatedAt"), json!(0)));
        let db_ = date_ms(&or_else(b.get("updatedAt"), json!(0)));
        cmp_numbers(db_, da)
    });
    for (i, c) in list.iter().enumerate() {
        let want = (i + 1) as f64;
        if priority_or(c.get("priority"), 0.0) != want {
            db.run(
                "UPDATE providerConnections SET priority = ? WHERE id = ?",
                &[
                    json_number_js(want),
                    c.get("id").cloned().unwrap_or(Value::Null),
                ],
            )?;
        }
    }
    Ok(())
}

/// `createProviderConnection(data)`.
///
/// Two dedup paths: `authType: "apikey"` with a name (matched on name), and
/// `authType: "oauth"` with an email (matched on provider-specific identity —
/// see the comments inside for why Codex keeps separate grants). An existing
/// match is merged and upserted; `allowOverwrite: false` on an apikey match is
/// the typed [`NameConflict`].
///
/// No `reorderInTx` on insert: `MAX(priority)+1` already sorts last, so the
/// renumber would produce the same order.
pub fn create_provider_connection(
    db: &Database,
    data: &Value,
    now_iso: &str,
) -> std::result::Result<Value, ConnectionError> {
    db.transaction(|db| {
        let auth_type = data.get("authType").and_then(Value::as_str);
        let name_truthy = data.get("name").is_some_and(js_truthy);
        let is_apikey = auth_type == Some("apikey") && name_truthy;

        let provider = data.get("provider").cloned().unwrap_or(Value::Null);
        let all: Vec<Value> = if is_apikey {
            let rows = db.all(
                "SELECT * FROM providerConnections WHERE provider = ? AND authType = ? AND name = ?",
                &[
                    provider.clone(),
                    Value::from("apikey"),
                    data.get("name").cloned().unwrap_or(Value::Null),
                ],
            )?;
            rows.iter().filter_map(|r| row_to_conn(Some(r))).collect()
        } else {
            let rows = db.all(
                "SELECT * FROM providerConnections WHERE provider = ?",
                std::slice::from_ref(&provider),
            )?;
            rows.iter().filter_map(|r| row_to_conn(Some(r))).collect()
        };
        let pool_size: i64 = if is_apikey {
            let n = db.get(
                "SELECT COUNT(*) AS n FROM providerConnections WHERE provider = ?",
                std::slice::from_ref(&provider),
            )?;
            n.and_then(|r| r.get("n").and_then(Value::as_i64))
                .unwrap_or(all.len() as i64)
        } else {
            all.len() as i64
        };

        let mut existing: Option<Value> = None;
        if auth_type == Some("oauth") && data.get("email").is_some_and(js_truthy) {
            let incoming_username = data
                .get("providerSpecificData")
                .and_then(|p| p.get("username"));
            let incoming_ws = data
                .get("providerSpecificData")
                .and_then(|p| p.get("chatgptAccountId"));
            let email = data.get("email").cloned().unwrap_or(Value::Null);

            existing = all
                .iter()
                .find(|c| {
                    if c.get("authType").and_then(Value::as_str) != Some("oauth") {
                        return false;
                    }
                    if !js_same_value_zero(c.get("email").unwrap_or(&Value::Null), &email) {
                        return false;
                    }
                    let existing_ws = c
                        .get("providerSpecificData")
                        .and_then(|p| p.get("chatgptAccountId"));

                    // Codex/OpenAI can issue several OAuth grants per email.
                    // Refresh tokens rotate and are single-use; collapsing a new
                    // login onto an existing bare-email row would overwrite the
                    // first account's token pair and mark it invalid. Only merge
                    // when both rows expose the same ChatGPT account ID.
                    if data.get("provider").and_then(Value::as_str) == Some("codex") {
                        return both_truthy_equal(incoming_ws, existing_ws);
                    }

                    // Workspace providers match on workspace ID when both sides
                    // have one; a one-sided workspace ID is a distinct identity.
                    if truthy(incoming_ws) || truthy(existing_ws) {
                        return both_truthy_equal(incoming_ws, existing_ws);
                    }
                    // Non-workspace: match on (email + username). Require both
                    // sides — a one-sided username is a distinct identity, not a
                    // fallback onto bare email (which would reintroduce cross-IdP
                    // overwrites).
                    let existing_username = c
                        .get("providerSpecificData")
                        .and_then(|p| p.get("username"));
                    if truthy(incoming_username) || truthy(existing_username) {
                        return both_truthy_equal(incoming_username, existing_username);
                    }
                    true
                })
                .cloned();
        } else if is_apikey {
            existing = all
                .iter()
                .find(|c| {
                    c.get("authType").and_then(Value::as_str) == Some("apikey")
                        && js_same_value_zero(
                            c.get("name").unwrap_or(&Value::Null),
                            data.get("name").unwrap_or(&Value::Null),
                        )
                })
                .cloned();
        }
        // access_token: never dedup — the user manages duplicates by hand.

        if let Some(existing) = existing {
            // A name collision on an apikey connection used to silently replace
            // the stored apiKey. Callers that genuinely mean "update this one"
            // pass allowOverwrite; everyone else gets the typed error naming the
            // row that would have been replaced.
            if data.get("allowOverwrite") == Some(&Value::Bool(false)) {
                let existing_name = existing
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let provider_text = data
                    .get("provider")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let message = format!(
                    "A connection named \"{existing_name}\" already exists for provider \"{provider_text}\". \
Pass allowOverwrite: true to replace it."
                );
                // The conflict path writes nothing, so returning it from inside
                // the transaction is safe: the commit carries no change.
                return Ok(Err(NameConflict {
                    message,
                    existing_id: existing
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    existing_name,
                }));
            }
            let normalized = reset_health_state_on_activation(Some(&existing), data);
            let mut merged = existing.as_object().cloned().unwrap_or_default();
            js_spread(&mut merged, &normalized);
            merged.insert("updatedAt".into(), Value::from(now_iso));
            let merged = Value::Object(merged);
            upsert(db, &merged)?;
            return Ok(Ok(merged));
        }

        // `data.name || null` — a falsy name (empty string included) is null.
        let mut connection_name = or_null(data.get("name").unwrap_or(&Value::Null));
        if !js_truthy(&connection_name)
            && matches!(auth_type, Some("oauth") | Some("access_token"))
        {
            let fallback = match data.get("email") {
                Some(e) if js_truthy(e) => e.clone(),
                _ => Value::from(format!("Account {}", pool_size + 1)),
            };
            connection_name = derive_connection_name(data, fallback);
        }
        let mut connection_priority = data.get("priority").cloned().unwrap_or(Value::Null);
        if !js_truthy(&connection_priority) {
            // MAX(priority)+1 in SQL rather than a reduce over the pool.
            let max_row = db.get(
                "SELECT MAX(priority) AS m FROM providerConnections WHERE provider = ?",
                std::slice::from_ref(&provider),
            )?;
            let max = max_row
                .and_then(|r| r.get("m").and_then(Value::as_f64))
                .unwrap_or(0.0);
            connection_priority = json_number_js(max + 1.0);
        }

        let is_active = match data.get("isActive") {
            Some(v) => v.clone(),
            None => Value::Bool(true),
        };

        let mut m = Map::new();
        m.insert("id".into(), Value::from(new_id()));
        m.insert("provider".into(), provider);
        m.insert(
            "authType".into(),
            match auth_type {
                Some(t) if !t.is_empty() => Value::from(t),
                _ => Value::from("oauth"),
            },
        );
        m.insert("name".into(), connection_name);
        m.insert("priority".into(), connection_priority);
        m.insert("isActive".into(), is_active);
        m.insert("createdAt".into(), Value::from(now_iso));
        m.insert("updatedAt".into(), Value::from(now_iso));
        for f in OPTIONAL_FIELDS {
            if let Some(v) = data.get(*f) {
                if !v.is_null() {
                    m.insert((*f).to_string(), v.clone());
                }
            }
        }
        if let Some(psd) = data.get("providerSpecificData") {
            if psd.as_object().is_some_and(|o| !o.is_empty()) {
                m.insert("providerSpecificData".into(), psd.clone());
            }
        }
        if let Some(email) = data.get("email") {
            m.insert("email".into(), email.clone());
        }
        let conn = Value::Object(m);
        upsert(db, &conn)?;
        Ok(Ok(conn))
    })?
    .map_err(ConnectionError::NameConflict)
}

fn truthy(v: Option<&Value>) -> bool {
    v.is_some_and(js_truthy)
}

/// `!!a && !!b && a === b`.
fn both_truthy_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) if js_truthy(x) && js_truthy(y) => js_same_value_zero(x, y),
        _ => false,
    }
}

/// `updateProviderConnection(id, data)` — atomic merge (the OAuth refresh-token
/// race: a refresh and a status update must not interleave read-modify-write).
pub fn update_provider_connection(
    db: &Database,
    id: &str,
    data: &Value,
    now_iso: &str,
) -> Result<Option<Value>> {
    db.transaction(|db| {
        let row = db.get(
            "SELECT * FROM providerConnections WHERE id = ?",
            &[Value::from(id)],
        )?;
        let Some(row) = row else { return Ok(None) };
        let existing = row_to_conn(Some(&row)).expect("row exists");
        let normalized = reset_health_state_on_activation(Some(&existing), data);
        let mut merged = existing.as_object().cloned().unwrap_or_default();
        js_spread(&mut merged, &normalized);
        merged.insert("updatedAt".into(), Value::from(now_iso));
        let merged = Value::Object(merged);
        upsert(db, &merged)?;
        if data.as_object().is_some_and(|o| o.contains_key("priority")) {
            let provider = existing.get("provider").cloned().unwrap_or(Value::Null);
            reorder_in_tx(db, &provider)?;
        }
        Ok(Some(merged))
    })
}

/// `deleteProviderConnection(id)` — renumbers the provider's pool afterwards.
pub fn delete_provider_connection(db: &Database, id: &str) -> Result<bool> {
    db.transaction(|db| {
        let row = db.get(
            "SELECT provider FROM providerConnections WHERE id = ?",
            &[Value::from(id)],
        )?;
        let Some(row) = row else { return Ok(false) };
        let provider = col(&row, "provider");
        db.run(
            "DELETE FROM providerConnections WHERE id = ?",
            &[Value::from(id)],
        )?;
        reorder_in_tx(db, &provider)?;
        Ok(true)
    })
}

/// `deleteProviderConnectionsByProvider(providerId)` — the pre-delete count.
pub fn delete_provider_connections_by_provider(db: &Database, provider_id: &str) -> Result<i64> {
    let before = db.get(
        "SELECT COUNT(*) AS n FROM providerConnections WHERE provider = ?",
        &[Value::from(provider_id)],
    )?;
    db.run(
        "DELETE FROM providerConnections WHERE provider = ?",
        &[Value::from(provider_id)],
    )?;
    Ok(before
        .and_then(|r| r.get("n").and_then(Value::as_i64))
        .unwrap_or(0))
}

/// `reorderProviderConnections(providerId)`.
pub fn reorder_provider_connections(db: &Database, provider_id: &str) -> Result<()> {
    db.transaction(|db| reorder_in_tx(db, &Value::from(provider_id)))
}

/// `cleanupProviderConnections()` — drop null optional fields and empty
/// `providerSpecificData`, returning how many fields were removed.
pub fn cleanup_provider_connections(db: &Database) -> Result<i64> {
    let fields_to_check: &[&str] = &[
        "displayName",
        "email",
        "globalPriority",
        "defaultModel",
        "accessToken",
        "refreshToken",
        "expiresAt",
        "tokenType",
        "scope",
        "projectId",
        "apiKey",
        "testStatus",
        "lastTested",
        "lastError",
        "lastErrorAt",
        "rateLimitedUntil",
        "expiresIn",
        "consecutiveUseCount",
    ];
    db.transaction(|db| {
        let rows = db.all("SELECT * FROM providerConnections", &[])?;
        let mut cleaned = 0i64;
        for row in rows {
            let conn = row_to_conn(Some(&row)).expect("row exists");
            let mut map = conn.as_object().cloned().unwrap_or_default();
            let mut dirty = false;
            for f in fields_to_check {
                let nullish = map.get(*f).is_none_or(Value::is_null);
                if nullish && map.contains_key(*f) {
                    map.shift_remove(*f);
                    cleaned += 1;
                    dirty = true;
                }
            }
            if map
                .get("providerSpecificData")
                .and_then(Value::as_object)
                .is_some_and(|o| o.is_empty())
            {
                map.shift_remove("providerSpecificData");
                cleaned += 1;
                dirty = true;
            }
            if dirty {
                upsert(db, &Value::Object(map))?;
            }
        }
        Ok(cleaned)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::mem_db;
    use serde_json::json;

    const T1: &str = "2026-01-01T00:00:00.000Z";
    const T2: &str = "2026-02-01T00:00:00.000Z";

    fn priorities(db: &Database, provider: &str) -> Vec<i64> {
        db.all(
            "SELECT priority FROM providerConnections WHERE provider = ? ORDER BY priority",
            &[json!(provider)],
        )
        .unwrap()
        .iter()
        .map(|r| r["priority"].as_i64().unwrap())
        .collect()
    }

    #[test]
    fn create_assigns_max_priority_plus_one_and_optional_fields() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "A", "apiKey": "k1"}),
            T1,
        )
        .unwrap();
        let b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "B"}),
            T1,
        )
        .unwrap();
        assert_eq!(a["priority"], json!(1));
        assert_eq!(b["priority"], json!(2));
        assert_eq!(a["apiKey"], json!("k1"));
        assert_eq!(a["isActive"], json!(true));
        // optional nulls are not written
        assert!(!a.as_object().unwrap().contains_key("email"));
        // data column excludes the fixed columns
        let row = db
            .get(
                "SELECT data FROM providerConnections WHERE id = ?",
                &[a["id"].clone()],
            )
            .unwrap()
            .unwrap();
        let data: Value = serde_json::from_str(row["data"].as_str().unwrap()).unwrap();
        assert_eq!(data, json!({"apiKey": "k1"}));
    }

    #[test]
    fn create_derives_oauth_name_from_email_or_account_number() {
        let db = mem_db();
        let c = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "oauth", "email": "e@x"}),
            T1,
        )
        .unwrap();
        assert_eq!(c["name"], json!("e@x"));

        let c = create_provider_connection(&db, &json!({"provider": "p", "authType": "oauth"}), T1)
            .unwrap();
        // poolSize is the count before this insert (1), so the fallback is
        // `Account ${poolSize + 1}` = "Account 2".
        assert_eq!(c["name"], json!("Account 2"));
    }

    #[test]
    fn create_reads_github_name_from_provider_specific_data() {
        let db = mem_db();
        let c = create_provider_connection(
            &db,
            &json!({"provider": "github", "authType": "oauth",
                    "providerSpecificData": {"githubLogin": "octocat"}}),
            T1,
        )
        .unwrap();
        assert_eq!(c["name"], json!("octocat"));
        assert_eq!(c["providerSpecificData"], json!({"githubLogin": "octocat"}));
    }

    #[test]
    fn apikey_dedup_merges_by_name() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K", "apiKey": "old"}),
            T1,
        )
        .unwrap();
        let b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K", "apiKey": "new"}),
            T2,
        )
        .unwrap();
        assert_eq!(b["id"], a["id"]);
        assert_eq!(b["apiKey"], json!("new"));
        assert_eq!(b["createdAt"], json!(T1));
        assert_eq!(b["updatedAt"], json!(T2));
        assert_eq!(
            get_provider_connections(&db, &ConnFilter::default())
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn apikey_dedup_conflict_error_when_overwrite_false() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K", "apiKey": "old"}),
            T1,
        )
        .unwrap();
        let err = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K",
                    "apiKey": "new", "allowOverwrite": false}),
            T2,
        )
        .unwrap_err();
        match err {
            ConnectionError::NameConflict(c) => {
                assert_eq!(c.existing_id, a["id"].as_str().unwrap());
                assert_eq!(c.existing_name, "K");
                assert_eq!(
                    c.message,
                    "A connection named \"K\" already exists for provider \"p\". \
Pass allowOverwrite: true to replace it."
                );
            }
            other => panic!("expected name conflict, got {other:?}"),
        }
        // the row is unchanged
        let row = get_provider_connection_by_id(&db, a["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(row["apiKey"], json!("old"));
    }

    #[test]
    fn oauth_dedup_by_email_and_username() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"username": "u1"}, "accessToken": "t1"}),
            T1,
        )
        .unwrap();
        // same email, different username → distinct identity
        let b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"username": "u2"}, "accessToken": "t2"}),
            T1,
        )
        .unwrap();
        assert_ne!(a["id"], b["id"]);
        // same email+username → merge
        let c = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"username": "u1"}, "accessToken": "t3"}),
            T2,
        )
        .unwrap();
        assert_eq!(c["id"], a["id"]);
        assert_eq!(c["accessToken"], json!("t3"));
    }

    #[test]
    fn codex_dedup_requires_matching_chatgpt_account_id() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "codex", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"chatgptAccountId": "ws1"}, "accessToken": "t1"}),
            T1,
        )
        .unwrap();
        // different workspace → distinct
        let b = create_provider_connection(
            &db,
            &json!({"provider": "codex", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"chatgptAccountId": "ws2"}, "accessToken": "t2"}),
            T1,
        )
        .unwrap();
        assert_ne!(a["id"], b["id"]);
        // missing workspace → distinct (never collapse onto the bare email)
        let c = create_provider_connection(
            &db,
            &json!({"provider": "codex", "authType": "oauth", "email": "e",
                    "accessToken": "t3"}),
            T1,
        )
        .unwrap();
        assert_ne!(c["id"], a["id"]);
        // matching workspace → merge
        let d = create_provider_connection(
            &db,
            &json!({"provider": "codex", "authType": "oauth", "email": "e",
                    "providerSpecificData": {"chatgptAccountId": "ws1"}, "accessToken": "t4"}),
            T2,
        )
        .unwrap();
        assert_eq!(d["id"], a["id"]);
        assert_eq!(d["accessToken"], json!("t4"));
    }

    #[test]
    fn access_token_never_dedups() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "access_token", "email": "e"}),
            T1,
        )
        .unwrap();
        let b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "access_token", "email": "e"}),
            T1,
        )
        .unwrap();
        assert_ne!(a["id"], b["id"]);
    }

    #[test]
    fn activation_resets_health_and_model_locks() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K",
                    "testStatus": "error", "errorCode": "E1", "backoffLevel": 5,
                    "rateLimitedUntil": "2027-01-01T00:00:00.000Z", "lastError": "boom"}),
            T1,
        )
        .unwrap();
        // A model lock is not in OPTIONAL_FIELDS, so it only arrives via update.
        let a = update_provider_connection(
            &db,
            a["id"].as_str().unwrap(),
            &json!({"modelLock_gpt": "2027-01-01T00:00:00.000Z"}),
            T1,
        )
        .unwrap()
        .unwrap();
        assert_eq!(a["modelLock_gpt"], json!("2027-01-01T00:00:00.000Z"));
        let updated = update_provider_connection(
            &db,
            a["id"].as_str().unwrap(),
            &json!({"testStatus": "active"}),
            T2,
        )
        .unwrap()
        .unwrap();
        assert_eq!(updated["testStatus"], json!("active"));
        assert_eq!(updated["errorCode"], json!(null));
        assert_eq!(updated["backoffLevel"], json!(0));
        assert_eq!(updated["rateLimitedUntil"], json!(null));
        // modelLock keys come from the EXISTING row → nulled
        assert!(updated.as_object().unwrap().contains_key("modelLock_gpt"));
        assert_eq!(updated["modelLock_gpt"], json!(null));
        // lastError not in patch → null
        assert_eq!(updated["lastError"], json!(null));
    }

    #[test]
    fn activation_keeps_last_error_when_patch_has_the_key() {
        let db = mem_db();
        let c = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "K",
                    "testStatus": "active", "lastError": "kept"}),
            T1,
        )
        .unwrap();
        assert_eq!(c["lastError"], json!("kept"));
        // non-activation patch leaves health fields alone
        let u = update_provider_connection(
            &db,
            c["id"].as_str().unwrap(),
            &json!({"testStatus": "error"}),
            T2,
        )
        .unwrap()
        .unwrap();
        assert_eq!(u["lastError"], json!("kept"));
    }

    #[test]
    fn connections_sort_by_priority_with_null_at_999() {
        let db = mem_db();
        // insert rows directly so a NULL priority exists
        for (id, prio) in [("a", Some(2)), ("b", None), ("c", Some(1)), ("d", Some(0))] {
            db.run(
                "INSERT INTO providerConnections(id, provider, authType, priority, isActive, data, createdAt, updatedAt)
                 VALUES(?, 'p', 'apikey', ?, 1, '{}', ?, ?)",
                &[
                    json!(id),
                    match prio { Some(p) => json!(p), None => Value::Null },
                    json!(T1),
                    json!(T1),
                ],
            )
            .unwrap();
        }
        let list = get_provider_connections(&db, &ConnFilter::default()).unwrap();
        let ids: Vec<&str> = list.iter().map(|c| c["id"].as_str().unwrap()).collect();
        // 1, 2, then 0 and null tie at 999 (stable: c=1, a=2, then b/d as stored)
        assert_eq!(ids[0], "c");
        assert_eq!(ids[1], "a");
        assert_eq!(&ids[2..], ["b", "d"]);
    }

    #[test]
    fn filter_by_provider_and_active() {
        let db = mem_db();
        create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "A"}),
            T1,
        )
        .unwrap();
        create_provider_connection(
            &db,
            &json!({"provider": "q", "authType": "apikey", "name": "B", "isActive": false}),
            T1,
        )
        .unwrap();
        assert_eq!(
            get_provider_connections(
                &db,
                &ConnFilter {
                    provider: Some("p"),
                    is_active: None
                }
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            get_provider_connections(
                &db,
                &ConnFilter {
                    provider: None,
                    is_active: Some(false)
                }
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            get_provider_connections(&db, &ConnFilter::default())
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn update_with_priority_reorders_contiguously() {
        let db = mem_db();
        let a = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "A"}),
            T1,
        )
        .unwrap();
        let _b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "B"}),
            T1,
        )
        .unwrap();
        let _c = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "C"}),
            T1,
        )
        .unwrap();
        assert_eq!(priorities(&db, "p"), [1, 2, 3]);

        // move A to priority 0 → sorts first, then renumbered 1..3
        update_provider_connection(&db, a["id"].as_str().unwrap(), &json!({"priority": 0}), T2)
            .unwrap();
        assert_eq!(priorities(&db, "p"), [1, 2, 3]);
        let list = get_provider_connections(
            &db,
            &ConnFilter {
                provider: Some("p"),
                is_active: None,
            },
        )
        .unwrap();
        assert_eq!(list[0]["id"], a["id"]);
        assert_eq!(list[0]["priority"], json!(1));
    }

    #[test]
    fn delete_reorders_and_reports() {
        let db = mem_db();
        create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "A"}),
            T1,
        )
        .unwrap();
        let b = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "B"}),
            T1,
        )
        .unwrap();
        create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "C"}),
            T1,
        )
        .unwrap();
        assert!(delete_provider_connection(&db, b["id"].as_str().unwrap()).unwrap());
        assert_eq!(priorities(&db, "p"), [1, 2]);
        assert!(!delete_provider_connection(&db, "nope").unwrap());
    }

    #[test]
    fn reorder_repairs_gaps_and_ordering() {
        let db = mem_db();
        for (id, prio) in [("a", 10), ("b", 3), ("c", 7)] {
            db.run(
                "INSERT INTO providerConnections(id, provider, authType, priority, isActive, data, createdAt, updatedAt)
                 VALUES(?, 'p', 'apikey', ?, 1, '{}', ?, ?)",
                &[json!(id), json!(prio), json!(T1), json!(T1)],
            )
            .unwrap();
        }
        reorder_provider_connections(&db, "p").unwrap();
        let rows = db
            .all(
                "SELECT id, priority FROM providerConnections ORDER BY priority",
                &[],
            )
            .unwrap();
        let got: Vec<(String, i64)> = rows
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap().to_string(),
                    r["priority"].as_i64().unwrap(),
                )
            })
            .collect();
        assert_eq!(got, [("b".into(), 1), ("c".into(), 2), ("a".into(), 3)]);
    }

    #[test]
    fn delete_by_provider_returns_pre_count() {
        let db = mem_db();
        create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "A"}),
            T1,
        )
        .unwrap();
        create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "apikey", "name": "B"}),
            T1,
        )
        .unwrap();
        create_provider_connection(
            &db,
            &json!({"provider": "q", "authType": "apikey", "name": "C"}),
            T1,
        )
        .unwrap();
        assert_eq!(
            delete_provider_connections_by_provider(&db, "p").unwrap(),
            2
        );
        assert_eq!(
            get_provider_connections(&db, &ConnFilter::default())
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            delete_provider_connections_by_provider(&db, "p").unwrap(),
            0
        );
    }

    #[test]
    fn cleanup_drops_null_fields_and_empty_provider_data() {
        let db = mem_db();
        let c = create_provider_connection(
            &db,
            &json!({"provider": "p", "authType": "oauth", "email": "e",
                    "displayName": null, "accessToken": "t", "providerSpecificData": {}}),
            T1,
        )
        .unwrap();
        assert_eq!(c["providerSpecificData"], json!(null)); // empty → not written
                                                            // Put a null displayName and an empty providerSpecificData into data by hand.
        db.run(
            "UPDATE providerConnections SET data = ? WHERE id = ?",
            &[
                json!("{\"displayName\":null,\"accessToken\":\"t\",\"providerSpecificData\":{}}"),
                c["id"].clone(),
            ],
        )
        .unwrap();
        let cleaned = cleanup_provider_connections(&db).unwrap();
        // displayName (data) + providerSpecificData (data) + email (fixed column,
        // present and non-null → kept) … plus the fixed `name`/`priority` are not
        // in the list. Here email is "e", so 2.
        assert_eq!(cleaned, 2);
        let row = get_provider_connection_by_id(&db, c["id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        assert!(!row.as_object().unwrap().contains_key("displayName"));
        assert!(!row
            .as_object()
            .unwrap()
            .contains_key("providerSpecificData"));
        assert_eq!(row["accessToken"], json!("t"));
    }

    #[test]
    fn cleanup_counts_a_null_fixed_column() {
        let db = mem_db();
        db.run(
            "INSERT INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt)
             VALUES('x', 'p', 'apikey', NULL, NULL, NULL, 1, '{}', ?, ?)",
            &[json!(T1), json!(T1)],
        )
        .unwrap();
        // Only `email` is in `fieldsToCheck`; `name`/`priority` are not, so a
        // null there is left alone (parity with the source's field list).
        let cleaned = cleanup_provider_connections(&db).unwrap();
        assert_eq!(cleaned, 1);
        // `rowToConn` always re-emits `email: null`; only the stored column matters.
        let row = db
            .get("SELECT email FROM providerConnections WHERE id = 'x'", &[])
            .unwrap()
            .unwrap();
        assert_eq!(row["email"], json!(null));
    }
}
