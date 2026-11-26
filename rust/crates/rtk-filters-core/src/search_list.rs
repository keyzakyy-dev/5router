//! Port of `open-sse/rtk/filters/searchList.js`.
//!
//! `SEARCH_LIST_HEADER_RE` is exported by the source for `autodetect.js`; that
//! consumer is Fase 5, so the pattern is not defined here (ADR-047).

use crate::{SEARCH_LIST_PER_DIR_MAX, SEARCH_LIST_TOTAL_DIR_MAX};

/// `searchList(input)` — expects the Cursor Glob header on the first line and
/// `- path` entries after it.
pub fn search_list(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    let header = lines[0];
    let rest = &lines[1..];

    let paths: Vec<&str> = rest
        .iter()
        .filter_map(|raw| {
            let t = raw.trim();
            t.strip_prefix("- ")
        })
        .collect();
    if paths.is_empty() {
        return input.to_string();
    }

    let mut order: Vec<String> = Vec::new();
    let mut by_dir: Vec<(String, Vec<String>)> = Vec::new();
    for p in &paths {
        let slash = p.rfind('/');
        let (dir, name) = match slash {
            None => (".".to_string(), p.to_string()),
            Some(i) => {
                let dir = &p[..i];
                let dir = if dir.is_empty() { "/" } else { dir };
                (dir.to_string(), p[i + 1..].to_string())
            }
        };
        match order.iter().position(|d| d == &dir) {
            Some(idx) => by_dir[idx].1.push(name),
            None => {
                order.push(dir.clone());
                by_dir.push((dir, vec![name]));
            }
        }
    }

    let mut dirs: Vec<String> = order.clone();
    dirs.sort();

    let mut out = format!(
        "{header}\n{} files in {} dirs:\n\n",
        paths.len(),
        dirs.len()
    );
    for dir in dirs.iter().take(SEARCH_LIST_TOTAL_DIR_MAX) {
        let names = &by_dir
            .iter()
            .find(|(d, _)| d == dir)
            .expect("every sorted dir came from `order`")
            .1;
        out.push_str(&format!("{dir}/ ({}):\n", names.len()));
        for n in names.iter().take(SEARCH_LIST_PER_DIR_MAX) {
            out.push_str(&format!("  {n}\n"));
        }
        if names.len() > SEARCH_LIST_PER_DIR_MAX {
            out.push_str(&format!("  +{}\n", names.len() - SEARCH_LIST_PER_DIR_MAX));
        }
        out.push('\n');
    }
    if dirs.len() > SEARCH_LIST_TOTAL_DIR_MAX {
        out.push_str(&format!(
            "+{} more dirs\n",
            dirs.len() - SEARCH_LIST_TOTAL_DIR_MAX
        ));
    }

    out.trim_end_matches('\n').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str = "Result of search in 'x' (total 3 files):";

    #[test]
    fn groups_by_parent_and_keeps_the_header() {
        assert_eq!(
            search_list(&format!("{HEADER}\n- b/2\n- a/1\n- b/3")),
            "Result of search in 'x' (total 3 files):\n3 files in 2 dirs:\n\na/ (1):\n  1\n\nb/ (2):\n  2\n  3"
        );
    }

    #[test]
    fn entries_must_start_with_a_dash_space() {
        let input = format!("{HEADER}\n-not a path\nx\n");
        assert_eq!(search_list(&input), input);
    }

    #[test]
    fn the_header_is_taken_verbatim_even_when_it_does_not_match() {
        // The header regex is autodetect's job; this filter echoes line 0.
        assert_eq!(
            search_list("arbitrary\n- a/b"),
            "arbitrary\n1 files in 1 dirs:\n\na/ (1):\n  b"
        );
    }

    #[test]
    fn caps_entries_and_directories() {
        let entries = (0..15)
            .map(|i| format!("- d/f{i}"))
            .chain((0..25).map(|i| format!("- e{i}/f")))
            .collect::<Vec<_>>()
            .join("\n");
        let out = search_list(&format!("{HEADER}\n{entries}"));
        assert!(out.contains("  +5\n"));
        assert!(out.ends_with("+6 more dirs"));
    }
}
