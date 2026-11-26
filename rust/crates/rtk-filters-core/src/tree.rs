//! Port of `open-sse/rtk/filters/tree.js`.
//!
//! Source quirk kept: the summary test is a *substring* test
//! (`line.includes("director") && line.includes("file")`), not a regex, so it
//! also drops unrelated lines that happen to contain both words.

use crate::TREE_MAX_LINES;

/// `tree(input)`.
pub fn tree(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    let mut filtered: Vec<&str> = Vec::new();

    for line in lines {
        if line.contains("director") && line.contains("file") {
            continue;
        }
        // Drop leading blanks only.
        if line.trim().is_empty() && filtered.is_empty() {
            continue;
        }
        filtered.push(line);
    }

    while filtered.last().is_some_and(|l| l.trim().is_empty()) {
        filtered.pop();
    }

    if filtered.len() > TREE_MAX_LINES {
        let cut = filtered.len() - TREE_MAX_LINES;
        return format!(
            "{}\n... +{cut} more lines",
            filtered[..TREE_MAX_LINES].join("\n")
        );
    }

    filtered.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drops_summary_and_surrounding_blanks() {
        let input = "\n\n.\n├── a.txt\n└── b\n\n5 directories, 23 files\n\n";
        assert_eq!(tree(input), ".\n├── a.txt\n└── b");
    }

    #[test]
    fn summary_match_is_a_substring_test() {
        // Both "director" and "file" present, in that order — dropped even
        // though it is not a real summary line.
        let input = "a\nmy director file\nb";
        assert_eq!(tree(input), "a\nb");
    }

    #[test]
    fn caps_long_trees() {
        let input = (1..=250)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = tree(&input);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), TREE_MAX_LINES + 1);
        assert_eq!(lines[TREE_MAX_LINES], "... +50 more lines");
    }
}
