//! Port of `src/lib/db/paths.js`.
//!
//! Pure path derivation over a resolved `DATA_DIR`. `ensureDirs()` is the only
//! function that touches the disk; it is absent here (ADR-045) — the caller
//! creates the three directories, and the resolver above it decides which
//! `DATA_DIR` they hang off.

use crate::data_dir::join;

/// The fixed paths `paths.js` exports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbPaths {
    pub data_dir: String,
    pub db_dir: String,
    pub data_file: String,
    pub backups_dir: String,
    pub legacy_main: String,
    pub legacy_usage: String,
    pub legacy_disabled: String,
    pub legacy_details: String,
}

/// `DATA_DIR`, `DB_DIR`, `DATA_FILE`, `BACKUPS_DIR` and `LEGACY_FILES`.
pub fn db_paths(data_dir: &str) -> DbPaths {
    let db_dir = join(data_dir, "db");
    DbPaths {
        data_dir: data_dir.to_string(),
        data_file: join(&db_dir, "data.sqlite"),
        backups_dir: join(&db_dir, "backups"),
        legacy_main: join(data_dir, "db.json"),
        legacy_usage: join(data_dir, "usage.json"),
        legacy_disabled: join(data_dir, "disabledModels.json"),
        legacy_details: join(data_dir, "request-details.json"),
        db_dir,
    }
}

/// The three directories `ensureDirs()` creates, in that order.
pub fn dirs_to_ensure(paths: &DbPaths) -> [&str; 3] {
    [&paths.data_dir, &paths.db_dir, &paths.backups_dir]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_layout() {
        let p = db_paths("/home/u/.9router");
        assert_eq!(p.db_dir, "/home/u/.9router/db");
        assert_eq!(p.data_file, "/home/u/.9router/db/data.sqlite");
        assert_eq!(p.backups_dir, "/home/u/.9router/db/backups");
        assert_eq!(p.legacy_main, "/home/u/.9router/db.json");
        assert_eq!(p.legacy_usage, "/home/u/.9router/usage.json");
        assert_eq!(p.legacy_disabled, "/home/u/.9router/disabledModels.json");
        assert_eq!(p.legacy_details, "/home/u/.9router/request-details.json");
    }

    #[test]
    fn a_trailing_separator_does_not_double() {
        let p = db_paths("/home/u/.9router/");
        assert_eq!(p.db_dir, "/home/u/.9router/db");
    }

    #[test]
    fn windows_style_paths() {
        let p = db_paths("C:/Users/u/AppData/Roaming/9router");
        assert_eq!(
            p.data_file,
            "C:/Users/u/AppData/Roaming/9router/db/data.sqlite"
        );
    }

    #[test]
    fn ensure_order_is_data_then_db_then_backups() {
        let p = db_paths("/d");
        assert_eq!(dirs_to_ensure(&p), ["/d", "/d/db", "/d/db/backups"]);
    }
}
