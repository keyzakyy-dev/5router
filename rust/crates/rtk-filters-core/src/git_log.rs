//! Port of `open-sse/rtk/filters/gitLog.js`.
//!
//! The result is abandoned in two cases the source checks after building it:
//! an empty result falls back to the input, and a result **longer** than the
//! input does too.

use regex::Regex;
use std::sync::OnceLock;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

macro_rules! matcher {
    ($fn_name:ident, $pattern:expr) => {
        fn $fn_name() -> &'static Regex {
            static RE: OnceLock<Regex> = OnceLock::new();
            RE.get_or_init(|| re($pattern))
        }
    };
}

matcher!(commit_header, r"(?i)^commit [0-9a-f]{7,40}$");
matcher!(graph_commit, r"(?i)^[*|/\\ ]+commit [0-9a-f]{7,40}");
matcher!(author_date, r"(?i)^[*|/\\ ]*(Author|Date):");
matcher!(indented_subject, r"^[*|/\\ ]*    \S");
matcher!(stat_summary, r"^\d+ file\w* changed");
matcher!(graph_oneline, r"(?i)^[*|/\\ ]+([0-9a-f]{7,40}\s+.+)");
matcher!(plain_oneline, r"^[0-9a-f]{7,40}\s+");
matcher!(pure_graph, r"^[*|/\\ ]+$");

/// `gitLog(text, maxLines = 200)`.
pub fn git_log(text: &str, max_lines: usize) -> String {
    if text.is_empty() {
        return String::new();
    }

    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    let mut in_commit = false;
    let mut subject_seen = false;

    let push_line = |out: &mut Vec<String>, skipped: &mut usize, l: String| {
        if out.len() < max_lines {
            out.push(l);
        } else {
            *skipped += 1;
        }
    };

    for raw in &lines {
        // `line = raw.trimEnd()` — JS trims the end only.
        let line = raw.trim_end();
        let trimmed = line.trim();

        if commit_header().is_match(trimmed) || graph_commit().is_match(trimmed) {
            in_commit = true;
            subject_seen = false;
            push_line(&mut out, &mut skipped, line.to_string());
            continue;
        }

        if in_commit {
            if author_date().is_match(trimmed) {
                push_line(&mut out, &mut skipped, trimmed.to_string());
                continue;
            }
            if trimmed.is_empty() {
                continue;
            }
            if !subject_seen && indented_subject().is_match(line) {
                push_line(&mut out, &mut skipped, format!("  Subject: {trimmed}"));
                subject_seen = true;
                continue;
            }
            if stat_summary().is_match(trimmed) {
                push_line(&mut out, &mut skipped, format!("  {trimmed}"));
                continue;
            }
            if trimmed.starts_with("diff --git ") {
                push_line(
                    &mut out,
                    &mut skipped,
                    "  ... diff body omitted".to_string(),
                );
                continue;
            }
            continue;
        }

        if let Some(caps) = graph_oneline().captures(trimmed) {
            push_line(&mut out, &mut skipped, caps[1].to_string());
            continue;
        }
        if plain_oneline().is_match(trimmed) {
            push_line(&mut out, &mut skipped, trimmed.to_string());
            continue;
        }
        // Pure graph decoration, no sha — dropped.
        if pure_graph().is_match(trimmed)
            && trimmed.chars().any(|c| matches!(c, '*' | '|' | '/' | '\\'))
        {
            continue;
        }
        push_line(&mut out, &mut skipped, trimmed.to_string());
    }

    if skipped > 0 {
        out.push(format!("... ({skipped} more lines)"));
    }

    let result = out.join("\n");
    if result.is_empty() && !text.is_empty() {
        return text.to_string();
    }
    if result.len() > text.len() {
        return text.to_string();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_empty() {
        assert_eq!(git_log("", 200), "");
    }

    #[test]
    fn a_commit_block_is_rewritten_when_it_shrinks() {
        // A long body so the rewrite is shorter than the input; otherwise the
        // `result.length > input.length` guard returns the input verbatim.
        let input = format!(
            "commit abc1234def\nAuthor: A <a@x>\nDate:   Mon Jan 1\n\n     the subject\n\n 2 files changed, 3 insertions(+)\n{}\n",
            "padding line that the filter drops\n".repeat(20)
        );
        let out = git_log(&input, 200);
        assert!(out.starts_with("commit abc1234def\nAuthor: A <a@x>\nDate:   Mon Jan 1"));
        assert!(out.contains("  Subject: the subject"));
        assert!(out.contains("  2 files changed, 3 insertions(+)"));
    }

    #[test]
    fn an_embedded_diff_body_becomes_one_marker() {
        let input = "commit abc1234def\n\n     s\n\ndiff --git a/x b/x\n@@ -1 +1 @@\n+a\n";
        let out = git_log(input, 200);
        assert!(out.contains("  ... diff body omitted"));
        assert!(!out.contains("@@"));
    }

    #[test]
    fn an_equal_length_result_is_accepted() {
        // The guard is `>`, not `>=`: a same-length result is kept (no trailing
        // newline, so `trimEnd` does not shorten it).
        assert_eq!(
            git_log("abc1234 first\ndef5678 second", 200),
            "abc1234 first\ndef5678 second"
        );
    }

    #[test]
    fn graph_oneline_strips_the_decoration() {
        // Two lines so the shorter rewrite beats the input-length guard.
        let out = git_log("* abc1234 a subject\n* def5678 another subject", 200);
        assert_eq!(out, "abc1234 a subject\ndef5678 another subject");
    }

    #[test]
    fn pure_graph_lines_are_dropped() {
        let input = "* abc1234 s\n|\\\n* def5678 second subject";
        assert_eq!(git_log(input, 200), "abc1234 s\ndef5678 second subject");
    }

    #[test]
    fn a_result_longer_than_the_input_is_discarded() {
        // One short line would gain nothing, but a padded "Subject:" line can
        // exceed the original; the guard returns the input.
        let input = "commit abc1234\n     x\n";
        let out = git_log(input, 200);
        assert_eq!(out, input);
    }

    #[test]
    fn the_line_cap_reports_the_remainder() {
        let input = (0..10)
            .map(|i| format!("abc{i:04} s"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = git_log(&input, 3);
        assert_eq!(out, "abc0000 s\nabc0001 s\nabc0002 s\n... (7 more lines)");
    }
}
