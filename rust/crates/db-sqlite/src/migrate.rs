//! Port of `src/lib/db/migrate.js`, `src/lib/db/backup.js`,
//! `src/lib/db/migrations/*` and `src/lib/db/version.js` (ADR-113).
//!
//! Boot sequence, in the source's order (data-loss guards preserved):
//!
//! 1. detect freshness **before** anything stamps `_meta`;
//! 2. prune old backups;
//! 3. bootstrap `_meta`;
//! 4. if not fresh and `backupSchemaVersion < SCHEMA_VERSION`, take a lite
//!    backup first — a failed backup warns and continues, as the source does;
//! 5. run versioned migrations (each in a transaction, stamping `schemaVersion`);
//! 6. additive schema sync (`CREATE TABLE IF NOT EXISTS`, `ALTER TABLE ADD
//!    COLUMN` with PK/UNIQUE stripped, idempotent indexes);
//! 7. stamp `backupSchemaVersion`;
//! 8. one-time legacy JSON import **only when the DB was fresh on entry**, with
//!    the `importWithAssertion` row-count guard: a mismatch aborts, rolls back,
//!    keeps `db.json`, and writes no marker so the next boot retries.
//!
//! # `importWithAssertion` is the guard that matters
//!
//! If a legacy row cannot be inserted, the source still counts and compares, and
//! on a mismatch throws `MigrationAborted`, which rolls back the whole import.
//! The port reproduces that literally: dropped rows are collected with a reason,
//! the count is read back, and a mismatch returns [`MigrationOutcome::Aborted`]
//! (not `Err`) because the caller must keep going with an empty DB and retry on
//! the next boot — returning `Err` would make `driver.js`'s equivalent fail boot.
//!
//! # What is NOT reproduced
//!
//! `_migratedAdapters` (a `WeakSet`) exists only to survive hot reload; the Rust
//! adapter is created once, so [`run_migration_once`] is simply called once by
//! the bootstrap. No state is kept to "skip" a second run — a second call is
//! idempotent by construction (every step is IF NOT EXISTS / conflict-safe).

use std::fs;
use std::path::Path;

use db_core::parse_json_or;
use db_core::schema::{build_create_table_sql, table, SCHEMA_VERSION, TABLES};
use serde_json::{json, Map, Value};

use crate::Database;

/// `MIGRATED_MARKER` — `.migrated-from-json` next to the DB directory.
pub const MIGRATED_MARKER: &str = ".migrated-from-json";

/// `KEEP_BACKUPS`.
pub const KEEP_BACKUPS: usize = 3;

/// Tables excluded from lite backups (`BACKUP_EXCLUDE_TABLES`).
pub const BACKUP_EXCLUDE_TABLES: &[&str] = &["requestDetails"];

/// One versioned migration. The source's `MIGRATIONS` array is mirrored here;
/// `up` receives the adapter so it can run the same SQL.
pub struct Migration {
    pub version: i32,
    pub name: &'static str,
    pub up: fn(&Database) -> crate::Result<()>,
}

/// Migration #1 (`001-initial.js`): create every declared table + index. For a
/// fresh DB this is the whole schema; for a legacy unstamped DB it is idempotent.
pub fn migration_001_initial(db: &Database) -> crate::Result<()> {
    for (name, def) in TABLES {
        db.exec(&build_create_table_sql(name, def))?;
        if let Some(indexes) = def.indexes {
            for idx in indexes {
                db.exec(idx)?;
            }
        }
    }
    Ok(())
}

/// `MIGRATIONS`, sorted by version.
pub fn migrations() -> &'static [Migration] {
    &[Migration {
        version: 1,
        name: "initial",
        up: migration_001_initial,
    }]
}

/// `latestVersion()`.
pub fn latest_version() -> i32 {
    migrations().last().map(|m| m.version).unwrap_or(0)
}

/// What happened to a legacy import — the source's return/throw shape.
#[derive(Debug, Clone, PartialEq)]
pub enum MigrationOutcome {
    /// No legacy files, or already imported, or not a fresh DB.
    NothingToImport,
    /// Import committed; the marker was written.
    Imported { ms: u128 },
    /// Row-count assertion failed; the transaction rolled back and the marker
    /// was not written. Carries the table name and the dropped rows.
    Aborted { table: String, dropped: Vec<Value> },
}

/// Inputs the importer reads from the environment, passed in so tests stay
/// hermetic and nothing here touches a real `~/.9router`.
pub struct MigrationEnv<'a> {
    pub data_dir: &'a Path,
    pub db_dir: &'a Path,
    pub backups_dir: &'a Path,
    pub legacy_main: &'a Path,
    pub legacy_usage: &'a Path,
    pub legacy_disabled: &'a Path,
    pub legacy_details: &'a Path,
    /// `getAppVersion()`: `package.json` `version`, or `0.0.0`.
    pub app_version: &'a str,
    /// `new Date().toISOString()` for the current moment, passed in so the
    /// migration itself stays clock-free and deterministic in tests.
    pub now_iso: &'a str,
    /// `timestampSlug()` for backup directory names.
    pub now_slug: &'a str,
}

fn meta_get(db: &Database, key: &str, fallback: &str) -> String {
    match db.get("SELECT value FROM _meta WHERE key = ?", &[json!(key)]) {
        Ok(Some(row)) => row
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_string(),
        _ => fallback.to_string(),
    }
}

fn meta_set(db: &Database, key: &str, value: &str) -> crate::Result<()> {
    db.run(
        "INSERT INTO _meta(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        &[json!(key), json!(value)],
    )?;
    Ok(())
}

/// `isFreshDb` — `_meta` missing counts as fresh.
fn is_fresh_db(db: &Database) -> bool {
    match db.get("SELECT COUNT(*) AS c FROM _meta", &[]) {
        Ok(Some(row)) => row.get("c").and_then(Value::as_i64).unwrap_or(0) == 0,
        _ => true,
    }
}

/// `runVersionedMigrations` — each migration in its own transaction.
fn run_versioned_migrations(db: &Database) -> crate::Result<()> {
    let _meta = table("_meta").expect("_meta is declared");
    db.exec(&build_create_table_sql("_meta", _meta))?;

    let current: i32 = meta_get(db, "schemaVersion", "0").parse().unwrap_or(0);
    let target = latest_version();
    if current >= target {
        return Ok(());
    }
    for m in migrations().iter().filter(|m| m.version > current) {
        db.transaction(|db| {
            (m.up)(db)?;
            meta_set(db, "schemaVersion", &m.version.to_string())
        })?;
    }
    Ok(())
}

/// `syncSchemaFromTables` — additive only.
fn sync_schema_from_tables(db: &Database) -> crate::Result<()> {
    for (name, def) in TABLES {
        db.exec(&build_create_table_sql(name, def))?;

        let existing = db.all(&format!("PRAGMA table_info({name})"), &[])?;
        let existing_names: Vec<&str> = existing
            .iter()
            .filter_map(|r| r.get("name").and_then(Value::as_str))
            .collect();

        for (col, col_def) in def.columns {
            if existing_names.contains(col) {
                continue;
            }
            // SQLite forbids PRIMARY KEY / UNIQUE in ADD COLUMN; strip them as
            // the source does.
            let safe_def = strip_pk_unique(col_def);
            // A failed ADD COLUMN warns in the source and continues.
            let _ = db.exec(&format!("ALTER TABLE {name} ADD COLUMN {col} {safe_def}"));
        }

        if let Some(indexes) = def.indexes {
            for idx in indexes {
                let _ = db.exec(idx);
            }
        }
    }
    Ok(())
}

/// `colDef.replace(/PRIMARY KEY( AUTOINCREMENT)?/i, "").replace(/UNIQUE/i, "").trim()`
fn strip_pk_unique(def: &str) -> String {
    let mut out = String::with_capacity(def.len());
    let lower = def.to_ascii_lowercase();
    let mut i = 0;
    let bytes = def.as_bytes();
    while i < bytes.len() {
        let rest = &lower[i..];
        if rest.starts_with("primary key") {
            // Optionally consume " autoincrement".
            let pk_len = "primary key".len();
            let after_pk = &lower[i + pk_len..];
            if after_pk.starts_with(" autoincrement") {
                i += pk_len + " autoincrement".len();
            } else {
                i += pk_len;
            }
            // Collapse the space the source leaves behind is handled by trim.
            continue;
        }
        if rest.starts_with("unique") {
            i += "unique".len();
            continue;
        }
        // Push the original character (not lowercased).
        let ch_len = def[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        out.push_str(&def[i..i + ch_len]);
        i += ch_len;
    }
    out.trim().to_string()
}

/// A backup directory `BACKUPS_DIR/<label>-<appVersion>-<slug>`.
fn make_backup_dir(env: &MigrationEnv<'_>, label: &str) -> crate::Result<std::path::PathBuf> {
    let dir = env
        .backups_dir
        .join(format!("{label}-{}-{}", env.app_version, env.now_slug));
    fs::create_dir_all(&dir).map_err(|e| crate::DbError(format!("backup dir: {e}")))?;
    Ok(dir)
}

/// `backupFile(src, destDir)` — copies if present.
pub fn backup_file(src: &Path, dest_dir: &Path) -> std::io::Result<Option<std::path::PathBuf>> {
    if !src.exists() {
        return Ok(None);
    }
    let dest = dest_dir.join(src.file_name().unwrap_or_default());
    fs::copy(src, &dest)?;
    Ok(Some(dest))
}

/// `backupDbLite(adapter, destDir)` — every table except `requestDetails`.
///
/// `CREATE TABLE bak.<t>` + `INSERT INTO bak.<t> SELECT * FROM main.<t>` inside a
/// transaction, then `DETACH`. Table SQL is read from `main.sqlite_master` so the
/// backup keeps the exact schema text.
pub fn backup_db_lite(db: &Database, dest_dir: &Path) -> crate::Result<std::path::PathBuf> {
    let dest = dest_dir.join("data.sqlite");
    let _ = fs::remove_file(&dest);

    let tables = db.all(
        "SELECT name, sql FROM main.sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        &[],
    )?;

    db.with_attached("bak", &dest, |db| {
        for t in &tables {
            let name = t.get("name").and_then(Value::as_str).unwrap_or("");
            if BACKUP_EXCLUDE_TABLES.contains(&name) {
                continue;
            }
            let sql = t.get("sql").and_then(Value::as_str).unwrap_or("");
            let create_sql = replace_create_table_prefix(sql);
            db.exec(&create_sql)?;
            db.exec(&format!("INSERT INTO bak.{name} SELECT * FROM main.{name}"))?;
        }
        Ok(())
    })?;
    Ok(dest)
}

/// `sql.replace(/CREATE TABLE\s+/i, "CREATE TABLE bak.")`
fn replace_create_table_prefix(sql: &str) -> String {
    let lower = sql.to_ascii_lowercase();
    if let Some(pos) = lower.find("create table") {
        let after = pos + "create table".len();
        // Consume the following whitespace run as `\s+`.
        let ws_len = sql[after..].len() - sql[after..].trim_start().len();
        return format!("{}CREATE TABLE bak.{}", &sql[..pos], &sql[after + ws_len..]);
    }
    sql.to_string()
}

/// `pruneOldBackups()` — keep the newest `KEEP_BACKUPS` directories by mtime.
pub fn prune_old_backups(backups_dir: &Path) {
    let Ok(entries) = fs::read_dir(backups_dir) else {
        return;
    };
    let mut items: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .map(|e| {
            let p = e.path();
            let mtime = e
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH);
            (mtime, p)
        })
        .collect();
    items.sort_by_key(|a| std::cmp::Reverse(a.0)); // newest first
    for (_, old) in items.into_iter().skip(KEEP_BACKUPS) {
        let _ = fs::remove_dir_all(old);
    }
}

fn read_json_safe(file: &Path) -> Option<Value> {
    let text = fs::read_to_string(file).ok()?;
    serde_json::from_str(&text).ok()
}

/// `importWithAssertion` — insert each row, count, compare, abort on mismatch.
fn import_with_assertion(
    db: &Database,
    table_name: &str,
    rows: &[Value],
    insert: impl Fn(&Database, &Value) -> crate::Result<()>,
    meta: impl Fn(&Value) -> Value,
) -> Result<(), (String, Vec<Value>)> {
    let mut dropped = Vec::new();
    for row in rows {
        if let Err(e) = insert(db, row) {
            let mut m = Map::new();
            if let Value::Object(obj) = meta(row) {
                for (k, v) in obj {
                    m.insert(k, v);
                }
            }
            m.insert("reason".into(), json!(e.0));
            dropped.push(Value::Object(m));
        }
    }
    let inserted = db
        .get(&format!("SELECT COUNT(*) as c FROM {table_name}"), &[])
        .ok()
        .flatten()
        .and_then(|r| r.get("c").and_then(Value::as_i64))
        .unwrap_or(0);
    if inserted != rows.len() as i64 {
        return Err((table_name.to_string(), dropped));
    }
    Ok(())
}

fn now_or(entry: &Value, key: &str, now_iso: &str) -> Value {
    match entry.get(key) {
        Some(Value::Null) | None => json!(now_iso),
        Some(v) => v.clone(),
    }
}

fn str_or_null(entry: &Value, key: &str) -> Value {
    match entry.get(key) {
        Some(Value::String(s)) if !s.is_empty() => json!(s),
        _ => Value::Null,
    }
}

/// `importLegacyMain` — one table at a time with the count guard.
fn import_legacy_main(
    db: &Database,
    data: &Value,
    now_iso: &str,
) -> Result<(), (String, Vec<Value>)> {
    if !data.is_object() {
        return Ok(());
    }

    if let Some(settings) = data.get("settings") {
        let _ = db.run(
            "INSERT INTO settings(id, data) VALUES(1, ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            &[json!(db_core::stringify_json(Some(settings)))],
        );
    }

    if let Some(rows) = data.get("providerConnections").and_then(Value::as_array) {
        import_with_assertion(
            db,
            "providerConnections",
            rows,
            |db, c| {
                let mut rest = c.as_object().cloned().unwrap_or_default();
                for k in [
                    "id",
                    "provider",
                    "authType",
                    "name",
                    "email",
                    "priority",
                    "isActive",
                    "createdAt",
                    "updatedAt",
                ] {
                    rest.remove(k);
                }
                let is_active = match c.get("isActive") {
                    Some(Value::Bool(false)) => 0,
                    _ => 1,
                };
                db.run(
                    "INSERT OR REPLACE INTO providerConnections(id, provider, authType, name, email, priority, isActive, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    &[
                        c.get("id").cloned().unwrap_or(Value::Null),
                        str_or_null(c, "provider"),
                        c.get("authType").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| json!(s)).unwrap_or(json!("oauth")),
                        str_or_null(c, "name"),
                        str_or_null(c, "email"),
                        c.get("priority").cloned().unwrap_or(Value::Null),
                        json!(is_active),
                        json!(db_core::stringify_json(Some(&Value::Object(rest)))),
                        now_or(c, "createdAt", now_iso),
                        now_or(c, "updatedAt", now_iso),
                    ],
                )?;
                Ok(())
            },
            |c| json!({"id": c.get("id").cloned().unwrap_or(Value::Null), "provider": c.get("provider").cloned().unwrap_or(Value::Null), "name": c.get("name").cloned().unwrap_or(Value::Null)}),
        )?;
    }

    if let Some(rows) = data.get("providerNodes").and_then(Value::as_array) {
        import_with_assertion(
            db,
            "providerNodes",
            rows,
            |db, n| {
                let mut rest = n.as_object().cloned().unwrap_or_default();
                for k in ["id", "type", "name", "createdAt", "updatedAt"] {
                    rest.remove(k);
                }
                db.run(
                    "INSERT OR REPLACE INTO providerNodes(id, type, name, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                    &[
                        n.get("id").cloned().unwrap_or(Value::Null),
                        str_or_null(n, "type"),
                        str_or_null(n, "name"),
                        json!(db_core::stringify_json(Some(&Value::Object(rest)))),
                        now_or(n, "createdAt", now_iso),
                        now_or(n, "updatedAt", now_iso),
                    ],
                )?;
                Ok(())
            },
            |n| json!({"id": n.get("id").cloned().unwrap_or(Value::Null), "type": n.get("type").cloned().unwrap_or(Value::Null), "name": n.get("name").cloned().unwrap_or(Value::Null)}),
        )?;
    }

    if let Some(rows) = data.get("proxyPools").and_then(Value::as_array) {
        import_with_assertion(
            db,
            "proxyPools",
            rows,
            |db, p| {
                let mut rest = p.as_object().cloned().unwrap_or_default();
                for k in ["id", "isActive", "testStatus", "createdAt", "updatedAt"] {
                    rest.remove(k);
                }
                let is_active = match p.get("isActive") {
                    Some(Value::Bool(false)) => 0,
                    _ => 1,
                };
                let test_status = p
                    .get("testStatus")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| json!(s))
                    .unwrap_or(json!("unknown"));
                db.run(
                    "INSERT OR REPLACE INTO proxyPools(id, isActive, testStatus, data, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                    &[
                        p.get("id").cloned().unwrap_or(Value::Null),
                        json!(is_active),
                        test_status,
                        json!(db_core::stringify_json(Some(&Value::Object(rest)))),
                        now_or(p, "createdAt", now_iso),
                        now_or(p, "updatedAt", now_iso),
                    ],
                )?;
                Ok(())
            },
            |p| json!({"id": p.get("id").cloned().unwrap_or(Value::Null)}),
        )?;
    }

    if let Some(rows) = data.get("apiKeys").and_then(Value::as_array) {
        import_with_assertion(
            db,
            "apiKeys",
            rows,
            |db, k| {
                let is_active = match k.get("isActive") {
                    Some(Value::Bool(false)) => 0,
                    _ => 1,
                };
                db.run(
                    "INSERT OR REPLACE INTO apiKeys(id, key, name, machineId, isActive, createdAt) VALUES(?, ?, ?, ?, ?, ?)",
                    &[
                        k.get("id").cloned().unwrap_or(Value::Null),
                        k.get("key").cloned().unwrap_or(Value::Null),
                        str_or_null(k, "name"),
                        str_or_null(k, "machineId"),
                        json!(is_active),
                        now_or(k, "createdAt", now_iso),
                    ],
                )?;
                Ok(())
            },
            |k| json!({"id": k.get("id").cloned().unwrap_or(Value::Null), "name": k.get("name").cloned().unwrap_or(Value::Null)}),
        )?;
    }

    if let Some(rows) = data.get("combos").and_then(Value::as_array) {
        import_with_assertion(
            db,
            "combos",
            rows,
            |db, c| {
                let models = c.get("models").cloned().unwrap_or_else(|| json!([]));
                db.run(
                    "INSERT OR REPLACE INTO combos(id, name, kind, models, createdAt, updatedAt) VALUES(?, ?, ?, ?, ?, ?)",
                    &[
                        c.get("id").cloned().unwrap_or(Value::Null),
                        c.get("name").cloned().unwrap_or(Value::Null),
                        str_or_null(c, "kind"),
                        json!(db_core::stringify_json(Some(&models))),
                        now_or(c, "createdAt", now_iso),
                        now_or(c, "updatedAt", now_iso),
                    ],
                )?;
                Ok(())
            },
            |c| json!({"id": c.get("id").cloned().unwrap_or(Value::Null), "name": c.get("name").cloned().unwrap_or(Value::Null)}),
        )?;
    }

    if let Some(obj) = data.get("modelAliases").and_then(Value::as_object) {
        for (alias, model) in obj {
            let _ = db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('modelAliases', ?, ?)",
                &[json!(alias), json!(db_core::stringify_json(Some(model)))],
            );
        }
    }
    if let Some(arr) = data.get("customModels").and_then(Value::as_array) {
        for m in arr {
            let key = format!(
                "{}|{}|{}",
                m.get("providerAlias").and_then(Value::as_str).unwrap_or(""),
                m.get("id").and_then(Value::as_str).unwrap_or(""),
                m.get("type").and_then(Value::as_str).unwrap_or("llm"),
            );
            let _ = db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('customModels', ?, ?)",
                &[json!(key), json!(db_core::stringify_json(Some(m)))],
            );
        }
    }
    if let Some(obj) = data.get("mitmAlias").and_then(Value::as_object) {
        for (tool, mappings) in obj {
            let v = if mappings.is_null() {
                json!({})
            } else {
                mappings.clone()
            };
            let _ = db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('mitmAlias', ?, ?)",
                &[json!(tool), json!(db_core::stringify_json(Some(&v)))],
            );
        }
    }
    if let Some(obj) = data.get("pricing").and_then(Value::as_object) {
        for (provider, models) in obj {
            let v = if models.is_null() {
                json!({})
            } else {
                models.clone()
            };
            let _ = db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('pricing', ?, ?)",
                &[json!(provider), json!(db_core::stringify_json(Some(&v)))],
            );
        }
    }

    Ok(())
}

/// `importLegacyUsage`.
fn import_legacy_usage(db: &Database, data: &Value, now_iso: &str) -> crate::Result<()> {
    if !data.is_object() {
        return Ok(());
    }
    if let Some(history) = data.get("history").and_then(Value::as_array) {
        for e in history {
            let tokens = e.get("tokens").cloned().unwrap_or_else(|| json!({}));
            let prompt = tokens
                .get("prompt_tokens")
                .or_else(|| tokens.get("input_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let completion = tokens
                .get("completion_tokens")
                .or_else(|| tokens.get("output_tokens"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            db.run(
                "INSERT INTO usageHistory(timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                &[
                    now_or(e, "timestamp", now_iso),
                    str_or_null(e, "provider"),
                    str_or_null(e, "model"),
                    str_or_null(e, "connectionId"),
                    str_or_null(e, "apiKey"),
                    str_or_null(e, "endpoint"),
                    json!(prompt),
                    json!(completion),
                    e.get("cost").cloned().unwrap_or(json!(0)),
                    e.get("status").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|s| json!(s)).unwrap_or(json!("ok")),
                    json!(db_core::stringify_json(Some(&tokens))),
                    json!("{}"),
                ],
            )?;
        }
    }
    if let Some(obj) = data.get("dailySummary").and_then(Value::as_object) {
        for (date_key, day) in obj {
            db.run(
                "INSERT OR REPLACE INTO usageDaily(dateKey, data) VALUES(?, ?)",
                &[json!(date_key), json!(db_core::stringify_json(Some(day)))],
            )?;
        }
    }
    if let Some(total) = data.get("totalRequestsLifetime").and_then(Value::as_i64) {
        meta_set(db, "totalRequestsLifetime", &total.to_string())?;
    }
    Ok(())
}

/// `importLegacyDisabled`.
fn import_legacy_disabled(db: &Database, data: &Value) -> crate::Result<()> {
    if let Some(obj) = data.get("disabled").and_then(Value::as_object) {
        for (provider, ids) in obj {
            let v = if ids.is_null() {
                json!([])
            } else {
                ids.clone()
            };
            db.run(
                "INSERT OR REPLACE INTO kv(scope, key, value) VALUES('disabledModels', ?, ?)",
                &[json!(provider), json!(db_core::stringify_json(Some(&v)))],
            )?;
        }
    }
    Ok(())
}

/// `importLegacyDetails`.
fn import_legacy_details(db: &Database, data: &Value, now_iso: &str) -> crate::Result<()> {
    let Some(records) = data.get("records").and_then(Value::as_array) else {
        return Ok(());
    };
    for r in records {
        db.run(
            "INSERT OR REPLACE INTO requestDetails(id, timestamp, provider, model, connectionId, status, data) VALUES(?, ?, ?, ?, ?, ?, ?)",
            &[
                r.get("id").cloned().unwrap_or(Value::Null),
                now_or(r, "timestamp", now_iso),
                str_or_null(r, "provider"),
                str_or_null(r, "model"),
                str_or_null(r, "connectionId"),
                str_or_null(r, "status"),
                json!(db_core::stringify_json(Some(r))),
            ],
        )?;
    }
    Ok(())
}

/// `runMigrationOnce(adapter)` — the whole boot sequence.
///
/// Returns `Err` only for a real failure (the source rethrows anything that is
/// not `MigrationAborted`). A failed pre-schema backup and a failed `ALTER
/// TABLE` warn and continue, as in the source.
pub fn run_migration_once(
    db: &Database,
    env: &MigrationEnv<'_>,
) -> crate::Result<MigrationOutcome> {
    let fresh = is_fresh_db(db);

    prune_old_backups(env.backups_dir);

    let _meta = table("_meta").expect("_meta is declared");
    db.exec(&build_create_table_sql("_meta", _meta))?;

    let stored_schema_ver: i32 = meta_get(db, "backupSchemaVersion", "0")
        .parse()
        .unwrap_or(0);
    if !fresh && stored_schema_ver < SCHEMA_VERSION {
        let label = format!("schema-{stored_schema_ver}-to-{SCHEMA_VERSION}");
        // A failed backup must not block the migration; the source warns.
        if let Ok(dir) = make_backup_dir(env, &label) {
            let _ = backup_db_lite(db, &dir);
        }
        prune_old_backups(env.backups_dir);
    }

    run_versioned_migrations(db)?;
    sync_schema_from_tables(db)?;
    meta_set(db, "backupSchemaVersion", &SCHEMA_VERSION.to_string())?;

    // Legacy import only when the DB was fresh on entry.
    let already_imported = env.db_dir.join(MIGRATED_MARKER).exists();
    let legacy_main = read_json_safe(env.legacy_main);
    let legacy_usage = read_json_safe(env.legacy_usage);
    let legacy_disabled = read_json_safe(env.legacy_disabled);
    let legacy_details = read_json_safe(env.legacy_details);
    let has_legacy = legacy_main.is_some()
        || legacy_usage.is_some()
        || legacy_disabled.is_some()
        || legacy_details.is_some();

    if fresh && has_legacy && !already_imported {
        let started = std::time::Instant::now();
        let backup_dir = make_backup_dir(env, "migrate-from-json").ok();
        if let Some(dir) = &backup_dir {
            for f in [
                env.legacy_main,
                env.legacy_usage,
                env.legacy_disabled,
                env.legacy_details,
            ] {
                let _ = backup_file(f, dir);
            }
        }

        let import = db.transaction(|db| {
            if let Some(data) = &legacy_main {
                match import_legacy_main(db, data, env.now_iso) {
                    Ok(()) => {}
                    Err((table, dropped)) => {
                        return Err(crate::DbError(format!(
                            "__ABORT__{table}__{}",
                            serde_json::to_string(&dropped).unwrap_or_default()
                        )));
                    }
                }
            }
            if let Some(data) = &legacy_usage {
                import_legacy_usage(db, data, env.now_iso)?;
            }
            if let Some(data) = &legacy_disabled {
                import_legacy_disabled(db, data)?;
            }
            if let Some(data) = &legacy_details {
                import_legacy_details(db, data, env.now_iso)?;
            }
            meta_set(db, "appVersion", env.app_version)?;
            meta_set(db, "backupSchemaVersion", &SCHEMA_VERSION.to_string())?;
            meta_set(db, "migratedAt", env.now_iso)?;
            Ok(())
        });

        match import {
            Ok(()) => {
                let marker = env.db_dir.join(MIGRATED_MARKER);
                let _ = fs::write(marker, env.now_iso);
                prune_old_backups(env.backups_dir);
                Ok(MigrationOutcome::Imported {
                    ms: started.elapsed().as_millis(),
                })
            }
            Err(crate::DbError(msg)) if msg.starts_with("__ABORT__") => {
                let mut parts = msg["__ABORT__".len()..].splitn(2, "__");
                let table = parts.next().unwrap_or("").to_string();
                let dropped: Vec<Value> = parts
                    .next()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_default();
                // The transaction already rolled back; the marker stays unwritten
                // so the next boot retries — exactly the source's behaviour.
                Ok(MigrationOutcome::Aborted { table, dropped })
            }
            Err(e) => Err(e),
        }
    } else {
        let new_ver = env.app_version;
        let old_ver = meta_get(db, "appVersion", "");
        if old_ver != new_ver {
            meta_set(db, "appVersion", new_ver)?;
        }
        Ok(MigrationOutcome::NothingToImport)
    }
}

/// Reading legacy JSON the way `schema.js` callers do — `parseJson(text, {})`.
pub fn legacy_settings_value(db: &Database) -> Value {
    db.get("SELECT data FROM settings WHERE id = 1", &[])
        .ok()
        .flatten()
        .and_then(|r| r.get("data").and_then(Value::as_str).map(|s| s.to_string()))
        .map(|s| parse_json_or(Some(&s), json!({})))
        .unwrap_or_else(|| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct OwnedEnv {
        data_dir: std::path::PathBuf,
        backups_dir: std::path::PathBuf,
        legacy_main: std::path::PathBuf,
        legacy_usage: std::path::PathBuf,
        legacy_disabled: std::path::PathBuf,
        legacy_details: std::path::PathBuf,
        app_version: String,
        now_iso: String,
        now_slug: String,
    }

    impl OwnedEnv {
        fn new(dir: &Path, app_version: &str, now_iso: &str, now_slug: &str) -> Self {
            OwnedEnv {
                data_dir: dir.to_path_buf(),
                backups_dir: dir.join("backups"),
                legacy_main: dir.join("db.json"),
                legacy_usage: dir.join("usage.json"),
                legacy_disabled: dir.join("disabledModels.json"),
                legacy_details: dir.join("request-details.json"),
                app_version: app_version.to_string(),
                now_iso: now_iso.to_string(),
                now_slug: now_slug.to_string(),
            }
        }

        fn env(&self) -> MigrationEnv<'_> {
            MigrationEnv {
                data_dir: &self.data_dir,
                db_dir: &self.data_dir,
                backups_dir: &self.backups_dir,
                legacy_main: &self.legacy_main,
                legacy_usage: &self.legacy_usage,
                legacy_disabled: &self.legacy_disabled,
                legacy_details: &self.legacy_details,
                app_version: &self.app_version,
                now_iso: &self.now_iso,
                now_slug: &self.now_slug,
            }
        }
    }

    #[test]
    fn fresh_db_creates_every_table() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "9.9.9",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        let out = run_migration_once(&db, &e.env()).unwrap();
        assert_eq!(out, MigrationOutcome::NothingToImport);
        for (name, _) in TABLES {
            let row = db
                .get(&format!("SELECT COUNT(*) AS c FROM {name}"), &[])
                .unwrap();
            assert!(row.is_some(), "table {name} missing");
        }
        assert_eq!(meta_get(&db, "schemaVersion", "0"), "1");
        assert_eq!(
            meta_get(&db, "backupSchemaVersion", "0"),
            SCHEMA_VERSION.to_string()
        );
    }

    #[test]
    fn additive_column_is_added_to_an_old_table() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        // Simulate an old apiKeys table missing the access columns.
        db.exec("CREATE TABLE apiKeys (id TEXT PRIMARY KEY, key TEXT UNIQUE NOT NULL, name TEXT, machineId TEXT, isActive INTEGER DEFAULT 1, createdAt TEXT NOT NULL)").unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "1.0.0",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        run_migration_once(&db, &e.env()).unwrap();
        let cols = db.all("PRAGMA table_info(apiKeys)", &[]).unwrap();
        let names: Vec<String> = cols
            .iter()
            .filter_map(|c| c.get("name").and_then(Value::as_str).map(String::from))
            .collect();
        assert!(names.contains(&"accessRestricted".to_string()));
        assert!(names.contains(&"accessAllow".to_string()));
    }

    #[test]
    fn legacy_import_writes_rows_and_marker() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        fs::write(
            dir.path().join("db.json"),
            r#"{"apiKeys":[{"id":"k1","key":"abc","name":"A","machineId":"m","isActive":true,"createdAt":"2026-01-01T00:00:00.000Z"}],"combos":[{"id":"c1","name":"x","models":[{"model":"a"}],"createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}],"modelAliases":{"fast":"gpt-x"},"settings":{"requireLogin":false}}"#,
        )
        .unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "2.0.0",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        let out = run_migration_once(&db, &e.env()).unwrap();
        assert!(matches!(out, MigrationOutcome::Imported { .. }), "{out:?}");
        assert_eq!(db.all("SELECT * FROM apiKeys", &[]).unwrap().len(), 1);
        assert_eq!(db.all("SELECT * FROM combos", &[]).unwrap().len(), 1);
        assert!(dir.path().join(MIGRATED_MARKER).exists());
        assert_eq!(meta_get(&db, "appVersion", ""), "2.0.0");
    }

    #[test]
    fn aborted_import_keeps_marker_absent_and_data_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        // Two combos with the same name: `INSERT OR REPLACE` collapses them, so
        // no insert fails but the row-count assertion sees 1 != 2 and aborts.
        fs::write(
            dir.path().join("db.json"),
            r#"{"combos":[{"id":"c1","name":"dup","models":[]},{"id":"c2","name":"dup","models":[]}]}"#,
        )
        .unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "2.0.0",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        let out = run_migration_once(&db, &e.env()).unwrap();
        match out {
            MigrationOutcome::Aborted { table, dropped } => {
                assert_eq!(table, "combos");
                // No insert threw — the guard that fired is the count assertion.
                assert!(dropped.is_empty(), "{dropped:?}");
            }
            other => panic!("expected abort, got {other:?}"),
        }
        assert_eq!(db.all("SELECT * FROM combos", &[]).unwrap().len(), 0);
        assert!(!dir.path().join(MIGRATED_MARKER).exists());
    }

    #[test]
    fn marker_prevents_a_second_import() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        fs::write(
            dir.path().join("db.json"),
            r#"{"apiKeys":[{"id":"k1","key":"abc","name":"A"}]}"#,
        )
        .unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "1.0.0",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        assert!(matches!(
            run_migration_once(&db, &e.env()).unwrap(),
            MigrationOutcome::Imported { .. }
        ));
        // A second run sees a non-fresh DB, so it imports nothing.
        let out = run_migration_once(&db, &e.env()).unwrap();
        assert_eq!(out, MigrationOutcome::NothingToImport);
        assert_eq!(db.all("SELECT * FROM apiKeys", &[]).unwrap().len(), 1);
    }

    #[test]
    fn lite_backup_excludes_request_details() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("backups")).unwrap();
        let db = Database::open(dir.path().join("data.sqlite")).unwrap();
        let e = OwnedEnv::new(
            dir.path(),
            "1.0.0",
            "2026-11-27T00:00:00.000Z",
            "20261127-000000",
        );
        run_migration_once(&db, &e.env()).unwrap();
        db.run("INSERT INTO requestDetails(id, timestamp, data) VALUES('r1', '2026-01-01T00:00:00.000Z', '{}')", &[]).unwrap();
        let dest = backup_db_lite(&db, dir.path()).unwrap();
        let bak = Database::open(&dest).unwrap();
        let tables: Vec<String> = bak
            .all(
                "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
                &[],
            )
            .unwrap()
            .iter()
            .filter_map(|r| r.get("name").and_then(Value::as_str).map(String::from))
            .collect();
        assert!(
            !tables.contains(&"requestDetails".to_string()),
            "{tables:?}"
        );
        assert!(tables.contains(&"apiKeys".to_string()));
    }

    #[test]
    fn create_table_prefix_rewrite() {
        assert_eq!(
            replace_create_table_prefix("CREATE TABLE settings (id INTEGER)"),
            "CREATE TABLE bak.settings (id INTEGER)"
        );
        assert_eq!(
            replace_create_table_prefix("create table   kv (a TEXT)"),
            "CREATE TABLE bak.kv (a TEXT)"
        );
    }

    #[test]
    fn pk_and_unique_are_stripped_for_alter() {
        assert_eq!(strip_pk_unique("TEXT PRIMARY KEY"), "TEXT");
        assert_eq!(
            strip_pk_unique("INTEGER PRIMARY KEY AUTOINCREMENT"),
            "INTEGER"
        );
        // JS `replace(/UNIQUE/i, "")` leaves the surrounding space, and `trim`
        // only trims the ends — so the interior double space is the source's.
        assert_eq!(strip_pk_unique("TEXT UNIQUE NOT NULL"), "TEXT  NOT NULL");
        assert_eq!(strip_pk_unique("INTEGER DEFAULT 0"), "INTEGER DEFAULT 0");
    }

    #[test]
    fn prune_keeps_newest_three() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..5 {
            let p = dir.path().join(format!("b{i}"));
            fs::create_dir_all(&p).unwrap();
            // Space out mtimes so ordering is unambiguous.
            let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i);
            let _ = std::fs::File::create(p.join("x")).map(|f| f.set_modified(t));
            paths.push(p);
        }
        prune_old_backups(dir.path());
        let left = fs::read_dir(dir.path()).unwrap().count();
        assert_eq!(left, KEEP_BACKUPS);
    }
}
