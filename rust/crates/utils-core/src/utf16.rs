//! UTF-16 helpers. JS string indices and `.length` count UTF-16 code units (R3),
//! so anything that reports a JS-visible offset has to count units, not bytes.

/// `s.length` in JS.
pub fn len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Number of UTF-16 code units in `s[..byte_idx]` — i.e. the JS index of a byte
/// offset. Byte offsets outside a character boundary are rounded down to it.
pub fn byte_to_unit(s: &str, byte_idx: usize) -> usize {
    let idx = floor_char_boundary(s, byte_idx);
    s[..idx].encode_utf16().count()
}

/// Number of bytes in the first `units` UTF-16 code units of `s`.
pub fn unit_to_byte(s: &str, units: usize) -> usize {
    let mut counted = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if counted >= units {
            return byte_idx;
        }
        counted += ch.len_utf16();
    }
    s.len()
}

/// Largest char boundary `<= byte_idx`.
fn floor_char_boundary(s: &str, byte_idx: usize) -> usize {
    if byte_idx >= s.len() {
        return s.len();
    }
    let mut i = byte_idx;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_length_counts_units() {
        assert_eq!(len("abc"), 3);
        assert_eq!(len("😀"), 2); // surrogate pair
        assert_eq!(len("‑"), 1); // U+2011, 3 bytes in UTF-8
        assert_eq!("😀".len(), 4); // bytes — deliberately different
    }

    #[test]
    fn conversions_agree() {
        // "<tool>" is 6 units; "x" 1; "😀" 2.
        let s = "x😀y";
        assert_eq!(byte_to_unit(s, 1), 1);
        assert_eq!(byte_to_unit(s, 5), 3); // after the emoji, 1 + 2 units
        assert_eq!(unit_to_byte(s, 3), 5);
        assert_eq!(byte_to_unit(s, 0), 0);
        assert_eq!(unit_to_byte(s, 0), 0);
        assert_eq!(byte_to_unit(s, 999), 4);
    }

    #[test]
    fn non_boundary_rounds_down() {
        let s = "😀";
        assert_eq!(byte_to_unit(s, 1), 0);
        assert_eq!(byte_to_unit(s, 3), 0);
        assert_eq!(byte_to_unit(s, 4), 2);
    }
}
