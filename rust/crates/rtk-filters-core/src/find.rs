//! Port of `open-sse/rtk/filters/find.js`.

use crate::{FIND_PER_DIR_MAX, FIND_TOTAL_DIR_MAX};

/// `find(input)` — group paths by parent, show basenames, cap per dir and in
/// total. Non-blank lines only; no lines at all returns the input unchanged.
pub fn find(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').filter(|l| !l.trim().is_empty()).collect();
    if lines.is_empty() {
        return input.to_string();
    }

    // First-seen order for grouping, then sorted for display (the source keeps
    // a `Map` for insertion and sorts the keys separately).
    let mut order: Vec<String> = Vec::new();
    let mut by_dir: Vec<(String, Vec<String>)> = Vec::new();

    for path in &lines {
        let last_sep = path
            .char_indices()
            .filter(|(_, c)| *c == '/' || *c == '\\')
            .map(|(i, _)| i)
            .max();
        let (dir, basename) = match last_sep {
            None => (".".to_string(), path.to_string()),
            Some(i) => {
                let dir = &path[..i];
                let dir = if dir.is_empty() { "/" } else { dir };
                let base = &path[i + 1..];
                (dir.to_string(), base.to_string())
            }
        };
        match order.iter().position(|d| d == &dir) {
            Some(idx) => by_dir[idx].1.push(basename),
            None => {
                order.push(dir.clone());
                by_dir.push((dir, vec![basename]));
            }
        }
    }

    let mut dirs: Vec<String> = order.clone();
    dirs.sort();

    let mut out = format!("{} files in {} dirs:\n\n", lines.len(), dirs.len());
    for dir in dirs.iter().take(FIND_TOTAL_DIR_MAX) {
        let files = &by_dir
            .iter()
            .find(|(d, _)| d == dir)
            .expect("every sorted dir came from `order`")
            .1;
        let dir_label = dir.replace('\\', "/");
        out.push_str(&format!("{dir_label}/  ({})\n", files.len()));
        for f in files.iter().take(FIND_PER_DIR_MAX) {
            out.push_str(&format!("  {f}\n"));
        }
        if files.len() > FIND_PER_DIR_MAX {
            out.push_str(&format!("  +{}\n", files.len() - FIND_PER_DIR_MAX));
        }
    }
    if dirs.len() > FIND_TOTAL_DIR_MAX {
        out.push_str(&format!(
            "\n+{} more dirs\n",
            dirs.len() - FIND_TOTAL_DIR_MAX
        ));
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_and_sorts_directories() {
        assert_eq!(
            find("b/2\nb/1\na/9"),
            "3 files in 2 dirs:\n\na/  (1)\n  9\nb/  (2)\n  2\n  1\n"
        );
    }

    #[test]
    fn windows_separators_split_and_render_as_slashes() {
        assert_eq!(find("C:\\a\\x"), "1 files in 1 dirs:\n\nC:/a/  (1)\n  x\n");
    }

    #[test]
    fn a_path_without_a_separator_lands_in_dot() {
        assert_eq!(find("plain"), "1 files in 1 dirs:\n\n./  (1)\n  plain\n");
    }

    #[test]
    fn an_empty_root_segment_becomes_slash() {
        assert_eq!(find("/x"), "1 files in 1 dirs:\n\n//  (1)\n  x\n");
    }

    #[test]
    fn blank_input_is_returned_unchanged() {
        let input = "\n  \n";
        assert_eq!(find(input), input);
    }

    #[test]
    fn caps_per_dir_and_total() {
        let input = (0..15)
            .map(|i| format!("d/f{i}"))
            .chain((0..25).map(|i| format!("e{i}/f")))
            .collect::<Vec<_>>()
            .join("\n");
        let out = find(&input);
        assert!(out.starts_with("40 files in 26 dirs:\n\n"));
        assert!(out.contains("  +5\n"));
        assert!(out.ends_with("\n+6 more dirs\n"));
    }
}
