//! Port of `open-sse/rtk/filters/buildOutput.js`.
//!
//! Every test is written as the same regex the source uses, so branch order and
//! case-insensitivity are copied rather than re-derived. `\s` in JS covers more
//! than `\s` in the `regex` crate for some Unicode spaces; inputs here are build
//! logs, and the crosscheck pins the difference rather than assuming it away.

use regex::Regex;
use std::sync::OnceLock;

/// `DEPRECATION_KEEP` — deprecation lines echoed verbatim.
const DEPRECATION_KEEP: usize = 3;
/// Warnings echoed verbatim; the rest are counted.
const WARNING_KEEP: usize = 5;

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

matcher!(cargo_err_cont, r"^\s*(-->|\||\d+\s*\||=)");
matcher!(npm_err, r"(?i)^npm (ERR!|error)");
matcher!(yarn_error, r"(?i)^yarn error");
matcher!(deprecated, r"(?i)^npm warn deprecated");
matcher!(npm_warn, r"(?i)^npm warn");
matcher!(yarn_warn, r"(?i)^yarn warn");
matcher!(rust_error, r"(?i)^error(\[|:)");
matcher!(rust_warning, r"(?i)^warning(\[|:)");
matcher!(upper_error, r"^ERROR:");
matcher!(bracket_error, r"^\[ERROR\]");
matcher!(build_failed, r"(?i)^BUILD FAILED");
matcher!(bracket_warning, r"^\[WARNING\]");
matcher!(compiling, r"(?i)^\s*Compiling\s+\S+");
matcher!(downloading, r"(?i)^\s*Downloading\s+\S+");
matcher!(fetching, r"(?i)^Fetching\s+");
matcher!(
    summary_package,
    r"(?i)^(added|removed|changed|audited|installed)\s+\d+\s+package"
);
matcher!(finished, r"(?i)^\s*Finished\s+");
matcher!(build_success, r"(?i)^BUILD SUCCESS");
matcher!(
    count_line,
    r"(?i)^\d+\s+(vulnerabilities|packages?|warnings?|errors?)"
);
matcher!(successfully, r"(?i)^Successfully (installed|built)");
matcher!(to_address, r"(?i)^To address .* issues");
matcher!(run_npm_audit, r"^Run `npm (audit|fund)`");
matcher!(funding, r"(?i)packages are looking for funding");

/// `buildOutput(input)` — keep errors, warnings and the final summary; drop
/// progress noise. Falls back to the original input when nothing survives.
pub fn build_output(input: &str) -> String {
    let lines: Vec<&str> = input.split('\n').collect();

    let mut errors: Vec<&str> = Vec::new();
    let mut warnings: Vec<&str> = Vec::new();
    let mut deprecations: Vec<&str> = Vec::new();
    let mut summary: Option<String> = None;
    let mut compiling_count = 0usize;
    let mut downloading_count = 0usize;
    let mut in_cargo_error = false;

    for line in &lines {
        let trimmed = line.trim();

        // Continuation of a cargo/rustc error block, kept verbatim.
        if in_cargo_error {
            if trimmed.is_empty() {
                in_cargo_error = false;
                continue;
            }
            if cargo_err_cont().is_match(line) {
                errors.push(line);
                continue;
            }
            in_cargo_error = false;
        }

        if trimmed.is_empty() {
            continue;
        }

        if npm_err().is_match(trimmed) || yarn_error().is_match(trimmed) {
            errors.push(line);
            continue;
        }
        if deprecated().is_match(trimmed) {
            deprecations.push(line);
            continue;
        }
        if npm_warn().is_match(trimmed) || yarn_warn().is_match(trimmed) {
            warnings.push(line);
            continue;
        }
        if rust_error().is_match(trimmed) || trimmed.starts_with("error -->") {
            errors.push(line);
            in_cargo_error = true;
            continue;
        }
        if rust_warning().is_match(trimmed) || trimmed.starts_with("warning -->") {
            warnings.push(line);
            in_cargo_error = true;
            continue;
        }
        if upper_error().is_match(trimmed) {
            errors.push(line);
            continue;
        }
        if bracket_error().is_match(trimmed) || build_failed().is_match(trimmed) {
            errors.push(line);
            continue;
        }
        if bracket_warning().is_match(trimmed) {
            warnings.push(line);
            continue;
        }
        if compiling().is_match(trimmed) {
            compiling_count += 1;
            continue;
        }
        if downloading().is_match(trimmed) || fetching().is_match(trimmed) {
            downloading_count += 1;
            continue;
        }

        if summary_package().is_match(trimmed)
            || finished().is_match(trimmed)
            || build_success().is_match(trimmed)
            || count_line().is_match(trimmed)
            || successfully().is_match(trimmed)
            || to_address().is_match(trimmed)
            || run_npm_audit().is_match(trimmed)
            || funding().is_match(trimmed)
        {
            summary = Some(match summary {
                Some(prev) => format!("{prev}\n{line}"),
                None => line.to_string(),
            });
            continue;
        }
    }

    let mut out = String::new();
    for d in deprecations.iter().take(DEPRECATION_KEEP) {
        out.push_str(&format!("{d}\n"));
    }
    if deprecations.len() > DEPRECATION_KEEP {
        out.push_str(&format!(
            "... +{} more deprecated packages\n",
            deprecations.len() - DEPRECATION_KEEP
        ));
    }
    if compiling_count > 0 {
        out.push_str(&format!("Compiled {compiling_count} packages\n"));
    }
    if downloading_count > 0 {
        out.push_str(&format!("Downloaded {downloading_count} packages\n"));
    }
    for e in &errors {
        out.push_str(&format!("{e}\n"));
    }
    for w in warnings.iter().take(WARNING_KEEP) {
        out.push_str(&format!("{w}\n"));
    }
    if warnings.len() > WARNING_KEEP {
        out.push_str(&format!(
            "... +{} more warnings\n",
            warnings.len() - WARNING_KEEP
        ));
    }
    if let Some(summary) = summary {
        out.push_str(&format!("{summary}\n"));
    }

    // `out.replace(/\n+$/, "") || input`
    let trimmed_end = out.trim_end_matches('\n').to_string();
    if trimmed_end.is_empty() {
        input.to_string()
    } else {
        trimmed_end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_errors_and_summary() {
        let input = "Compiling foo v1.0\nCompiling bar v2.0\nwarning: unused\nerror[E0308]: mismatched\n  --> src/x.rs:1:2\n  |\nFinished `dev` profile";
        assert_eq!(
            build_output(input),
            "Compiled 2 packages\nerror[E0308]: mismatched\n  --> src/x.rs:1:2\n  |\nwarning: unused\nFinished `dev` profile"
        );
    }

    #[test]
    fn deprecations_are_capped_and_counted() {
        let input = "npm warn deprecated a\nnpm warn deprecated b\nnpm warn deprecated c\nnpm warn deprecated d\nBUILD SUCCESS";
        assert_eq!(
            build_output(input),
            "npm warn deprecated a\nnpm warn deprecated b\nnpm warn deprecated c\n... +1 more deprecated packages\nBUILD SUCCESS"
        );
    }

    #[test]
    fn npm_lines_are_errors_and_warnings() {
        let input = "npm warn something\nnpm ERR! bad";
        assert_eq!(build_output(input), "npm ERR! bad\nnpm warn something");
    }

    #[test]
    fn a_cargo_error_block_ends_at_a_non_continuation_line() {
        let input = "error: boom\n  --> a\n   = note: x\nnot a continuation\nFinished ok";
        assert_eq!(
            build_output(input),
            "error: boom\n  --> a\n   = note: x\nFinished ok"
        );
    }

    #[test]
    fn nothing_recognised_returns_the_input() {
        let input = "just prose\nand more prose\n";
        assert_eq!(build_output(input), input);
    }

    #[test]
    fn warnings_beyond_five_are_counted() {
        let input = (0..8)
            .map(|i| format!("warning: w{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(build_output(&input).ends_with("... +3 more warnings"));
    }

    #[test]
    fn maven_and_npm_summary_forms() {
        let input = "[ERROR] boot\n[WARNING] w\nBUILD FAILED\n3 vulnerabilities\nadded 12 packages";
        assert_eq!(
            build_output(input),
            "[ERROR] boot\nBUILD FAILED\n[WARNING] w\n3 vulnerabilities\nadded 12 packages"
        );
    }
}
