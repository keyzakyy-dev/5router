//! Emits `browserProfileCache.js` results for
//! `tests/compat/browser-profile-cache-crosscheck.mjs`.
//!
//! Pruning is a filesystem effect, so the case supplies a directory the harness
//! built; both sides prune their own copy and the resulting tree + result object
//! are compared.

use std::collections::BTreeMap;
use std::io::Read;

use serde_json::{json, Value};
use utils_core::browser_profile_cache::{format_bytes, prune_profile_caches, CACHE_DIRS};

/// A tiny tree description: relative path → byte length (a file), or `null` for
/// a directory.
fn build_tree(root: &std::path::Path, tree: &BTreeMap<String, Option<u64>>) {
    for (relative, size) in tree {
        let full = root.join(relative);
        match size {
            Some(bytes) => {
                if let Some(parent) = full.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&full, vec![0u8; *bytes as usize]);
            }
            None => {
                let _ = std::fs::create_dir_all(&full);
            }
        }
    }
}

fn list_tree(root: &std::path::Path) -> Vec<String> {
    fn walk(base: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let relative = path
                .strip_prefix(base)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            out.push(relative);
            if path.is_dir() {
                walk(base, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

fn main() {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .expect("cases on stdin");
    let cases: Vec<Value> = serde_json::from_str(&input).expect("JSON array");

    let mut results: Vec<Value> = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        match case["kind"].as_str().unwrap_or("") {
            "format" => {
                let bytes = case["bytes"].as_u64().unwrap_or(0);
                results.push(json!({"result": format_bytes(bytes)}));
            }
            "prune" => {
                let root =
                    std::env::temp_dir().join(format!("9r-pc-{}-{index}", std::process::id()));
                let _ = std::fs::remove_dir_all(&root);
                std::fs::create_dir_all(&root).unwrap();
                let tree: BTreeMap<String, Option<u64>> = case
                    .get("tree")
                    .and_then(Value::as_object)
                    .map(|map| map.iter().map(|(k, v)| (k.clone(), v.as_u64())).collect())
                    .unwrap_or_default();
                build_tree(&root, &tree);
                let pruned = prune_profile_caches(&root);
                let remaining = list_tree(&root);
                let _ = std::fs::remove_dir_all(&root);
                results.push(json!({
                    "freedBytes": pruned.freed_bytes,
                    "removed": pruned.removed,
                    "remaining": remaining,
                }));
            }
            _ => results.push(json!(null)),
        }
    }

    let cache_dirs: Vec<&str> = CACHE_DIRS.to_vec();
    println!(
        "{}",
        serde_json::to_string(&json!({"cacheDirs": cache_dirs, "results": results})).expect("json")
    );
}
