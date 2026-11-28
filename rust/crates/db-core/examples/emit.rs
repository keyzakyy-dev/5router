//! Emits db-core results as JSON for `tests/compat/db-crosscheck.mjs`.
//!
//! The JSON cases carry `null`/`missing` explicitly so the crosscheck can prove
//! that both map to the same Rust input — that equivalence is the whole reason
//! no `undefined` wrapper exists (ADR-013).

use db_core::data_dir::{resolve_data_dir, DataDirEnv, DataDirWarning, Platform};
use db_core::schema::{build_create_table_sql, table, PRAGMA_SQL, SCHEMA_VERSION, TABLES};
use db_core::{parse_json, parse_json_or, stringify_json, strip_null_bytes, strip_null_bytes_text};
use serde_json::{json, Value};

fn result(v: Option<Value>) -> Value {
    match v {
        Some(v) => json!({"some": v}),
        None => json!({"none": true}),
    }
}

fn main() {
    let mut out = serde_json::Map::new();

    // --- parseJson: (text present?, fallback present?, text, fallback) -------
    let cases: Vec<(&str, Option<&str>, Option<Value>)> = vec![
        // name, text, fallback
        ("nullNoFallback", None, None),
        ("nullWithObjectFallback", None, Some(json!({}))),
        ("nullWithArrayFallback", None, Some(json!([]))),
        ("nullWithStringFallback", None, Some(json!("FB"))),
        ("emptyNoFallback", Some(""), None),
        ("emptyWithFallback", Some(""), Some(json!("FB"))),
        ("badJsonWithFallback", Some("{nope"), Some(json!("FB"))),
        ("validObject", Some(r#"{"a":1}"#), Some(json!("FB"))),
        ("validNull", Some("null"), Some(json!("FB"))),
        ("validZero", Some("0"), Some(json!("FB"))),
        ("validArray", Some("[1,2]"), Some(json!([]))),
        ("validString", Some(r#""x""#), Some(json!("FB"))),
        ("validFalse", Some("false"), Some(json!("FB"))),
        ("orderPreserved", Some(r#"{"z":1,"a":2}"#), None),
        ("whitespace", Some("  {\"a\": 1}  "), None),
        ("trailingGarbage", Some("{\"a\":1} x"), Some(json!("FB"))),
    ];
    let parsed: Vec<Value> = cases
        .iter()
        .map(|(name, text, fb)| {
            json!({
                "name": name,
                "text": text,
                "result": result(parse_json(*text, fb.as_ref())),
            })
        })
        .collect();
    out.insert("parseJson".into(), Value::Array(parsed));

    // parseJsonOr: the shape index.js actually uses.
    let ors: Vec<Value> = [
        ("dataNull", None, json!({})),
        ("dataValid", Some(r#"{"x":1}"#), json!({})),
        ("modelsNull", None, json!([])),
        ("modelsBad", Some("[1,"), json!([])),
    ]
    .iter()
    .map(|(name, text, fb)| json!({"name": name, "result": parse_json_or(*text, fb.clone())}))
    .collect();
    out.insert("parseJsonOr".into(), Value::Array(ors));

    // --- stringifyJson ------------------------------------------------------
    let strings: Vec<(&str, Option<Value>)> = vec![
        ("missing", None),
        ("null", Some(json!(null))),
        ("zero", Some(json!(0))),
        ("false", Some(json!(false))),
        ("object", Some(json!({"a": 1}))),
        ("string", Some(json!("x"))),
        ("keyOrder", Some(json!({"z": 1, "a": 2, "m": 3}))),
        ("nestedNul", Some(json!({"k": "a\u{0}b"}))),
        ("array", Some(json!([1, "two", null]))),
    ];
    let stringified: Vec<Value> = strings
        .iter()
        .map(|(name, v)| json!({"name": name, "text": stringify_json(v.as_ref())}))
        .collect();
    out.insert("stringifyJson".into(), Value::Array(stringified));

    // --- stripNullBytes -----------------------------------------------------
    let nuls: Vec<(&str, &str)> = vec![
        ("clean", "abc"),
        ("oneNul", "a\u{0}b"),
        ("trailingNuls", "a\u{0}b\u{0}"),
        ("leadingNul", "\u{0}x"),
        ("onlyNuls", "\u{0}\u{0}"),
        ("empty", ""),
        ("unicode", "héllo\u{0}😀"),
    ];
    let stripped: Vec<Value> = nuls
        .iter()
        .map(|(name, s)| {
            json!({
                "name": name,
                "input": s,
                "output": strip_null_bytes(s),
                "changed": strip_null_bytes_text(s).is_some(),
            })
        })
        .collect();
    out.insert("stripNullBytes".into(), Value::Array(stripped));

    // Non-recursion proof: the JSON text of `["a\0"]` keeps its escaped NUL, so
    // stripNullBytes sees no literal NUL. The equivalent typed case in Rust is
    // simply "the function takes a string, never a container".
    let nested = json!(["a\u{0}"]);
    out.insert(
        "nonRecursive".into(),
        json!({
            "serialised": stringify_json(Some(&nested)),
            "containsLiteralNul": stringify_json(Some(&nested)).contains('\u{0}'),
            "stripOnSerialised": strip_null_bytes(&stringify_json(Some(&nested))),
        }),
    );

    // --- dataDir.js ---------------------------------------------------------
    // The crosscheck passes the live process values (home, APPDATA, platform,
    // DATA_DIR) through these env vars, so this stays an oracle.
    let var = |key: &str| std::env::var(key).ok();
    let platform = if var("DD_PLATFORM").as_deref() == Some("win32") {
        Platform::Windows
    } else {
        Platform::Other
    };
    let home = var("DD_HOME").unwrap_or_default();
    let appdata = var("DD_APPDATA");
    // One case per invocation; the crosscheck re-runs this example with each
    // case's env, the same way it probes the live JS module.
    let configured = var("DD_DATA_DIR");
    let writable = var("DD_WRITABLE").as_deref() != Some("0");
    // The crosscheck reproduces upstream `getDataDir()` (no name given); the
    // product name stays upstream unless the probe asks for 5Router.
    let app_name = match var("DD_APP_NAME").as_deref() {
        Some("5router") => Some(db_core::data_dir::REBRAND_APP_NAME),
        _ => None,
    };
    out.insert(
        "dataDir".into(),
        match resolve_data_dir(
            DataDirEnv {
                data_dir: configured.as_deref(),
                platform,
                appdata: appdata.as_deref(),
                home: &home,
                app_name,
            },
            writable,
        ) {
            Ok(d) => json!({
                "path": d.path,
                "warning": d.warning.map(|w| match w {
                    DataDirWarning::UnixPathOnWindows => "unix-on-windows",
                    DataDirWarning::NotWritable => "not-writable",
                }),
            }),
            Err(_) => json!({ "error": true }),
        },
    );

    // --- db/paths.js --------------------------------------------------------
    if let Ok(case) = std::env::var("DD_PATH_CASE") {
        let p = db_core::paths::db_paths(&case);
        out.insert(
            "paths".into(),
            json!({
                "dbDir": p.db_dir,
                "dataFile": p.data_file,
                "backupsDir": p.backups_dir,
                "legacyMain": p.legacy_main,
                "legacyUsage": p.legacy_usage,
                "legacyDisabled": p.legacy_disabled,
                "legacyDetails": p.legacy_details,
            }),
        );
    }

    // --- schema.js ----------------------------------------------------------
    out.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
    out.insert("pragmaSql".into(), json!(PRAGMA_SQL));

    // `indexes`/`primaryKey` are emitted with an explicit presence flag so the
    // crosscheck can prove "key absent" is not confused with "empty array".
    let tables: Vec<Value> = TABLES
        .iter()
        .map(|(name, def)| {
            let columns: Vec<Value> = def.columns.iter().map(|(k, v)| json!([k, v])).collect();
            json!({
                "name": name,
                "columns": columns,
                "hasPrimaryKey": def.primary_key.is_some(),
                "primaryKey": def.primary_key,
                "hasIndexes": def.indexes.is_some(),
                "indexes": def.indexes,
                "sql": build_create_table_sql(name, def),
            })
        })
        .collect();
    out.insert("tables".into(), Value::Array(tables));

    // `TABLES._meta` is reached by name in migrate.js:59, never by position.
    out.insert(
        "metaLookup".into(),
        json!({
            "byName": table("_meta").map(|d| d.columns[0].0),
            "caseSensitive": table("_META").is_none(),
            "missing": table("nope").is_none(),
        }),
    );

    println!(
        "{}",
        serde_json::to_string(&Value::Object(out)).expect("serialise")
    );
}
