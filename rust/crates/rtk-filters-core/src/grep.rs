//! Port of `open-sse/rtk/filters/grep.js`.

use crate::GREP_PER_FILE_MAX;

/// `grep(input)` — `file:lineno:content` lines (split on the first two colons),
/// grouped per file, sorted, capped at [`GREP_PER_FILE_MAX`] matches per file.
///
/// `total == 0` returns the input unchanged.
pub fn grep(input: &str) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut by_file: Vec<(String, Vec<(String, String)>)> = Vec::new();
    let mut total = 0usize;

    for line in input.split('\n') {
        let Some(first) = line.find(':') else {
            continue;
        };
        let Some(second_rel) = line[first + 1..].find(':') else {
            continue;
        };
        let second = first + 1 + second_rel;
        let file = &line[..first];
        let line_num = &line[first + 1..second];
        let content = &line[second + 1..];
        // `parts[1].parse::<usize>().is_ok()` — digits only, no sign/space.
        if line_num.is_empty() || !line_num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        total += 1;
        match order.iter().position(|f| f == file) {
            Some(idx) => by_file[idx]
                .1
                .push((line_num.to_string(), content.to_string())),
            None => {
                order.push(file.to_string());
                by_file.push((
                    file.to_string(),
                    vec![(line_num.to_string(), content.to_string())],
                ));
            }
        }
    }

    if total == 0 {
        return input.to_string();
    }

    let mut files: Vec<String> = order.clone();
    files.sort();

    let mut out = format!("{total} matches in {}F:\n\n", files.len());
    for file in &files {
        let matches = &by_file
            .iter()
            .find(|(f, _)| f == file)
            .expect("every sorted file came from `order`")
            .1;
        out.push_str(&format!("[file] {file} ({}):\n", matches.len()));
        for (line_num, content) in matches.iter().take(GREP_PER_FILE_MAX) {
            // `{:>4}` — right-align in four columns, wider numbers untouched.
            out.push_str(&format!("  {line_num:>4}: {}\n", content.trim()));
        }
        if matches.len() > GREP_PER_FILE_MAX {
            out.push_str(&format!("  +{}\n", matches.len() - GREP_PER_FILE_MAX));
        }
        out.push('\n');
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_sorts_and_right_aligns() {
        assert_eq!(
            grep("b.js:12:  x \na.js:7:y\nb.js:3:z"),
            "3 matches in 2F:\n\n[file] a.js (1):\n     7: y\n\n[file] b.js (2):\n    12: x\n     3: z\n\n"
        );
    }

    #[test]
    fn only_the_first_two_colons_split() {
        assert_eq!(
            grep("f:1:a:b:c"),
            "1 matches in 1F:\n\n[file] f (1):\n     1: a:b:c\n\n"
        );
    }

    #[test]
    fn non_numeric_line_numbers_are_skipped() {
        let input = "f:x:y\nf: 1:y\nf:-1:y";
        assert_eq!(grep(input), input);
    }

    #[test]
    fn a_line_without_two_colons_is_skipped() {
        let input = "no colons\nf:1";
        assert_eq!(grep(input), input);
    }

    #[test]
    fn caps_matches_per_file() {
        let input = (1..=15)
            .map(|i| format!("f:{i}:c{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let out = grep(&input);
        assert!(out.contains("[file] f (15):"));
        assert!(out.contains("\n  +5\n"));
    }
}
