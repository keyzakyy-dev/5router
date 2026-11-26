//! Port of `open-sse/rtk/filters/smartTruncate.js`.

use crate::{SMART_TRUNCATE_HEAD, SMART_TRUNCATE_MIN_LINES, SMART_TRUNCATE_TAIL};

/// `smartTruncate(input)` — keep HEAD + TAIL lines, replace the middle with
/// `"... +N lines truncated"`. Below the minimum line count the input is
/// returned **unchanged** (same string, not a re-join).
pub fn smart_truncate(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    if lines.len() < SMART_TRUNCATE_MIN_LINES {
        return input.to_string();
    }

    let head = &lines[..SMART_TRUNCATE_HEAD];
    let tail = &lines[lines.len() - SMART_TRUNCATE_TAIL..];
    let cut = lines.len() - head.len() - tail.len();

    let mut out: Vec<&str> = Vec::with_capacity(head.len() + tail.len() + 1);
    out.extend_from_slice(head);
    let marker = format!("... +{cut} lines truncated");
    out.push(&marker);
    out.extend_from_slice(tail);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_the_minimum_is_returned_unchanged() {
        let input = "a\nb\nc";
        assert_eq!(smart_truncate(input), input);
        // `split('\n')` on `"x\n"*N` gives N+1 elements, so 248 repeats is 249
        // lines — one under the 250 threshold.
        let just_under = "x\n".repeat(SMART_TRUNCATE_MIN_LINES - 2);
        assert_eq!(smart_truncate(&just_under), just_under);
    }

    #[test]
    fn keeps_head_and_tail_and_counts_the_cut() {
        let input = (1..=300)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let out = smart_truncate(&input);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), SMART_TRUNCATE_HEAD + SMART_TRUNCATE_TAIL + 1);
        assert_eq!(lines[0], "1");
        assert_eq!(lines[SMART_TRUNCATE_HEAD - 1], "120");
        assert_eq!(lines[SMART_TRUNCATE_HEAD], "... +120 lines truncated");
        assert_eq!(lines[SMART_TRUNCATE_HEAD + 1], "241");
        assert_eq!(lines.last(), Some(&"300"));
    }
}
