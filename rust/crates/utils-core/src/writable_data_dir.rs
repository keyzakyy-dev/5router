//! Port of `open-sse/utils/writableDataDir.js`.
//!
//! Resolves a directory the process can actually write into: `DATA_DIR`, then
//! `~/.5router`, then `<tmp>/5router`, and `cwd` as the last resort. Some
//! installs point `DATA_DIR` at a root-owned path (e.g. `/var/lib`) that the
//! server cannot write browser profiles or runtime installs into.
//!
//! # Filesystem access
//!
//! Allowed at this phase: `db-core/src/paths.rs` already derives paths and
//! `identity` already reads/writes files under the data directory (ADR-045).
//! What is *not* done here is any transport work.
//!
//! # Parity
//!
//! - The candidate list filters falsy entries, so an empty `DATA_DIR` is skipped
//!   rather than attempted.
//! - `mkdirSync(recursive)` + `accessSync(W_OK)`: a candidate counts only when
//!   both succeed. `access` uses the real UID/GID, which `std::fs` cannot mirror
//!   directly — the port opens a probe file instead, the same decision
//!   `identity/jwt_secret` already makes.
//! - The result is cached for the process lifetime, exactly like `cached`.
//! - The final fallback is `process.cwd()`, not an error.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The candidates in source order, with the environment and paths injected.
///
/// `data_dir` is `process.env.DATA_DIR`, `home` is `os.homedir()`, `tmp` is
/// `os.tmpdir()`. An empty `data_dir` is dropped by `filter(Boolean)`.
pub fn candidates(data_dir: Option<&str>, home: Option<&Path>, tmp: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(3);
    if let Some(data_dir) = data_dir.filter(|value| !value.is_empty()) {
        out.push(PathBuf::from(data_dir));
    }
    // Rebrand divergence, matching `db_core::data_dir::REBRAND_APP_NAME`: this
    // is where browser profiles and runtime installs land, so it must be the
    // rebrand's own `~/.5router`, never the stock `~/.9router`.
    if let Some(home) = home {
        out.push(home.join(".5router"));
    }
    if let Some(tmp) = tmp {
        out.push(tmp.join("5router"));
    }
    out
}

/// `fs.mkdirSync(base, {recursive:true})` + `fs.accessSync(base, W_OK)`.
///
/// `create_dir_all` is the recursive mkdir. The writability probe creates and
/// removes a uniquely-named file: `access(W_OK)` honours the real UID, whereas
/// `metadata().permissions().readonly()` reads the mode bits and would call a
/// root-owned directory writable from a non-root process.
fn is_writable_directory(path: &Path) -> bool {
    if std::fs::create_dir_all(path).is_err() {
        return false;
    }
    let probe = path.join(format!(
        ".5router-write-probe-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// `getWritableDataDir()` over an explicit candidate list.
///
/// Returns the first writable candidate, else the current working directory.
pub fn first_writable(candidates: &[PathBuf], cwd: &Path) -> PathBuf {
    for candidate in candidates {
        if is_writable_directory(candidate) {
            return candidate.clone();
        }
    }
    cwd.to_path_buf()
}

/// The process-wide cache, so repeated calls do no filesystem work.
static CACHED: OnceLock<PathBuf> = OnceLock::new();

/// `getWritableDataDir()` reading the real environment.
///
/// Mirrors the source's `cached` variable: the first resolved value is kept for
/// the life of the process.
pub fn get_writable_data_dir() -> PathBuf {
    CACHED
        .get_or_init(|| {
            let data_dir = std::env::var("DATA_DIR").ok();
            let home = std::env::var("HOME").ok().map(PathBuf::from);
            let tmp = Some(std::env::temp_dir());
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let list = candidates(data_dir.as_deref(), home.as_deref(), tmp.as_deref());
            first_writable(&list, &cwd)
        })
        .clone()
}

/// `path.join(getWritableDataDir(), segment)` — the shape both callers use.
pub fn writable_subdir(segment: &str) -> PathBuf {
    get_writable_data_dir().join(segment)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "9r-wdd-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_empty_data_dir_is_dropped_like_filter_boolean() {
        let home = PathBuf::from("/home/u");
        let tmp = PathBuf::from("/tmp");
        let list = candidates(Some(""), Some(&home), Some(&tmp));
        assert_eq!(
            list,
            vec![
                PathBuf::from("/home/u/.5router"),
                PathBuf::from("/tmp/5router")
            ]
        );

        let list = candidates(None, Some(&home), Some(&tmp));
        assert_eq!(list.len(), 2, "absent DATA_DIR adds nothing");
    }

    #[test]
    fn a_non_empty_data_dir_comes_first() {
        let list = candidates(
            Some("/var/lib/5router"),
            Some(Path::new("/home/u")),
            Some(Path::new("/tmp")),
        );
        assert_eq!(list[0], PathBuf::from("/var/lib/5router"));
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn the_first_writable_candidate_wins() {
        let root = temp_dir("first");
        let good = root.join("good");
        let also_good = root.join("also");
        let resolved = first_writable(&[good.clone(), also_good.clone()], &root);
        assert_eq!(resolved, good, "first candidate is chosen");
        assert!(good.is_dir(), "the directory was created recursively");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unwritable_candidate_is_skipped() {
        let root = temp_dir("skip");
        // A path whose parent is a file cannot be created.
        let blocker = root.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let bad = blocker.join("nested");
        let good = root.join("good");
        let resolved = first_writable(&[bad, good.clone()], &root);
        assert_eq!(resolved, good);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_fallback_is_the_working_directory() {
        let root = temp_dir("fallback");
        let blocker = root.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        let cwd = root.join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let resolved = first_writable(&[blocker.join("nested")], &cwd);
        assert_eq!(resolved, cwd);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_probe_file_does_not_survive_a_successful_check() {
        let root = temp_dir("probe");
        assert!(is_writable_directory(&root));
        let leftovers: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".5router-write-probe-")
            })
            .collect();
        assert!(leftovers.is_empty(), "probe file removed");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_existing_directory_is_accepted() {
        // mkdir on an existing directory succeeds with `recursive: true`.
        let root = temp_dir("existing");
        assert!(is_writable_directory(&root));
        assert!(is_writable_directory(&root), "second call is idempotent");
        let _ = std::fs::remove_dir_all(&root);
    }
}
