//! Port of `src/lib/db/schema.js`.
//!
//! The unit is data plus one pure function: no imports in the source, no
//! filesystem, no clock, no state, no async.
//!
//! # Why `&[(&str, TableDef)]` and not a map
//!
//! Three orderings are observable and all three come from JS insertion order:
//!
//! 1. the order of `TABLES` keys — `migrate.js` and `migrations/001-initial.js`
//!    iterate `Object.entries(TABLES)` to emit `CREATE TABLE`;
//! 2. the order of `def.columns` keys — it becomes the column order inside
//!    `CREATE TABLE`, which `sqlite_master.sql` records verbatim;
//! 3. the order of `indexes`.
//!
//! `HashMap` would scramble all three and make the `sqlite3 .dump` comparison
//! fail on text that is semantically identical. A slice cannot be reordered by
//! accident, so the ordering holds by construction rather than by discipline.
//!
//! # `indexes` absent vs `[]`
//!
//! `_meta`, `settings` and `usageDaily` have no `indexes` key at all; the other
//! tables have a non-empty array. Callers read `def.indexes || []`, so both
//! behaviours agree there — but the distinction is kept in the data as
//! `Option<&[&str]>` because the crosscheck has to prove it survives the port,
//! and because a future table with `indexes: []` must stay distinguishable.

/// `SCHEMA_VERSION`. Integer, as in the source: `migrate.js` compares it
/// numerically against `parseInt(getMetaSync(adapter, "schemaVersion", "0"), 10)`.
pub const SCHEMA_VERSION: i32 = 2;

/// `PRAGMA_SQL`, byte for byte.
///
/// The leading newline is part of the template literal (it opens with a
/// backtick followed by a newline) and is kept: the crosscheck compares this
/// string to the JS one with `===` on the full text, not on trimmed lines.
/// Statement order is load-bearing — `journal_mode = WAL` runs first and changes
/// the file mode before any other PRAGMA.
pub const PRAGMA_SQL: &str = "\n\
PRAGMA journal_mode = WAL;\n\
PRAGMA synchronous = NORMAL;\n\
PRAGMA temp_store = MEMORY;\n\
PRAGMA mmap_size = 30000000;\n\
PRAGMA cache_size = -64000;\n\
PRAGMA foreign_keys = ON;\n\
PRAGMA busy_timeout = 5000;\n";

/// One entry of `TABLES`.
pub struct TableDef {
    /// `columns`, in source order. `(column name, column definition)`.
    pub columns: &'static [(&'static str, &'static str)],
    /// `def.primaryKey`, when present. Always `None` today except for `kv`.
    pub primary_key: Option<&'static str>,
    /// `def.indexes`, when the key is present. `None` means "no key at all",
    /// not "empty array".
    pub indexes: Option<&'static [&'static str]>,
}

/// `TABLES`, in source order.
pub const TABLES: &[(&str, TableDef)] = &[
    (
        "_meta",
        TableDef {
            columns: &[("key", "TEXT PRIMARY KEY"), ("value", "TEXT NOT NULL")],
            primary_key: None,
            indexes: None,
        },
    ),
    (
        "settings",
        TableDef {
            columns: &[
                ("id", "INTEGER PRIMARY KEY CHECK (id = 1)"),
                ("data", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: None,
        },
    ),
    (
        "providerConnections",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("provider", "TEXT NOT NULL"),
                ("authType", "TEXT NOT NULL"),
                ("name", "TEXT"),
                ("email", "TEXT"),
                ("priority", "INTEGER"),
                ("isActive", "INTEGER DEFAULT 1"),
                ("data", "TEXT NOT NULL"),
                ("createdAt", "TEXT NOT NULL"),
                ("updatedAt", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: Some(&[
                "CREATE INDEX IF NOT EXISTS idx_pc_provider ON providerConnections(provider)",
                "CREATE INDEX IF NOT EXISTS idx_pc_provider_active ON providerConnections(provider, isActive)",
                "CREATE INDEX IF NOT EXISTS idx_pc_priority ON providerConnections(provider, priority)",
            ]),
        },
    ),
    (
        "providerNodes",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("type", "TEXT"),
                ("name", "TEXT"),
                ("data", "TEXT NOT NULL"),
                ("createdAt", "TEXT NOT NULL"),
                ("updatedAt", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: Some(&["CREATE INDEX IF NOT EXISTS idx_pn_type ON providerNodes(type)"]),
        },
    ),
    (
        "proxyPools",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("isActive", "INTEGER DEFAULT 1"),
                ("testStatus", "TEXT"),
                ("data", "TEXT NOT NULL"),
                ("createdAt", "TEXT NOT NULL"),
                ("updatedAt", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: Some(&[
                "CREATE INDEX IF NOT EXISTS idx_pp_active ON proxyPools(isActive)",
                "CREATE INDEX IF NOT EXISTS idx_pp_status ON proxyPools(testStatus)",
            ]),
        },
    ),
    (
        "apiKeys",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("key", "TEXT UNIQUE NOT NULL"),
                ("name", "TEXT"),
                ("machineId", "TEXT"),
                ("isActive", "INTEGER DEFAULT 1"),
                ("createdAt", "TEXT NOT NULL"),
                ("accessRestricted", "INTEGER DEFAULT 0"),
                ("accessAllow", "TEXT"),
            ],
            primary_key: None,
            indexes: Some(&["CREATE INDEX IF NOT EXISTS idx_ak_key ON apiKeys(key)"]),
        },
    ),
    (
        "combos",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("name", "TEXT UNIQUE NOT NULL"),
                ("kind", "TEXT"),
                ("models", "TEXT NOT NULL"),
                ("createdAt", "TEXT NOT NULL"),
                ("updatedAt", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: Some(&["CREATE INDEX IF NOT EXISTS idx_combo_name ON combos(name)"]),
        },
    ),
    (
        "kv",
        TableDef {
            columns: &[
                ("scope", "TEXT NOT NULL"),
                ("key", "TEXT NOT NULL"),
                ("value", "TEXT NOT NULL"),
            ],
            primary_key: Some("PRIMARY KEY (scope, key)"),
            indexes: Some(&["CREATE INDEX IF NOT EXISTS idx_kv_scope ON kv(scope)"]),
        },
    ),
    (
        "usageHistory",
        TableDef {
            columns: &[
                ("id", "INTEGER PRIMARY KEY AUTOINCREMENT"),
                ("timestamp", "TEXT NOT NULL"),
                ("provider", "TEXT"),
                ("model", "TEXT"),
                ("connectionId", "TEXT"),
                ("apiKey", "TEXT"),
                ("endpoint", "TEXT"),
                ("promptTokens", "INTEGER DEFAULT 0"),
                ("completionTokens", "INTEGER DEFAULT 0"),
                ("cost", "REAL DEFAULT 0"),
                ("status", "TEXT"),
                ("tokens", "TEXT"),
                ("meta", "TEXT"),
            ],
            primary_key: None,
            indexes: Some(&[
                "CREATE INDEX IF NOT EXISTS idx_uh_ts ON usageHistory(timestamp DESC)",
                "CREATE INDEX IF NOT EXISTS idx_uh_provider ON usageHistory(provider)",
                "CREATE INDEX IF NOT EXISTS idx_uh_model ON usageHistory(model)",
                "CREATE INDEX IF NOT EXISTS idx_uh_conn ON usageHistory(connectionId)",
            ]),
        },
    ),
    (
        "usageDaily",
        TableDef {
            columns: &[
                ("dateKey", "TEXT PRIMARY KEY"),
                ("data", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: None,
        },
    ),
    (
        "requestDetails",
        TableDef {
            columns: &[
                ("id", "TEXT PRIMARY KEY"),
                ("timestamp", "TEXT NOT NULL"),
                ("provider", "TEXT"),
                ("model", "TEXT"),
                ("connectionId", "TEXT"),
                ("status", "TEXT"),
                ("data", "TEXT NOT NULL"),
            ],
            primary_key: None,
            indexes: Some(&[
                "CREATE INDEX IF NOT EXISTS idx_rd_ts ON requestDetails(timestamp DESC)",
                "CREATE INDEX IF NOT EXISTS idx_rd_provider ON requestDetails(provider)",
                "CREATE INDEX IF NOT EXISTS idx_rd_model ON requestDetails(model)",
                "CREATE INDEX IF NOT EXISTS idx_rd_conn ON requestDetails(connectionId)",
            ]),
        },
    ),
];

/// Lookup by table name, in source order.
///
/// `migrate.js:59` reaches for `TABLES._meta` by name, so name lookup is the
/// only access path the port needs to guarantee — position is not a contract.
/// SQLite itself matches table names case-insensitively, but `sqlite_master.name`
/// keeps the declared spelling, so this lookup stays exact: `_META` is not
/// `_meta`.
pub fn table(name: &str) -> Option<&'static TableDef> {
    TABLES.iter().find(|(n, _)| *n == name).map(|(_, d)| d)
}

/// `buildCreateTableSql(name, def)`.
///
/// Columns are joined with `", "` and `primaryKey`, when truthy, is appended
/// **last** — so `kv` ends `..., PRIMARY KEY (scope, key))` rather than
/// declaring the key inline. The source does no whitespace normalisation and
/// neither does this; byte equality with the JS output is the contract.
pub fn build_create_table_sql(name: &str, def: &TableDef) -> String {
    let mut cols: Vec<String> = def
        .columns
        .iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect();
    // `if (def.primaryKey)` is a truthiness check: an empty string is falsy and
    // would not be appended by the source either.
    if let Some(pk) = def.primary_key {
        if !pk.is_empty() {
            cols.push(pk.to_string());
        }
    }
    format!("CREATE TABLE IF NOT EXISTS {} ({})", name, cols.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are produced by the live module, never typed from memory:
    //   node --input-type=module -e 'const m = await import("./src/lib/db/schema.js");
    //     console.log(JSON.stringify(m.PRAGMA_SQL));'

    #[test]
    fn pragma_sql_is_byte_identical() {
        assert_eq!(
            PRAGMA_SQL,
            "\nPRAGMA journal_mode = WAL;\nPRAGMA synchronous = NORMAL;\n\
PRAGMA temp_store = MEMORY;\nPRAGMA mmap_size = 30000000;\n\
PRAGMA cache_size = -64000;\nPRAGMA foreign_keys = ON;\n\
PRAGMA busy_timeout = 5000;\n"
        );
        // 196 UTF-16 units in JS; every byte here is ASCII, so lengths agree.
        assert_eq!(PRAGMA_SQL.len(), 196);
        assert!(PRAGMA_SQL.starts_with('\n'));
        assert!(PRAGMA_SQL.ends_with("PRAGMA busy_timeout = 5000;\n"));
    }

    #[test]
    fn schema_version_is_two() {
        assert_eq!(SCHEMA_VERSION, 2);
    }

    #[test]
    fn table_order_is_source_order() {
        let names: Vec<&str> = TABLES.iter().map(|(n, _)| *n).collect();
        assert_eq!(
            names,
            vec![
                "_meta",
                "settings",
                "providerConnections",
                "providerNodes",
                "proxyPools",
                "apiKeys",
                "combos",
                "kv",
                "usageHistory",
                "usageDaily",
                "requestDetails",
            ]
        );
    }

    #[test]
    fn lookup_is_by_name_not_position() {
        assert_eq!(table("_meta").unwrap().columns[0].0, "key");
        assert_eq!(
            table("kv").unwrap().primary_key,
            Some("PRIMARY KEY (scope, key)")
        );
        assert!(table("_META").is_none());
        assert!(table("nope").is_none());
    }

    #[test]
    fn absent_indexes_stay_absent() {
        assert!(table("_meta").unwrap().indexes.is_none());
        assert!(table("settings").unwrap().indexes.is_none());
        assert!(table("usageDaily").unwrap().indexes.is_none());
        assert_eq!(
            table("providerConnections").unwrap().indexes.unwrap().len(),
            3
        );
    }

    #[test]
    fn absent_primary_key_stays_absent() {
        assert!(table("_meta").unwrap().primary_key.is_none());
        assert!(table("usageHistory").unwrap().primary_key.is_none());
        assert!(table("kv").unwrap().primary_key.is_some());
    }

    #[test]
    fn create_table_sql_matches_js() {
        assert_eq!(
            build_create_table_sql("_meta", table("_meta").unwrap()),
            "CREATE TABLE IF NOT EXISTS _meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
        );
        assert_eq!(
            build_create_table_sql("settings", table("settings").unwrap()),
            "CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), data TEXT NOT NULL)"
        );
        // primaryKey appended last, not inline.
        assert_eq!(
            build_create_table_sql("kv", table("kv").unwrap()),
            "CREATE TABLE IF NOT EXISTS kv (scope TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (scope, key))"
        );
        assert_eq!(
            build_create_table_sql("requestDetails", table("requestDetails").unwrap()),
            "CREATE TABLE IF NOT EXISTS requestDetails (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, provider TEXT, model TEXT, connectionId TEXT, status TEXT, data TEXT NOT NULL)"
        );
    }

    #[test]
    fn falsy_primary_key_is_not_appended() {
        let def = TableDef {
            columns: &[("a", "TEXT")],
            primary_key: Some(""),
            indexes: None,
        };
        // `if (def.primaryKey)` is false for "", so no trailing comma appears.
        assert_eq!(
            build_create_table_sql("t", &def),
            "CREATE TABLE IF NOT EXISTS t (a TEXT)"
        );
    }
}
