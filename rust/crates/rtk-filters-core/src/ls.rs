//! Port of `open-sse/rtk/filters/ls.js`.
//!
//! `parseLsLine` splits on the month/day/year-or-time date field; everything
//! after the match is the name, and the rightmost integer **before** the date
//! is the size. `Number(x)` accepts forms `parseInt` does not (`1e3`, `0x10`),
//! but the guard `String(n) === part` rejects them, so only plain integers
//! survive — reproduced by requiring a plain decimal integer that round-trips.

use regex::Regex;
use std::sync::OnceLock;

use crate::{LS_EXT_SUMMARY_TOP, LS_NOISE_DIRS};

fn ls_date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s+(Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)\s+\d{1,2}\s+(\d{4}|\d{2}:\d{2})\s+")
            .expect("static regex")
    })
}

/// `humanSize(bytes)` — one decimal, `M`/`K`/`B`.
fn human_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1}M", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1}K", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

/// The `{ fileType, size, name }` `parseLsLine` returns, or `None`.
fn parse_ls_line(line: &str) -> Option<(char, u64, String)> {
    let m = ls_date_re().find(line)?;
    let name = line[m.end()..].to_string();
    let before_date = &line[..m.start()];
    let before_parts: Vec<&str> = before_date.split_whitespace().collect();
    if before_parts.len() < 4 {
        return None;
    }

    let file_type = before_parts[0].chars().next().unwrap_or('?');

    // Rightmost plain integer before the date.
    let mut size = 0u64;
    for part in before_parts.iter().rev() {
        if let Some(n) = parse_plain_integer(part) {
            size = n;
            break;
        }
    }
    Some((file_type, size, name))
}

/// `Number(x)` … `Number.isInteger(n) && String(n) === x`.
///
/// `String(n) === x` is what rejects `1e3`, `0x10`, `+1`, `01` and `1.0`.
fn parse_plain_integer(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Leading zeros do not round-trip through `String(n)`.
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse::<u64>().ok()
}

/// `ls(input)` — compact "name/ (dirs)\nname  size" plus a summary line.
pub fn ls(input: &str) -> String {
    let mut dirs: Vec<String> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    let mut ext_order: Vec<String> = Vec::new();
    let mut ext_counts: Vec<usize> = Vec::new();

    for line in input.split('\n') {
        if line.starts_with("total ") || line.is_empty() {
            continue;
        }
        let Some((file_type, size, name)) = parse_ls_line(line) else {
            continue;
        };
        if name == "." || name == ".." {
            continue;
        }
        if LS_NOISE_DIRS.contains(&name.as_str()) {
            continue;
        }

        if file_type == 'd' {
            dirs.push(name);
        } else if file_type == '-' || file_type == 'l' {
            let dot = name.rfind('.');
            let ext = match dot {
                Some(i) if i > 0 => name[i..].to_string(),
                _ => "no ext".to_string(),
            };
            match ext_order.iter().position(|e| e == &ext) {
                Some(idx) => ext_counts[idx] += 1,
                None => {
                    ext_order.push(ext);
                    ext_counts.push(1);
                }
            }
            files.push((name, human_size(size)));
        }
    }

    if dirs.is_empty() && files.is_empty() {
        return input.to_string();
    }

    let mut out = String::new();
    for d in &dirs {
        out.push_str(&format!("{d}/\n"));
    }
    for (name, size) in &files {
        out.push_str(&format!("{name}  {size}\n"));
    }

    let mut summary = format!("\nSummary: {} files, {} dirs", files.len(), dirs.len());
    if !ext_order.is_empty() {
        // `sort((a, b) => b[1] - a[1])` — descending count; V8's sort is stable,
        // so equal counts keep first-seen order.
        let mut by_ext: Vec<(String, usize)> = ext_order
            .iter()
            .cloned()
            .zip(ext_counts.iter().copied())
            .collect();
        // Descending count; stable, so equal counts keep first-seen order.
        by_ext.sort_by_key(|(_, c)| std::cmp::Reverse(*c));

        let parts: Vec<String> = by_ext
            .iter()
            .take(LS_EXT_SUMMARY_TOP)
            .map(|(e, c)| format!("{c} {e}"))
            .collect();
        summary.push_str(&format!(" ({})", parts.join(", ")));
        // The source appends `, +N more` *inside* the parentheses — see
        // `summary += \`, +N more\`` before the closing `")"`.
        if by_ext.len() > LS_EXT_SUMMARY_TOP {
            // Rebuild to place the suffix before the closing paren.
            let inner = parts.join(", ");
            summary = format!(
                "\nSummary: {} files, {} dirs ({inner}, +{} more)",
                files.len(),
                dirs.len(),
                by_ext.len() - LS_EXT_SUMMARY_TOP
            );
        }
    }

    format!("{out}{summary}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(perms: &str, size: &str, name: &str) -> String {
        format!("{perms} 1 user group {size:>6} Jan  2 03:04 {name}")
    }

    #[test]
    fn parses_files_and_dirs_and_summarises() {
        let input = format!(
            "total 8\n{}\n{}\n",
            line("-rw-r--r--", "1024", "a.txt"),
            line("drwxr-xr-x", "4096", "sub"),
        );
        let out = ls(&input);
        assert!(out.starts_with("sub/\na.txt  1.0K\n"));
        assert!(out.contains("\nSummary: 1 files, 1 dirs (1 .txt)"));
    }

    #[test]
    fn noise_directories_are_skipped() {
        let input = line("drwxr-xr-x", "4096", "node_modules");
        assert_eq!(ls(&input), input);
    }

    #[test]
    fn dot_and_dotdot_are_skipped() {
        let input = format!(
            "{}\n{}",
            line("drwxr-xr-x", "4096", "."),
            line("drwxr-xr-x", "4096", "..")
        );
        assert_eq!(ls(&input), input);
    }

    #[test]
    fn the_rightmost_integer_before_the_date_is_the_size() {
        let one = "drwxr-xr-x 3 1000 1000  4096 Jan  2 03:04 d";
        assert_eq!(parse_ls_line(one), Some(('d', 4096, "d".to_string())));
    }

    #[test]
    fn only_plain_integers_count_as_a_size() {
        assert_eq!(parse_plain_integer("1024"), Some(1024));
        for rejected in ["1e3", "0x10", "+1", "01", "1.0", "-1", ""] {
            assert_eq!(parse_plain_integer(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn human_size_boundaries() {
        assert_eq!(human_size(0), "0B");
        assert_eq!(human_size(1023), "1023B");
        assert_eq!(human_size(1024), "1.0K");
        assert_eq!(human_size(1_048_575), "1024.0K");
        assert_eq!(human_size(1_048_576), "1.0M");
    }

    #[test]
    fn a_line_without_enough_leading_fields_is_skipped() {
        assert_eq!(parse_ls_line("Jan  2 03:04 x"), None);
        assert_eq!(parse_ls_line("no date here"), None);
    }
}
