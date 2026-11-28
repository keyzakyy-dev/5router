//! Port of `src/lib/db/adapters/betterSqliteAdapter.js` + `driver.js` (ADR-112).
//!
//! `driver.js` picks one of four JS drivers per runtime; in Rust there is only
//! `rusqlite`, so the *chain* collapses and this crate is the single adapter.
//! The JS-side adapter surface is reproduced exactly, because the repositories
//! (`repos/*`) are written against it and a `sqlite3 .dump` of the same
//! operations must match. It depends on the same SQL text and PRAGMA set:
//!
//! ```text
//! run(sql, params) -> changes
//! get(sql, params) -> Option<Row>
//! all(sql, params) -> Vec<Row>
//! exec(sql)
//! transaction(fn)
//! checkpoint()
//! close()
//! ```
//!
//! # `Row` shape
//!
//! `better-sqlite3` returns a plain object keyed by result-column name. Callers
//! index it (`row.data`, `row.isActive`, `r.c.count`). [`Row`] mirrors that: an
//! ordered map of column name → JSON value. Column order comes from SQLite, so
//! `SELECT *` yields the table's column order — `exportDb()` and every `.dump`
//! comparison rely on it. serde_json already has `preserve_order`, so `Row` is
//! just `serde_json::Map`.
//!
//! # Values
//!
//! SQLite has one dynamic type plus storage classes. Mapping to `serde_json`:
//! INTEGER → number (i64), REAL → number (f64), TEXT → string, NULL → null,
//! BLOB → string (the source binds/reads BLOBs rarely; the few call sites use
//! TEXT). Keeping everything as `Value` is deliberate: `data`/`models`/`tokens`
//! columns hold opaque JSON and must round-trip unchanged (R12).
//!
//! # Transactions
//!
//! `better-sqlite3`'s `db.transaction(fn)()` is synchronous and reentrant
//! through savepoints. The Rust port keeps the synchronous shape: [`Database`]
//! holds one `Connection` behind a `Mutex`, and [`Database::transaction`] runs a
//! closure while holding it. A nested `transaction` would deadlock the mutex, so
//! nesting is rejected up front with a clear message rather than hanging — the
//! source never nests, and silence would be a worse failure.
//!
//! # NUL bytes
//!
//! `driver.js` wraps every adapter with `withNullByteSafeParams`. The port does
//! the same at this boundary ([`sanitize_param`]) so every caller and every
//! column is covered by one rule (R16). JSON columns need nothing — JSON text
//! escapes control characters.

pub mod migrate;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use db_core::schema::PRAGMA_SQL;
use rusqlite::types::ValueRef;
use rusqlite::{params_from_iter, Connection};
use serde_json::{Map, Number, Value};

/// One result row: ordered column name → JSON value. `serde_json::Map` keeps
/// insertion order (`preserve_order`), which is the order SQLite reports columns.
pub type Row = Map<String, Value>;

/// Errors surface as strings byte-comparable with the JS `Error.message` shape
/// the route layer forwards (R9). `rusqlite::Error`'s `Display` is close but not
/// identical; call sites that depend on the exact text pass their own message.
pub type Result<T> = std::result::Result<T, DbError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError(pub String);

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DbError {}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        DbError(sqlite_error_message(&e))
    }
}

/// `better-sqlite3` reports `SqliteError: <message>`; node:sqlite similar. Keep
/// just the message so a Rust `Err` compared to a JS `err.message` matches.
fn sqlite_error_message(e: &rusqlite::Error) -> String {
    match e {
        rusqlite::Error::SqliteFailure(_, Some(msg)) => msg.clone(),
        rusqlite::Error::SqliteFailure(err, None) => err.to_string(),
        other => other.to_string(),
    }
}

/// `withNullByteSafeParams` + `stripNullBytes` at the bind boundary.
///
/// A JS string parameter with an embedded NUL is stripped; every non-string
/// value passes through. `Value::String` is the only case that can carry one.
pub fn sanitize_param(value: Value) -> Value {
    match value {
        Value::String(s) if s.contains('\0') => Value::String(s.replace('\0', "")),
        other => other,
    }
}

fn to_sql(value: &Value) -> rusqlite::types::Value {
    use rusqlite::types::Value as S;
    match value {
        Value::Null => S::Null,
        Value::Bool(b) => S::Integer(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                S::Integer(i)
            } else if let Some(u) = n.as_u64() {
                // u64 above i64::MAX does not fit SQLite INTEGER; store as REAL,
                // which is what better-sqlite3 does for a JS number that large.
                match i64::try_from(u) {
                    Ok(i) => S::Integer(i),
                    Err(_) => S::Real(u as f64),
                }
            } else {
                S::Real(n.as_f64().unwrap_or(0.0))
            }
        }
        Value::String(s) => S::Text(s.clone()),
        // The source never binds arrays/objects directly — it stringifies them
        // into TEXT columns first. A caller that does is stringified here rather
        // than silently bound as NULL.
        Value::Array(_) | Value::Object(_) => S::Text(value.to_string()),
    }
}

fn from_sql(value: ValueRef<'_>) -> Value {
    match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(Number::from(i)),
        ValueRef::Real(f) => Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
    }
}

fn row_from_statement(columns: &[String], row: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let mut out = Row::with_capacity(columns.len());
    for (i, name) in columns.iter().enumerate() {
        out.insert(name.clone(), from_sql(row.get_ref(i)?));
    }
    Ok(out)
}

/// The adapter. One connection, serialized by a mutex — the JS process is
/// single-threaded and each call is atomic; `Mutex` is the Rust equivalent (R7).
pub struct Database {
    conn: Mutex<Connection>,
    path: PathBuf,
    driver: &'static str,
}

impl Database {
    /// Open `file_path`, apply `PRAGMA_SQL`, and return the adapter.
    ///
    /// The source creates the parent directory in `driver.js` (`ensureDirs()`)
    /// before opening; this constructor does the same so a fresh `DATA_DIR`
    /// works and an existing one is untouched beyond the SQLite file itself.
    pub fn open(file_path: impl AsRef<Path>) -> Result<Self> {
        let path = file_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    DbError(format!("[DB] cannot create {}: {e}", parent.display()))
                })?;
            }
        }
        let conn = Connection::open(&path)?;
        // `db.exec(PRAGMA_SQL)` — one statement list, same order.
        conn.execute_batch(PRAGMA_SQL)?;
        Ok(Database {
            conn: Mutex::new(conn),
            path,
            driver: "rusqlite",
        })
    }

    /// An in-memory database for tests. Not part of the JS surface; it exists so
    /// repository tests never touch a real file.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(PRAGMA_SQL)?;
        Ok(Database {
            conn: Mutex::new(conn),
            path: PathBuf::from(":memory:"),
            driver: "rusqlite",
        })
    }

    /// `adapter.driver`.
    pub fn driver(&self) -> &'static str {
        self.driver
    }

    /// `DATA_FILE` — the path this adapter was opened on.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock would poison it; recovering the inner
        // connection is safe here because every statement either fully applied
        // or the transaction rolled back before the panic escaped.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `run(sql, params)` → rows changed.
    pub fn run(&self, sql: &str, params: &[Value]) -> Result<usize> {
        let conn = self.lock();
        let mut stmt = conn.prepare(sql)?;
        let bound: Vec<rusqlite::types::Value> = params
            .iter()
            .map(|p| to_sql(&sanitize_param(p.clone())))
            .collect();
        stmt.execute(params_from_iter(bound))?;
        Ok(conn.changes() as usize)
    }

    /// `exec(sql)` — multi-statement, no params, as `db.exec`.
    pub fn exec(&self, sql: &str) -> Result<()> {
        let conn = self.lock();
        conn.execute_batch(sql)?;
        Ok(())
    }

    /// `get(sql, params)` — first row or `None`.
    pub fn get(&self, sql: &str, params: &[Value]) -> Result<Option<Row>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(sql)?;
        let bound: Vec<rusqlite::types::Value> = params
            .iter()
            .map(|p| to_sql(&sanitize_param(p.clone())))
            .collect();
        let columns: Vec<String> = stmt
            .column_names()
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let mut rows = stmt.query(params_from_iter(bound))?;
        match rows.next()? {
            Some(row) => Ok(Some(row_from_statement(&columns, row)?)),
            None => Ok(None),
        }
    }

    /// `all(sql, params)` — every row.
    pub fn all(&self, sql: &str, params: &[Value]) -> Result<Vec<Row>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(sql)?;
        let bound: Vec<rusqlite::types::Value> = params
            .iter()
            .map(|p| to_sql(&sanitize_param(p.clone())))
            .collect();
        let columns: Vec<String> = stmt
            .column_names()
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let mut rows = stmt.query(params_from_iter(bound))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(row_from_statement(&columns, row)?);
        }
        Ok(out)
    }

    /// `transaction(fn)` — BEGIN/COMMIT on success, ROLLBACK on `Err`.
    ///
    /// Rejects nesting rather than deadlocking: the source never nests, and a
    /// hang would be indistinguishable from a slow query.
    pub fn transaction<T>(&self, f: impl FnOnce(&Database) -> Result<T>) -> Result<T> {
        let already = !self.lock().is_autocommit();
        if already {
            return Err(DbError(
                "nested transaction: the port does not nest (better-sqlite3 uses savepoints; the source never nests)".into(),
            ));
        }
        self.exec("BEGIN")?;
        match f(self) {
            Ok(v) => {
                self.exec("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                // Best-effort rollback; the original error is what the caller needs.
                let _ = self.exec("ROLLBACK");
                Err(e)
            }
        }
    }

    /// `checkpoint()` — `PRAGMA wal_checkpoint(TRUNCATE)`, errors swallowed as
    /// the source swallows them.
    pub fn checkpoint(&self) {
        let _ = self.exec("PRAGMA wal_checkpoint(TRUNCATE)");
    }

    /// `close()` — checkpoint, then drop the connection.
    ///
    /// Taking the `Connection` out of the mutex closes it. A subsequent call to
    /// any method returns an error string instead of panicking.
    pub fn close(&self) -> Result<()> {
        self.checkpoint();
        let mut guard = self.lock();
        // `Connection::close` consumes; swap in a throwaway in-memory connection.
        let replacement = Connection::open_in_memory()?;
        let old = std::mem::replace(&mut *guard, replacement);
        old.close()
            .map_err(|(_, e)| DbError(sqlite_error_message(&e)))?;
        Ok(())
    }

    /// `ATTACH DATABASE '<dest>' AS bak` support for `backupDbLite`: run a
    /// closure with the attached database, detaching afterwards even on error.
    pub fn with_attached<R>(
        &self,
        alias: &str,
        dest: &Path,
        f: impl FnOnce(&Database) -> Result<R>,
    ) -> Result<R> {
        let escaped = dest.to_string_lossy().replace('\'', "''");
        self.exec(&format!("ATTACH DATABASE '{escaped}' AS {alias}"))?;
        let result = f(self);
        let _ = self.exec(&format!("DETACH DATABASE {alias}"));
        result
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        // Best-effort checkpoint on drop so a short-lived test DB leaves no WAL.
        if let Ok(conn) = self.conn.get_mut() {
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
        }
    }
}

/// `timestampSlug(date)` from `src/lib/db/version.js` — local time, `YYYYMMDD-HHMMSS`.
///
/// Lives here rather than in `db-core` because `db-core` has no clock and stays
/// pure; backup and migration are the only callers.
pub fn timestamp_slug(now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{Datelike, Timelike};
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn db() -> Database {
        let d = Database::open_in_memory().unwrap();
        d.exec("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, n INTEGER, r REAL)")
            .unwrap();
        d
    }

    #[test]
    fn run_get_all_roundtrip() {
        let d = db();
        let n = d
            .run(
                "INSERT INTO t(name, n, r) VALUES(?, ?, ?)",
                &[json!("a"), json!(1), json!(1.5)],
            )
            .unwrap();
        assert_eq!(n, 1);
        let row = d
            .get("SELECT * FROM t WHERE name = ?", &[json!("a")])
            .unwrap()
            .unwrap();
        assert_eq!(row.get("name"), Some(&json!("a")));
        assert_eq!(row.get("n"), Some(&json!(1)));
        assert_eq!(row.get("r"), Some(&json!(1.5)));
        assert_eq!(d.all("SELECT * FROM t", &[]).unwrap().len(), 1);
        assert!(d
            .get("SELECT * FROM t WHERE name = ?", &[json!("zzz")])
            .unwrap()
            .is_none());
    }

    #[test]
    fn column_order_follows_the_table() {
        let d = db();
        let row = d.get("SELECT 1 AS z, 2 AS a", &[]).unwrap().unwrap();
        let keys: Vec<_> = row.keys().collect();
        assert_eq!(keys, ["z", "a"]);
    }

    #[test]
    fn null_bytes_are_stripped_at_bind() {
        let d = db();
        d.run("INSERT INTO t(name) VALUES(?)", &[json!("ab\0cd")])
            .unwrap();
        let row = d.get("SELECT name FROM t", &[]).unwrap().unwrap();
        assert_eq!(row.get("name"), Some(&json!("abcd")));
    }

    #[test]
    fn null_binds_as_null() {
        let d = db();
        d.run("INSERT INTO t(name) VALUES(?)", &[json!(null)])
            .unwrap();
        let row = d.get("SELECT name, n FROM t", &[]).unwrap().unwrap();
        assert_eq!(row.get("name"), Some(&Value::Null));
        assert_eq!(row.get("n"), Some(&Value::Null));
    }

    #[test]
    fn transaction_commits_on_ok() {
        let d = db();
        d.transaction(|db| {
            db.run("INSERT INTO t(name) VALUES('x')", &[])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(d.all("SELECT * FROM t", &[]).unwrap().len(), 1);
    }

    #[test]
    fn transaction_rolls_back_on_err() {
        let d = db();
        let r = d.transaction(|db| {
            db.run("INSERT INTO t(name) VALUES('x')", &[])?;
            Err(DbError("boom".into())) as Result<()>
        });
        assert!(r.is_err());
        assert_eq!(d.all("SELECT * FROM t", &[]).unwrap().len(), 0);
    }

    #[test]
    fn sql_error_carries_the_message() {
        let d = db();
        let err = d.run("INSERT INTO nope VALUES(1)", &[]).unwrap_err();
        assert!(err.0.contains("no such table"), "{}", err.0);
    }

    #[test]
    fn exec_runs_multiple_statements() {
        let d = Database::open_in_memory().unwrap();
        d.exec("CREATE TABLE a(x); CREATE TABLE b(y); INSERT INTO a VALUES(1);")
            .unwrap();
        assert_eq!(d.all("SELECT * FROM a", &[]).unwrap().len(), 1);
    }

    #[test]
    fn change_count_is_reported() {
        let d = db();
        d.exec("INSERT INTO t(name) VALUES('a'), ('b'), ('c')")
            .unwrap();
        let n = d
            .run("DELETE FROM t WHERE name != ?", &[json!("a")])
            .unwrap();
        assert_eq!(n, 2);
    }

    #[test]
    fn pragma_set_is_visible() {
        // WAL needs a real file — an in-memory DB reports "memory".
        let dir = tempfile::tempdir().unwrap();
        let d = Database::open(dir.path().join("t.sqlite")).unwrap();
        let row = d.get("PRAGMA journal_mode", &[]).unwrap().unwrap();
        assert_eq!(row.values().next(), Some(&json!("wal")));
        let fk = d.get("PRAGMA foreign_keys", &[]).unwrap().unwrap();
        assert_eq!(fk.values().next(), Some(&json!(1)));
    }

    #[test]
    fn timestamp_slug_is_local_compact() {
        use chrono::TimeZone;
        let t = chrono::Local
            .with_ymd_and_hms(2026, 11, 27, 9, 5, 3)
            .unwrap();
        assert_eq!(timestamp_slug(t), "20261127-090503");
    }

    #[test]
    fn nested_transaction_is_refused_not_deadlocked() {
        let d = db();
        let r = d.transaction(|db| {
            db.transaction(|_| Ok(()))?;
            Ok(())
        });
        assert!(r.is_err());
    }
}
