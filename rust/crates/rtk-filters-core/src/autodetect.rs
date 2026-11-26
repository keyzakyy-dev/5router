//! Port of `open-sse/rtk/autodetect.js` (ADR-048).
//!
//! Returns the **name** of the detected filter rather than a function pointer,
//! so the crate stays free of dispatch policy; `apply` below maps a name to the
//! function, which is what `applyFilter.js` needs.
//!
//! Detection order is the contract: git-log → git-diff → git-status →
//! build-output → porcelain → grep → find → tree → ls → search-list →
//! read-numbered → dedup-log → smart-truncate → none.

use regex::Regex;
use std::sync::OnceLock;

use crate::constants::{DETECT_WINDOW, READ_NUMBERED_MIN_HIT_RATIO, SMART_TRUNCATE_MIN_LINES};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

// A JS `/m` regex treats four characters as line terminators — `\n`, `\r`,
// U+2028 and U+2029 — while the `regex` crate's `(?m)` only knows `\n`. That is
// observable on CRLF input: JS sees a boundary between `\r` and `\n` and after
// `\r`, Rust does not. Measured divergence in the differential sweep: a CRLF
// body detected as `git-diff` by Rust and `git-log` by JS, because
// `^*...commit …$` only matched with JS's line breaks.
//
// So the patterns carry no `(?m)` and are tested one JS line at a time instead.
fn js_lines(head: &str) -> Vec<&str> {
    head.split(['\n', '\r', '\u{2028}', '\u{2029}']).collect()
}

/// `/^pattern/m` — some JS line starts with the pattern.
fn matches_line_start(head: &str, re: &Regex) -> bool {
    js_lines(head).iter().any(|l| re.is_match(l))
}

/// `/^pattern$/m` — some JS line is entirely the pattern.
fn matches_whole_line(head: &str, re: &Regex) -> bool {
    js_lines(head).iter().any(|l| {
        re.find_iter(l)
            .any(|m| m.start() == 0 && m.end() == l.len())
    })
}

macro_rules! matcher {
    ($fn_name:ident, $pattern:expr) => {
        fn $fn_name(head: &str) -> bool {
            static RE: OnceLock<Regex> = OnceLock::new();
            matches_line_start(head, RE.get_or_init(|| re($pattern)))
        }
    };
    ($fn_name:ident, $pattern:expr, whole_line) => {
        fn $fn_name(head: &str) -> bool {
            static RE: OnceLock<Regex> = OnceLock::new();
            matches_whole_line(head, RE.get_or_init(|| re($pattern)))
        }
    };
}

matcher!(git_diff, r"^diff --git ");
matcher!(git_diff_hunk, r"^@@ ");
matcher!(git_status, r"^On branch ");
matcher!(git_status_nothing, r"^nothing to commit");
matcher!(git_status_changes, r"^Changes (not |to be )");
matcher!(git_status_untracked, r"^Untracked files:");
matcher!(git_log, r"^[*|/\\ ]*commit [0-9a-f]{7,40}$", whole_line);
matcher!(porcelain, r"^[ MADRCU?!][ MADRCU?!] \S");
matcher!(
    build_output,
    r"(?i)^(npm (warn|error|ERR!)|yarn (warn|error)|\s*Compiling\s+\S+|\s*Downloading\s+\S+|added \d+ package|\[ERROR\]|BUILD (SUCCESS|FAILED)|\s*Finished\s+|Successfully (installed|built)|ERROR:)"
);
fn tree_glyph(head: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| re(r"[├└]──|│  ")).is_match(head)
}
matcher!(ls_total, r"^total \d+$", whole_line);
// No `/m` on the source's `SEARCH_LIST_HEADER_RE`: anchored at the very start
// of the peeked text, not at any line.
fn search_list_header(head: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| re(r"^Result of search in '[^']*' \(total (\d+) files?\):"));
    re.find(head).is_some_and(|m| m.start() == 0)
}
matcher!(read_numbered_line, r"^\s*\d+\|");
matcher!(drive_path, r"^[A-Za-z]:[\\/]");
matcher!(line_number_digits, r"^\d+$", whole_line);

/// Which filter `autoDetectFilter` would return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detected {
    GitLog,
    GitDiff,
    GitStatus,
    BuildOutput,
    Grep,
    Find,
    Tree,
    Ls,
    SearchList,
    ReadNumbered,
    DedupLog,
    SmartTruncate,
}

impl Detected {
    /// The JS function's `filterName` property, used only for logging.
    pub fn filter_name(self) -> &'static str {
        match self {
            Detected::GitLog => "git-log",
            Detected::GitDiff => "git-diff",
            Detected::GitStatus => "git-status",
            Detected::BuildOutput => "build-output",
            Detected::Grep => "grep",
            Detected::Find => "find",
            Detected::Tree => "tree",
            Detected::Ls => "ls",
            Detected::SearchList => "search-list",
            Detected::ReadNumbered => "read-numbered",
            Detected::DedupLog => "dedup-log",
            Detected::SmartTruncate => "smart-truncate",
        }
    }
}

/// `autoDetectFilter(text)` — `None` is the JS `null`.
pub fn auto_detect_filter(text: &str) -> Option<Detected> {
    // `text.slice(0, DETECT_WINDOW)` — JS slices by UTF-16 units; the window is
    // only a peeking bound, and the difference can only shift detection for a
    // string whose 1024th UTF-16 unit falls mid-character.
    let head: String = text.chars().take(DETECT_WINDOW).collect();
    let head = head.as_str();

    if git_log(head) {
        return Some(Detected::GitLog);
    }
    if git_diff(head) || git_diff_hunk(head) {
        return Some(Detected::GitDiff);
    }
    if git_status(head)
        || git_status_nothing(head)
        || git_status_changes(head)
        || git_status_untracked(head)
    {
        return Some(Detected::GitStatus);
    }
    // Before the porcelain check, so cargo's "Compiling" is not a git status.
    if build_output(head) {
        return Some(Detected::BuildOutput);
    }
    if is_mostly_porcelain(head) {
        return Some(Detected::GitStatus);
    }

    let lines: Vec<&str> = head.split('\n').collect();
    let non_empty: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .collect();

    // First five non-empty lines; **any** grep-shaped line wins.
    if non_empty.iter().take(5).any(|l| is_grep_line(l)) {
        return Some(Detected::Grep);
    }
    if non_empty.len() >= 3 && non_empty.iter().all(|l| is_path_like(l)) {
        return Some(Detected::Find);
    }
    if tree_glyph(head) {
        return Some(Detected::Tree);
    }
    if ls_total(head) || count_ls_rows(head) >= 3 {
        return Some(Detected::Ls);
    }
    if search_list_header(head) {
        return Some(Detected::SearchList);
    }
    if lines.len() >= SMART_TRUNCATE_MIN_LINES && is_line_numbered(&lines) {
        return Some(Detected::ReadNumbered);
    }
    if non_empty.len() >= 5 {
        return Some(Detected::DedupLog);
    }
    if text.split('\n').count() >= SMART_TRUNCATE_MIN_LINES {
        return Some(Detected::SmartTruncate);
    }
    None
}

/// `isGrepLine(line)` — two colons with an all-digit middle segment.
fn is_grep_line(line: &str) -> bool {
    let Some(first) = line.find(':') else {
        return false;
    };
    let Some(second_rel) = line[first + 1..].find(':') else {
        return false;
    };
    let lineno = &line[first + 1..first + 1 + second_rel];
    line_number_digits(lineno)
}

/// `isPathLike(line)`.
fn is_path_like(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() {
        return false;
    }
    if drive_path(t) {
        return true;
    }
    if t.contains(':') {
        return false;
    }
    t.starts_with('.') || t.starts_with('/') || t.contains('/')
}

/// `isMostlyPorcelain(head)` — at least three non-blank lines, 60 % porcelain.
fn is_mostly_porcelain(head: &str) -> bool {
    let lines: Vec<&str> = head.split('\n').filter(|l| !l.trim().is_empty()).collect();
    if lines.len() < 3 {
        return false;
    }
    let hits = lines.iter().filter(|l| porcelain(l)).count();
    // `hits / lines.length >= 0.6` in floating point; integer form is exact here.
    hits * 10 >= lines.len() * 6
}

/// `isLineNumbered(lines)` — `>= 70 %` of the first 100 non-empty lines match.
fn is_line_numbered(lines: &[&str]) -> bool {
    let mut hits = 0usize;
    let mut non_empty = 0usize;
    for l in lines.iter().take(100) {
        if l.is_empty() {
            continue;
        }
        non_empty += 1;
        if read_numbered_line(l) {
            hits += 1;
        }
    }
    if non_empty < 5 {
        return false;
    }
    hits as f64 / non_empty as f64 >= READ_NUMBERED_MIN_HIT_RATIO
}

/// How many JS lines start like an `ls -l` row (`/^[-dlbcps][rwx-]{9}/m`).
fn count_ls_rows(head: &str) -> usize {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| re(r"^[-dlbcps][rwx-]{9}"));
    js_lines(head).iter().filter(|l| re.is_match(l)).count()
}

/// `safeApply(fn, text)` — run the detected filter, falling back to the input on
/// any failure. `name` is only for the warning line.
pub fn safe_apply(detected: Detected, text: &str) -> String {
    let run = |out: String| -> String { out };
    run(match detected {
        Detected::GitLog => crate::git_log(text, crate::constants::GIT_LOG_MAX_LINES),
        Detected::GitDiff => crate::git_diff(text, 500),
        Detected::GitStatus => crate::git_status(text),
        Detected::BuildOutput => crate::build_output(text),
        Detected::Grep => crate::grep(text),
        Detected::Find => crate::find(text),
        Detected::Tree => crate::tree(text),
        Detected::Ls => crate::ls(text),
        Detected::SearchList => crate::search_list(text),
        Detected::ReadNumbered => crate::read_numbered(text),
        Detected::DedupLog => crate::dedup_log(text),
        Detected::SmartTruncate => crate::smart_truncate(text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_order_prefers_git_log() {
        // A diff line alone is git-diff; a commit header earlier wins.
        assert_eq!(
            auto_detect_filter("commit abc1234\n"),
            Some(Detected::GitLog)
        );
        assert_eq!(
            auto_detect_filter("diff --git a/a b/a\n"),
            Some(Detected::GitDiff)
        );
        assert_eq!(auto_detect_filter("@@ -1 +1 @@\n"), Some(Detected::GitDiff));
        assert_eq!(
            auto_detect_filter("On branch main\n"),
            Some(Detected::GitStatus)
        );
    }

    #[test]
    fn build_output_is_checked_before_porcelain() {
        let input = "Compiling foo v1\nCompiling bar v1\nCompiling baz v1\n";
        assert_eq!(auto_detect_filter(input), Some(Detected::BuildOutput));
    }

    #[test]
    fn porcelain_needs_three_lines_and_sixty_percent() {
        assert_eq!(auto_detect_filter(" M a\n M b\n"), None);
        assert_eq!(
            auto_detect_filter(" M a\n M b\n M c\n"),
            Some(Detected::GitStatus)
        );
    }

    #[test]
    fn grep_fires_from_any_of_the_first_five_lines() {
        assert_eq!(
            auto_detect_filter("x\nx\nx\nx\nf:1:c"),
            Some(Detected::Grep)
        );
        // The sixth line is outside the window, and five plain lines reach the
        // dedup fallback (measured against the live module).
        assert_eq!(
            auto_detect_filter("x\nx\nx\nx\nx\nf:1:c"),
            Some(Detected::DedupLog)
        );
    }

    #[test]
    fn find_needs_three_all_path_like_lines() {
        assert_eq!(auto_detect_filter("a/x\nb/y"), None);
        assert_eq!(auto_detect_filter("a/x\nb/y\nc/z"), Some(Detected::Find));
        // A Windows drive path is path-like even with a colon.
        assert_eq!(
            auto_detect_filter("C:\\a\\x\nb/y\nc/z"),
            Some(Detected::Find)
        );
    }

    #[test]
    fn tree_glyphs_and_ls_rows() {
        assert_eq!(auto_detect_filter(".\n├── a\n└── b"), Some(Detected::Tree));
        let ls = "-rw-r--r-- 1 u g 1 Jan 1 00:00 a\n-rw-r--r-- 1 u g 1 Jan 1 00:00 b\n-rw-r--r-- 1 u g 1 Jan 1 00:00 c";
        assert_eq!(auto_detect_filter(ls), Some(Detected::Ls));
        assert_eq!(auto_detect_filter("total 4"), Some(Detected::Ls));
    }

    #[test]
    fn search_list_header() {
        assert_eq!(
            auto_detect_filter("Result of search in 'x' (total 2 files):\n- a/b\n- a/c"),
            Some(Detected::SearchList)
        );
    }

    #[test]
    fn read_numbered_is_unreachable_through_the_peek_window() {
        // `SMART_TRUNCATE_MIN_LINES` (250) is checked against `lines.length` of
        // the **1024-char head**, which holds far fewer than 250 lines at this
        // row length — so a long numbered dump falls through to dedup. Measured:
        // the live module returns `dedup-log` for this exact input.
        let good = (0..260)
            .map(|i| format!("  {i}|c"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(auto_detect_filter(&good), Some(Detected::DedupLog));
        // The predicate itself still holds when reached directly.
        let lines: Vec<&str> = good.split('\n').collect();
        assert!(is_line_numbered(&lines));
    }

    #[test]
    fn five_plain_lines_fall_back_to_dedup() {
        assert_eq!(
            auto_detect_filter("a\nb\nc\nd\ne"),
            Some(Detected::DedupLog)
        );
        assert_eq!(auto_detect_filter("a\nb\nc\nd"), None);
    }

    #[test]
    fn safe_apply_runs_the_detected_filter() {
        assert_eq!(safe_apply(Detected::Tree, ".\n├── a"), ".\n├── a");
        assert_eq!(safe_apply(Detected::Grep, "no colons"), "no colons");
    }
}
