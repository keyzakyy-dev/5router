//! Port of `open-sse/rtk/filters/gitStatus.js`.
//!
//! The porcelain test is `/^[ MADRCU?!][ MADRCU?!] /` — two characters from that
//! class **and** a space at index 2; only then is the rest read as a path.

use crate::{STATUS_MAX_FILES, STATUS_MAX_UNTRACKED};

/// `gitStatus(input)`.
pub fn git_status(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    if lines.is_empty() || (lines.len() == 1 && lines[0].trim().is_empty()) {
        return "Clean working tree".to_string();
    }

    let mut branch = String::new();
    let mut staged_files: Vec<String> = Vec::new();
    let mut modified_files: Vec<String> = Vec::new();
    let mut untracked_files: Vec<String> = Vec::new();
    let mut staged = 0usize;
    let mut modified = 0usize;
    let mut untracked = 0usize;
    let mut conflicts = 0usize;

    for raw in &lines {
        if raw.trim().is_empty() {
            continue;
        }

        // `^On branch (\S+)`
        if let Some(rest) = raw.strip_prefix("On branch ") {
            if let Some(name) = rest.split_whitespace().next() {
                // The regex requires at least one non-space after the prefix, and
                // the captured group stops at the first whitespace.
                branch = name.to_string();
                continue;
            }
        }

        if let Some(rest) = raw.strip_prefix("##") {
            branch = rest.trim_start_matches([' ', '\t']).to_string();
            continue;
        }

        if is_porcelain_line(raw) {
            let x = raw.as_bytes()[0] as char;
            let y = raw.as_bytes()[1] as char;
            let file = raw[3..].to_string();
            // `raw.slice(0, 2) === "??"` (UTF-16 indices; both are ASCII class
            // members so the byte slice matches).
            if &raw[..2] == "??" {
                untracked += 1;
                untracked_files.push(file);
                continue;
            }
            if "MADRC".contains(x) {
                staged += 1;
                staged_files.push(file.clone());
            } else if x == 'U' {
                conflicts += 1;
            }
            if y == 'M' || y == 'D' {
                modified += 1;
                modified_files.push(file);
            }
            continue;
        }

        // `^\s*(modified|new file|deleted|renamed|both modified):\s+(.+)$`
        if let Some((kind, path)) = long_form(raw) {
            match kind.as_str() {
                "both modified" => conflicts += 1,
                "modified" | "deleted" => {
                    modified += 1;
                    modified_files.push(path);
                }
                "new file" | "renamed" => {
                    staged += 1;
                    staged_files.push(path);
                }
                _ => {}
            }
        }
    }

    let mut out = String::new();
    if !branch.is_empty() {
        out.push_str(&format!("* {branch}\n"));
    }
    push_section(
        &mut out,
        '+',
        "Staged",
        staged,
        &staged_files,
        STATUS_MAX_FILES,
    );
    push_section(
        &mut out,
        '~',
        "Modified",
        modified,
        &modified_files,
        STATUS_MAX_FILES,
    );
    push_section(
        &mut out,
        '?',
        "Untracked",
        untracked,
        &untracked_files,
        STATUS_MAX_UNTRACKED,
    );
    if conflicts > 0 {
        out.push_str(&format!("conflicts: {conflicts} files\n"));
    }
    if staged == 0 && modified == 0 && untracked == 0 && conflicts == 0 {
        out.push_str("clean — nothing to commit\n");
    }

    out.trim_end_matches('\n').to_string()
}

fn push_section(
    out: &mut String,
    marker: char,
    label: &str,
    count: usize,
    files: &[String],
    cap: usize,
) {
    if count == 0 {
        return;
    }
    out.push_str(&format!("{marker} {label}: {count} files\n"));
    for f in files.iter().take(cap) {
        out.push_str(&format!("   {f}\n"));
    }
    if files.len() > cap {
        out.push_str(&format!("   ... +{} more\n", files.len() - cap));
    }
}

/// `/^[ MADRCU?!][ MADRCU?!] /` — two class members plus a space.
fn is_porcelain_line(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 3 && is_status_char(bytes[0]) && is_status_char(bytes[1]) && bytes[2] == b' '
}

fn is_status_char(b: u8) -> bool {
    matches!(
        b,
        b' ' | b'M' | b'A' | b'D' | b'R' | b'C' | b'U' | b'?' | b'!'
    )
}

/// `^\s*(modified|new file|deleted|renamed|both modified):\s+(.+)$`.
///
/// `both modified` must be tried before `modified` or the longer alternative
/// would never win — the source's regex alternation has the same requirement.
fn long_form(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim_start();
    for kind in [
        "both modified",
        "modified",
        "new file",
        "deleted",
        "renamed",
    ] {
        if let Some(rest) = trimmed.strip_prefix(kind) {
            if let Some(rest) = rest.strip_prefix(':') {
                let path = rest.trim_start();
                if !path.is_empty() {
                    return Some((kind.to_string(), path.to_string()));
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_early_clean_return_needs_exactly_one_blank_line() {
        // `"".split("\n")` and `"   ".split("\n")` are both a single blank
        // element → early return. `"\n"` is two elements → scanning path.
        // All three measured against the live module.
        assert_eq!(git_status(""), "Clean working tree");
        assert_eq!(git_status("   "), "Clean working tree");
        assert_eq!(git_status("\n"), "clean — nothing to commit");
        assert_eq!(git_status("\n "), "clean — nothing to commit");
    }

    #[test]
    fn porcelain_entries_are_counted_and_grouped() {
        let input = "## main\n M a.js\nM  b.js\n?? c.js\nMM d.js\nAU e.js";
        assert_eq!(
            git_status(input),
            "* main\n+ Staged: 3 files\n   b.js\n   d.js\n   e.js\n~ Modified: 2 files\n   a.js\n   d.js\n? Untracked: 1 files\n   c.js"
        );
    }

    #[test]
    fn long_form_branch_and_entries() {
        let input = "On branch dev\nmodified:   a.js\nnew file:   b.js\nboth modified:   c.js";
        assert_eq!(
            git_status(input),
            "* dev\n+ Staged: 1 files\n   b.js\n~ Modified: 1 files\n   a.js\nconflicts: 1 files"
        );
    }

    #[test]
    fn both_modified_wins_over_modified() {
        let (kind, path) = long_form("both modified: x").expect("matches");
        assert_eq!(kind, "both modified");
        assert_eq!(path, "x");
    }

    #[test]
    fn an_unmatched_input_is_reported_clean() {
        assert_eq!(git_status("just some text"), "clean — nothing to commit");
    }

    #[test]
    fn caps_the_per_section_listing() {
        let input = (0..12)
            .map(|i| format!(" M f{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = git_status(&input);
        assert!(out.contains("~ Modified: 12 files"));
        assert!(out.contains("   ... +2 more"));
    }

    #[test]
    fn a_two_char_line_is_not_porcelain() {
        // Needs the trailing space at index 2.
        assert_eq!(git_status("M\nM "), "clean — nothing to commit");
    }
}
