//! Port of `src/shared/utils/cn.js`.
//!
//! Joins class names, drops falsy ones, collapses runs of whitespace and trims.
//! In JS the arguments are `...classes` of any type and `filter(Boolean)` keeps
//! every truthy value — a number or array would be stringified by `join`. The
//! call sites pass strings (or `undefined`), so the Rust signature takes
//! `&[Option<&str>]`: `None` is the falsy case, and a non-string argument is
//! outside this port's contract.

/// `String.prototype.trim()`. JS trim strips exactly WhiteSpace +
/// LineTerminator — the same set `\s` matches — so `is_js_space` is reused.
pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_space)
}

/// `cn(...classes)`.
pub fn cn(classes: &[Option<&str>]) -> String {
    let joined = classes
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    collapse_whitespace(&joined)
}

/// `\s+` → `" "` then `trim()`. JS `\s` covers the ASCII whitespace set plus
/// NBSP and the Unicode space separators; `char::is_whitespace` matches those and
/// additionally treats `U+0085`/`U+200B` differently, so the set is spelled out
/// to stay identical.
fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_space = false;
    let mut wrote = false;
    for c in s.chars() {
        if is_js_space(c) {
            pending_space = true;
            continue;
        }
        if pending_space && wrote {
            out.push(' ');
        }
        pending_space = false;
        wrote = true;
        out.push(c);
    }
    out
}

/// ECMAScript `\s`: WhiteSpace + LineTerminator.
fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'
            | '\u{000A}'
            | '\u{000B}'
            | '\u{000C}'
            | '\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_with_single_spaces() {
        assert_eq!(cn(&[Some("a"), Some("b")]), "a b");
    }

    #[test]
    fn drops_falsy_arguments() {
        assert_eq!(cn(&[Some("a"), None, Some("b"), None]), "a b");
        // `filter(Boolean)` drops the empty string too.
        assert_eq!(cn(&[Some(""), Some("b")]), "b");
        assert_eq!(cn(&[]), "");
    }

    #[test]
    fn collapses_runs_of_whitespace_and_trims() {
        assert_eq!(cn(&[Some("  a   b  ")]), "a b");
        assert_eq!(cn(&[Some("a\n\tb"), Some("  c")]), "a b c");
    }

    #[test]
    fn nbsp_and_unicode_spaces_collapse_like_js() {
        assert_eq!(cn(&[Some("a\u{00A0}b")]), "a b");
        assert_eq!(cn(&[Some("a\u{3000}b")]), "a b");
        assert_eq!(cn(&[Some("a\u{FEFF}b")]), "a b");
    }

    #[test]
    fn zero_width_space_is_not_whitespace() {
        // `\s` does not include U+200B, so JS keeps it.
        assert_eq!(cn(&[Some("a\u{200B}b")]), "a\u{200B}b");
    }

    #[test]
    fn all_whitespace_is_empty() {
        assert_eq!(cn(&[Some("   "), Some("\t\n")]), "");
    }
}
