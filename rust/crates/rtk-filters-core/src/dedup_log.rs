//! Port of `open-sse/rtk/filters/dedupLog.js`.

use crate::DEDUP_LINE_MAX;

/// `dedupLog(input)` — collapse consecutive duplicate lines, keep at most one
/// blank in a row, and stop at [`DEDUP_LINE_MAX`] collected lines.
pub fn dedup_log(input: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut prev: Option<&str> = None;
    let mut run_count: usize = 0;
    let mut blank_streak: usize = 0;

    // `flushRun` emits the placeholder for a completed run of duplicates.
    let flush = |out: &mut Vec<String>, prev: Option<&str>, run_count: usize| {
        if prev.is_some() && run_count > 1 {
            out.push(format!("  ... ({} duplicate lines)", run_count - 1));
        }
    };

    for line in input.split('\n') {
        if line.trim().is_empty() {
            if blank_streak < 1 {
                out.push(line.to_string());
            }
            blank_streak += 1;
            flush(&mut out, prev, run_count);
            prev = None;
            run_count = 0;
            continue;
        }
        blank_streak = 0;
        if Some(line) == prev {
            run_count += 1;
            continue;
        }
        flush(&mut out, prev, run_count);
        out.push(line.to_string());
        prev = Some(line);
        run_count = 1;
        if out.len() >= DEDUP_LINE_MAX {
            out.push(format!("... (truncated at {DEDUP_LINE_MAX} lines)"));
            return out.join("\n");
        }
    }
    flush(&mut out, prev, run_count);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_runs_and_reports_the_extra_count() {
        assert_eq!(dedup_log("a\na\na\nb"), "a\n  ... (2 duplicate lines)\nb");
    }

    #[test]
    fn a_blank_line_ends_a_run() {
        // The blank line flushes the run first, so the placeholder follows it.
        assert_eq!(
            dedup_log("a\na\n\n a"),
            "a\n\n  ... (1 duplicate lines)\n a"
        );
    }

    #[test]
    fn only_one_blank_is_kept_in_a_row() {
        assert_eq!(dedup_log("a\n\n\n\nb"), "a\n\nb");
    }

    #[test]
    fn identical_lines_split_by_a_blank_are_not_a_run() {
        assert_eq!(dedup_log("a\n\na"), "a\n\na");
    }

    #[test]
    fn truncates_at_the_cap() {
        let input = (0..DEDUP_LINE_MAX + 50)
            .map(|i| format!("l{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = dedup_log(&input);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), DEDUP_LINE_MAX + 1);
        assert_eq!(
            lines[DEDUP_LINE_MAX],
            format!("... (truncated at {DEDUP_LINE_MAX} lines)")
        );
    }
}
