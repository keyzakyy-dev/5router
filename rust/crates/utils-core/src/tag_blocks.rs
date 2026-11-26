//! Port of the pure scan in `open-sse/utils/tagBlocks.js` — string-tag API (ADR-010 D-1).
//!
//! JS takes `RegExp` objects; production callers always pass literal tags
//! (`/<tool>/g`, `/<tool_call(?:\s[^<>]*)?>/g`). Rust takes the tag text and
//! supports the `(?:\s[^<>]*)?` attribute suffix explicitly, so no regex crate
//! is needed for this unit.
//!
//! `start`/`end` are **UTF-16 code-unit indices**, matching JS string offsets
//! (R3). `inner` is a slice of the original text.

use crate::utf16;

#[derive(Debug, PartialEq, Eq)]
pub struct TagBlock {
    pub start: usize,
    pub end: usize,
    pub inner: String,
}

/// Scan for `open ... close` blocks once, left to right. An opening tag with no
/// closing tag after it ends the scan (no later opening tag can be closed either).
///
/// `open` must be a byte offset iterator produced by `find_open_matches`; this
/// signature keeps the two entry points separate so the attribute form cannot be
/// forgotten. Start here:
pub fn find_tag_blocks(text: &str, open_tag: &str, close_tag: &str) -> Vec<TagBlock> {
    let opens = open_positions(text, open_tag, false);
    let closes = open_positions(text, close_tag, false);
    collect(text, &opens, &closes)
}

/// `findTagBlocks` for the `<tool_call ...attrs>` form: the opening tag may carry
/// `\s[^<>]*` before `>`.
pub fn find_attr_tag_blocks(text: &str, open_tag: &str, close_tag: &str) -> Vec<TagBlock> {
    let opens = open_positions(text, open_tag, true);
    let closes = open_positions(text, close_tag, false);
    collect(text, &opens, &closes)
}

/// Byte spans of every literal `tag`, optionally allowing `\s[^<>]*` before the
/// final `>`.
fn open_positions(text: &str, tag: &str, allow_attrs: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if tag.is_empty() {
        return out;
    }
    // `<tool>` -> head "<tool", tail ">"; attributes go between head and tail.
    let (head, tail) = match tag.rfind('>') {
        Some(i) if allow_attrs => (&tag[..i], ">"),
        _ => (tag, ""),
    };
    let mut search = 0usize;
    while let Some(rel) = text[search..].find(head) {
        let start = search + rel;
        let after_head = start + head.len();
        if !allow_attrs {
            out.push((start, after_head));
            search = after_head;
            continue;
        }
        // `(?:\s[^<>]*)?>` right after the head. The group is optional, so a bare
        // `>` (no attributes) also opens a tag; `[^<>]*` never spans a tag.
        let rest = &text[after_head..];
        let bytes = rest.as_bytes();
        if bytes.first() == Some(&b'>') {
            out.push((start, after_head + 1));
            search = after_head + 1;
            continue;
        }
        if bytes.first().is_some_and(|b| b.is_ascii_whitespace()) {
            if let Some(gt) = rest.find('>') {
                let between = &rest[..gt];
                if !between.contains('<') {
                    out.push((start, after_head + gt + 1));
                    search = after_head + gt + 1;
                    continue;
                }
            }
        }
        // Head matched but was not a complete opening tag (e.g. `<tool_callx>`).
        search = after_head;
    }
    let _ = tail;
    out
}

fn collect(text: &str, opens: &[(usize, usize)], closes: &[(usize, usize)]) -> Vec<TagBlock> {
    let mut blocks = Vec::new();
    let mut position = 0usize; // byte offset where the next scan starts
    let mut oi = 0usize;
    loop {
        // First opening tag at or after `position`.
        while oi < opens.len() && opens[oi].0 < position {
            oi += 1;
        }
        let Some(&(open_start, open_end)) = opens.get(oi) else {
            break;
        };
        // First closing tag whose start is at or after open_end.
        let Some(&(close_start, close_end)) = closes.iter().find(|(cs, _)| *cs >= open_end) else {
            break; // no closing tag after this opener: JS ends the scan
        };
        blocks.push(TagBlock {
            start: utf16::byte_to_unit(text, open_start),
            end: utf16::byte_to_unit(text, close_end),
            inner: text[open_end..close_start].to_string(),
        });
        position = close_end;
        oi += 1;
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(text: &str) -> Vec<(usize, usize, String)> {
        find_tag_blocks(text, "<tool>", "</tool>")
            .into_iter()
            .map(|b| (b.start, b.end, b.inner))
            .collect()
    }

    #[test]
    fn matches_js_vectors() {
        assert_eq!(
            show("<tool>a</tool><tool>b</tool>"),
            vec![(0, 14, "a".into()), (14, 28, "b".into())]
        );
        assert_eq!(show("<tool>no close"), vec![]);
        assert_eq!(show("<tool></tool>"), vec![(0, 13, "".into())]);
        assert_eq!(show("<tool>a</tool><tool>b"), vec![(0, 14, "a".into())]);
        assert_eq!(show("</tool><tool>a</tool>"), vec![(7, 21, "a".into())]);
    }

    #[test]
    fn indices_are_utf16_units() {
        // "x" + "<tool>" (6) + "😀" (2 units) + "a" + "</tool>" (7) => end 1+6+2+1+7 = 17
        assert_eq!(
            show("x<tool>\u{1F600}a</tool>y"),
            vec![(1, 17, "\u{1F600}a".into())]
        );
    }

    #[test]
    fn attribute_form() {
        let got = find_attr_tag_blocks(
            "a<tool_call foo=\"1\">x</tool_call>",
            "<tool_call",
            "</tool_call>",
        );
        assert_eq!(
            got,
            vec![TagBlock {
                start: 1,
                end: 33,
                inner: "x".into()
            }]
        );
        // A head match that is not a complete opening tag is skipped.
        let got = find_attr_tag_blocks("<tool_callx>y</tool_call>", "<tool_call", "</tool_call>");
        assert!(got.is_empty());
        // The attribute group is optional: a bare `>` also opens a tag.
        let got = find_attr_tag_blocks("<tool_call>y</tool_call>", "<tool_call", "</tool_call>");
        assert_eq!(
            got,
            vec![TagBlock {
                start: 0,
                end: 24,
                inner: "y".into()
            }]
        );
        let got = find_attr_tag_blocks("<tool_call  >y</tool_call>", "<tool_call", "</tool_call>");
        assert_eq!(
            got,
            vec![TagBlock {
                start: 0,
                end: 26,
                inner: "y".into()
            }]
        );
    }
}
