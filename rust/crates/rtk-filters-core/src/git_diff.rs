//! Port of `open-sse/rtk/filters/gitDiff.js`.
//!
//! The source's `outer:` loop breaks once the **result** reaches `maxLines`,
//! not once an input line is consumed; the break happens after the current line
//! has been handled. Reproduced exactly, including the trailing `+N -N` lines
//! that may push the result past the cap.

use crate::GIT_DIFF_HUNK_MAX_LINES;

/// `gitDiff(diff, maxLines = 500)`.
pub fn git_diff(diff: &str, max_lines: usize) -> String {
    let mut result: Vec<String> = Vec::new();
    let mut current_file = String::new();
    let mut added: usize = 0;
    let mut removed: usize = 0;
    let mut in_hunk = false;
    let mut hunk_shown: usize = 0;
    let mut hunk_skipped: usize = 0;
    let mut was_truncated = false;

    for line in diff.split('\n') {
        if line.starts_with("diff --git") {
            if hunk_skipped > 0 {
                result.push(format!("  ... ({hunk_skipped} lines truncated)"));
                was_truncated = true;
                hunk_skipped = 0;
            }
            if !current_file.is_empty() && (added > 0 || removed > 0) {
                result.push(format!("  +{added} -{removed}"));
            }
            // `line.split(" b/")` → take from index 1 and rejoin with " b/".
            let parts: Vec<&str> = line.split(" b/").collect();
            current_file = if parts.len() > 1 {
                parts[1..].join(" b/")
            } else {
                "unknown".to_string()
            };
            result.push(format!("\n{current_file}"));
            added = 0;
            removed = 0;
            in_hunk = false;
            hunk_shown = 0;
        } else if line.starts_with("@@") {
            if hunk_skipped > 0 {
                result.push(format!("  ... ({hunk_skipped} lines truncated)"));
                was_truncated = true;
                hunk_skipped = 0;
            }
            in_hunk = true;
            hunk_shown = 0;
            result.push(format!("  {line}"));
        } else if in_hunk {
            let is_add = line.starts_with('+') && !line.starts_with("+++");
            let is_del = line.starts_with('-') && !line.starts_with("---");
            if is_add {
                added += 1;
                if hunk_shown < GIT_DIFF_HUNK_MAX_LINES {
                    result.push(format!("  {line}"));
                    hunk_shown += 1;
                } else {
                    hunk_skipped += 1;
                }
            } else if is_del {
                removed += 1;
                if hunk_shown < GIT_DIFF_HUNK_MAX_LINES {
                    result.push(format!("  {line}"));
                    hunk_shown += 1;
                } else {
                    hunk_skipped += 1;
                }
            } else if hunk_shown < GIT_DIFF_HUNK_MAX_LINES && !line.starts_with('\\') {
                // Context lines before the first shown line are dropped
                // (`hunkShown > 0` guard) — a hunk whose first line is context
                // loses it.
                if hunk_shown > 0 {
                    result.push(format!("  {line}"));
                    hunk_shown += 1;
                }
            }
        }

        if result.len() >= max_lines {
            result.push("\n... (more changes truncated)".into());
            was_truncated = true;
            break;
        }
    }

    if hunk_skipped > 0 {
        result.push(format!("  ... ({hunk_skipped} lines truncated)"));
        was_truncated = true;
    }
    if !current_file.is_empty() && (added > 0 || removed > 0) {
        result.push(format!("  +{added} -{removed}"));
    }
    if was_truncated {
        result.push("[full diff: rtk git diff --no-compact]".into());
    }

    result.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_file_and_hunk_headers_with_counts() {
        let diff = "diff --git a/x.txt b/x.txt\n@@ -1,2 +1,2 @@\n-old\n+new\n context\ndiff --git a/y.txt b/y.txt\n@@ -1 +1 @@\n-a\n+b";
        assert_eq!(
            git_diff(diff, 500),
            "\nx.txt\n  @@ -1,2 +1,2 @@\n  -old\n  +new\n   context\n  +1 -1\n\ny.txt\n  @@ -1 +1 @@\n  -a\n  +b\n  +1 -1"
        );
    }

    #[test]
    fn the_first_context_line_of_a_hunk_is_dropped() {
        // `hunkShown > 0` guard: a context line before any +/- is not emitted.
        let diff = "diff --git a/x b/x\n@@ -1 +1 @@\n context\n+x";
        assert_eq!(git_diff(diff, 500), "\nx\n  @@ -1 +1 @@\n  +x\n  +1 -0");
    }

    #[test]
    fn a_hunk_is_capped_and_reports_skipped_lines() {
        let added: String = (0..150).map(|i| format!("+l{i}\n")).collect();
        let diff = format!("diff --git a/x b/x\n@@ -1 +1 @@\n{added}");
        let out = git_diff(&diff, 500);
        assert!(out.contains(&format!(
            "  ... ({} lines truncated)",
            150 - GIT_DIFF_HUNK_MAX_LINES
        )));
        assert!(out.ends_with("[full diff: rtk git diff --no-compact]"));
    }

    #[test]
    fn truncation_marker_stops_the_loop() {
        let body: String = (0..20).map(|i| format!("+l{i}\n")).collect();
        let diff = format!("diff --git a/x b/x\n@@ -1 +1 @@\n{body}");
        let out = git_diff(&diff, 5);
        assert!(out.contains("... (more changes truncated)"));
        assert!(out.ends_with("[full diff: rtk git diff --no-compact]"));
    }

    #[test]
    fn a_diff_without_a_b_slash_names_the_file_unknown() {
        assert_eq!(git_diff("diff --git weird", 500), "\nunknown");
    }
}
