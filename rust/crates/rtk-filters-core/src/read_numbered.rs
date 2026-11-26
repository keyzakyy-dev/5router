//! Port of `open-sse/rtk/filters/readNumbered.js`.
//!
//! `READ_NUMBERED_LINE_RE` is exported by the source for `autodetect.js`; that
//! consumer is Fase 5, so the pattern is not defined here (ADR-047).

use crate::{SMART_TRUNCATE_HEAD, SMART_TRUNCATE_MIN_LINES, SMART_TRUNCATE_TAIL};

/// `readNumbered(input)`.
pub fn read_numbered(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();
    if lines.len() < SMART_TRUNCATE_MIN_LINES {
        return input.to_string();
    }

    let head = &lines[..SMART_TRUNCATE_HEAD];
    let tail = &lines[lines.len() - SMART_TRUNCATE_TAIL..];
    let cut = lines.len() - head.len() - tail.len();

    let mut out: Vec<&str> = Vec::with_capacity(head.len() + tail.len() + 1);
    out.extend_from_slice(head);
    let marker = format!("... +{cut} lines truncated (file continues)");
    out.push(&marker);
    out.extend_from_slice(tail);
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn below_the_minimum_is_unchanged() {
        let input = "  1|a\n  2|b";
        assert_eq!(read_numbered(input), input);
    }

    #[test]
    fn truncates_the_middle_with_its_own_message() {
        let input = (1..=300)
            .map(|i| format!("  {i}|content"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = read_numbered(&input);
        let lines: Vec<&str> = out.split('\n').collect();
        assert_eq!(lines.len(), SMART_TRUNCATE_HEAD + SMART_TRUNCATE_TAIL + 1);
        assert_eq!(
            lines[SMART_TRUNCATE_HEAD],
            "... +120 lines truncated (file continues)"
        );
    }
}
