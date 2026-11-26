//! Port of `open-sse/services/browserProfileCache.js`.
//!
//! A persistent Chrome profile keeps every JS bundle, asset and GPU shader it
//! ever fetched. Pruning after the browser closes reclaims that space without
//! touching the session — login survives, only the warm cache is lost.
//!
//! # Filesystem semantics copied from the source
//!
//! - `directorySize` **swallows** every error: an unreadable directory reports
//!   `0`, and a file removed mid-walk is skipped.
//! - `pruneProfileCaches` removes inside a `try`, and only pushes to `removed` /
//!   adds to `freedBytes` when the removal **succeeded**. A locked file is left
//!   for the next prune.
//! - `freedBytes` is the size measured **before** removal, not a delta.
//! - Only the ten rebuildable directories are touched. Everything holding
//!   session state (`Cookies`, `Local Storage`, `IndexedDB`, `Login Data`,
//!   `Preferences`) is deliberately absent from [`CACHE_DIRS`].

use std::path::{Path, PathBuf};

/// `CACHE_DIRS` — rebuildable Chrome directories, relative to one profile.
pub const CACHE_DIRS: [&str; 10] = [
    "Default/Cache",
    "Default/Code Cache",
    "Default/GPUCache",
    "Default/DawnWebGPUCache",
    "Default/DawnGraphiteCache",
    "Default/GrShaderCache",
    "Default/ShaderCache",
    "Default/Service Worker/CacheStorage",
    "Default/Service Worker/ScriptCache",
    "GraphiteDawnCache",
];

/// `directorySize(dir)` — recursive byte total, errors swallowed as `0`.
pub fn directory_size(dir: &Path) -> u64 {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut total: u64 = 0;
    for entry in entries.flatten() {
        let full = entry.path();
        match entry.file_type() {
            // `entry.isDirectory()` uses the dirent's own type, so a symlink to
            // a directory is treated as a file here, like the source.
            Ok(kind) if kind.is_dir() => total += directory_size(&full),
            Ok(_) => {
                if let Ok(metadata) = std::fs::metadata(&full) {
                    total += metadata.len();
                }
            }
            Err(_) => {}
        }
    }
    total
}

/// `pruneProfileCaches(profileDir)` result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PruneResult {
    pub freed_bytes: u64,
    /// The relative paths actually removed, in [`CACHE_DIRS`] order.
    pub removed: Vec<String>,
}

/// `pruneProfileCaches(profileDir)`.
///
/// Safe only while the browser is closed; callers prune from their `finally`.
pub fn prune_profile_caches(profile_dir: &Path) -> PruneResult {
    let mut result = PruneResult::default();
    for relative in CACHE_DIRS {
        let target: PathBuf = profile_dir.join(relative);
        // `existsSync` follows symlinks; `Path::exists` does too.
        if !target.exists() {
            continue;
        }
        let before = directory_size(&target);
        // `rmSync(target, {recursive:true, force:true})` — a plain file at that
        // path is removed too, because `force` widens the target.
        let removed = if target.is_dir() {
            std::fs::remove_dir_all(&target).is_ok()
        } else {
            std::fs::remove_file(&target).is_ok()
        };
        if removed {
            result.removed.push(relative.to_string());
            result.freed_bytes += before;
        }
    }
    result
}

/// `formatBytes(bytes)`.
///
/// `toFixed(0)` when the value is `>= 10` or the unit is bytes, otherwise
/// `toFixed(1)`. `!bytes` covers `0` — rendered as `0 B`.
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let decimals = if value >= 10.0 || unit == 0 { 0 } else { 1 };
    format!("{value:.decimals$} {}", units[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "9r-bpc-{name}-{}-{}",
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
    fn format_bytes_matches_the_sources_rounding() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1), "1 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.0 KB");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(10 * 1024), "10 KB");
        assert_eq!(format_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(format_bytes(5 * 1024 * 1024 * 1024), "5.0 GB");
    }

    #[test]
    fn the_cache_list_excludes_session_state() {
        for forbidden in [
            "Cookies",
            "Local Storage",
            "IndexedDB",
            "Login Data",
            "Preferences",
        ] {
            assert!(
                !CACHE_DIRS.iter().any(|dir| dir.contains(forbidden)),
                "{forbidden} must not be pruned"
            );
        }
        assert_eq!(CACHE_DIRS.len(), 10);
    }

    #[test]
    fn a_missing_directory_sizes_to_zero() {
        assert_eq!(directory_size(Path::new("/nonexistent/9r-test")), 0);
    }

    #[test]
    fn pruning_removes_only_present_cache_dirs_and_reports_sizes() {
        let root = temp_dir("prune");
        let profile = root.join("profile");
        std::fs::create_dir_all(profile.join("Default/Cache")).unwrap();
        std::fs::write(profile.join("Default/Cache/blob"), vec![0u8; 2048]).unwrap();
        std::fs::create_dir_all(profile.join("Default/GPUCache")).unwrap();
        std::fs::write(profile.join("Default/GPUCache/g"), vec![0u8; 100]).unwrap();
        // Session state that must survive.
        std::fs::create_dir_all(profile.join("Default/Local Storage")).unwrap();
        std::fs::write(profile.join("Default/Local Storage/x"), b"keep").unwrap();

        let result = prune_profile_caches(&profile);
        assert_eq!(
            result.removed,
            vec!["Default/Cache".to_string(), "Default/GPUCache".to_string()]
        );
        assert_eq!(result.freed_bytes, 2148);
        assert!(!profile.join("Default/Cache").exists());
        assert!(
            profile.join("Default/Local Storage/x").exists(),
            "session kept"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pruning_an_empty_profile_removes_nothing() {
        let root = temp_dir("empty");
        let result = prune_profile_caches(&root);
        assert_eq!(result, PruneResult::default());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sizes_are_measured_before_removal() {
        let root = temp_dir("size");
        let nested = root.join("Default/Service Worker/CacheStorage/deep");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("f"), vec![0u8; 512]).unwrap();
        let result = prune_profile_caches(&root);
        assert_eq!(result.freed_bytes, 512);
        assert_eq!(
            result.removed,
            vec!["Default/Service Worker/CacheStorage".to_string()]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
