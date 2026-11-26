//! Node-faithful `Buffer.from(value, "base64")` decoder.
//!
//! Node's base64 decoder is deliberately lenient in ways the `base64` crate is
//! not, and `claudeSignature` depends on that leniency for input that arrives
//! from an upstream. Measured behaviour (Node 24, vectors in the crosscheck):
//!
//! * Both the standard and the URL-safe alphabets are accepted (`-_` == `+/`).
//! * Characters outside the alphabet are **skipped**, not rejected (`E!!g==` → 1 byte).
//! * Whitespace is skipped (`E g ==` → 1 byte).
//! * Padding is optional (`Eg` decodes like `Eg==`), and a single trailing
//!   character carries no bits (`E` → 0 bytes).
//! * Decoding **stops** at the first `=` that is followed by a non-`=` character
//!   (`QQ==AAAA` → 1 byte, but `AAAAQQ==` → 4 bytes), and any dangling
//!   incomplete group before it is dropped.
//! * `====`, `==AAAA` and `😀` decode to empty.
//!
//! This is implemented directly rather than delegated so `is_valid_claude_signature`
//! agrees with the Node build on malformed input, not only on well-formed input.

const MARKER_PAD: u8 = b'=';

fn sextet(b: u8) -> Option<u32> {
    Some(match b {
        b'A'..=b'Z' => (b - b'A') as u32,
        b'a'..=b'z' => (b - b'a') as u32 + 26,
        b'0'..=b'9' => (b - b'0') as u32 + 52,
        b'+' | b'-' => 62,
        b'/' | b'_' => 63,
        _ => return None,
    })
}

/// Decode the way Node's `Buffer.from(s, "base64")` does.
pub fn decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut nbits = 0u32;

    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == MARKER_PAD {
            // The first '=' whose run is not followed by more '=' terminates the
            // input. `Q==` at the end pads; a lone `=` between data does not.
            let mut j = i;
            while j < bytes.len() && bytes[j] == MARKER_PAD {
                j += 1;
            }
            if j >= bytes.len() {
                break; // trailing padding run: ignore
            }
            // Padding followed by data: Node stops here, dropping the partial group.
            return out;
        }
        if let Some(v) = sextet(b) {
            acc = (acc << 6) | v;
            nbits += 6;
            if nbits >= 8 {
                nbits -= 8;
                out.push(((acc >> nbits) & 0xFF) as u8);
            }
        }
        // Anything else (whitespace, punctuation, non-ASCII) is skipped.
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Vectors produced by `node -e 'Buffer.from(s,"base64")'`.
    #[test]
    fn matches_node_vectors() {
        let cases: &[(&str, &[u8])] = &[
            ("Eg==", &[0x12]),
            ("Eg", &[0x12]),
            ("E", &[]),
            ("E!!g==", &[0x12]),
            ("E g ==", &[0x12]),
            ("-_-_", &[0xfb, 0xff, 0xbf]),
            ("AAEC", &[0x00, 0x01, 0x02]),
            ("A", &[]),
            ("AAAA", &[0x00, 0x00, 0x00]),
            ("Rg==", &[0x46]),
            ("EjEyMzQ=", &[0x12, 0x31, 0x32, 0x33, 0x34]),
            ("AB==", &[0x00]),
            ("AAB=", &[0x00, 0x00]),
            ("AAAAA", &[0x00, 0x00, 0x00]),
            ("zzzz", &[0xcf, 0x3c, 0xf3]),
            ("+/+/", &[0xfb, 0xff, 0xbf]),
            ("😀", &[]),
            ("", &[]),
            ("====", &[]),
            ("QQ", &[0x41]),
            ("QQ==QQ==", &[0x41]),
            ("QQ==AAAA", &[0x41]),
            ("AAAAQQ==", &[0x00, 0x00, 0x00, 0x41]),
            ("QQ==|QQ==", &[0x41]),
            ("AA==AA", &[0x00]),
            ("A===", &[]),
            ("AAAA====", &[0x00, 0x00, 0x00]),
            ("==AAAA", &[]),
            ("AB=CD", &[0x00]),
            ("QQ==,QQ==", &[0x41]),
            ("QUJD", &[0x41, 0x42, 0x43]),
            ("QUJDRA==", &[0x41, 0x42, 0x43, 0x44]),
            ("QUJDRA", &[0x41, 0x42, 0x43, 0x44]),
            ("QUJDRA=", &[0x41, 0x42, 0x43, 0x44]),
            ("QUJDRA==QUJD", &[0x41, 0x42, 0x43, 0x44]),
        ];
        for (input, want) in cases {
            assert_eq!(&decode(input)[..], *want, "input {input:?}");
        }
    }
}
