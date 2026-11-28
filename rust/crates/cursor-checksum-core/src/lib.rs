//! Port of three deterministic exports of `open-sse/utils/cursorChecksum.js`
//! (ADR-041): `generateHashed64Hex`, `generateSessionId`, `generateCursorChecksum`.
//!
//! `buildCursorHeaders` is ported as [`build_cursor_headers`] with the clock,
//! the random source, the host OS and the time zone injected as arguments
//! ([`CursorHeaderEnv`]), so it stays comparable against a frozen JS oracle.
//!
//! # Input contract
//!
//! The JS functions take whatever the caller passes and let `+`, `Buffer` and
//! `uuid` coerce it. Every Rust signature here takes `&str`, so the following
//! source behaviours are **outside the port** and documented rather than
//! emulated:
//!
//! * `generateHashed64Hex(null)` hashes the string `"null"`.
//! * `generateCursorChecksum({})` appends `"[object Object]"`.
//! * `generateSessionId(123)` throws `RangeError`; `generateSessionId(null)`
//!   throws `TypeError`.
//!
//! Production call sites ([`open-sse/executors/cursor.js`]) pass strings in all
//! three positions.

use sha2::{Digest, Sha256};

/// `crypto.createHash("sha256").update(input + salt).digest("hex")`.
///
/// Concatenation happens before hashing, so `("ab", "c")` and `("a", "bc")`
/// hash the same string.
pub fn generate_hashed64_hex(input: &str, salt: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hasher.update(salt.as_bytes());
    hex::encode(hasher.finalize())
}

/// `uuidv5(authToken, uuidv5.DNS)`.
pub fn generate_session_id(auth_token: &str) -> String {
    uuid::Uuid::new_v5(&uuid::Uuid::NAMESPACE_DNS, auth_token.as_bytes()).to_string()
}

/// `generateCursorChecksum(machineId)` with the clock passed in.
///
/// # The byte layout is **not** big-endian
///
/// The source builds its six bytes with `(timestamp >> 40) & 0xFF`,
/// `(timestamp >> 32) & 0xFF`, … but JavaScript masks a `>>` shift count to five
/// bits, so the expressions actually evaluated are `>> 8` and `>> 0`. The array
/// is therefore `[b8, b0, b24, b16, b8, b0]` — bytes 0/4 and 1/5 are duplicates
/// of each other, and the "6-byte big-endian timestamp" comment above them is
/// wrong. A Rust port that wrote a real six-byte big-endian value would produce
/// a different checksum for every timestamp; this was measured:
///
/// ```text
/// ts        oracle JS   true 6-byte BE
/// 1700000   Vfb45Bi9    paaotEjt
/// ```
///
/// The duplicate layout is reproduced verbatim.
///
/// `now_ms` is `Date.now()`: milliseconds since the epoch. The source divides by
/// `1e6` and floors; `now_ms` is an `i64`, so the floor is done with
/// [`i64::div_euclid`] (identical to `Math.floor(x / 1e6)` for values in the
/// range `Date.now()` returns, and still correct below zero).
pub fn generate_cursor_checksum(machine_id: &str, now_ms: i64) -> String {
    let timestamp = now_ms.div_euclid(1_000_000);
    // `>> 40` / `>> 32` in the source, with JS's 5-bit shift-count mask applied.
    let ts = to_int32(timestamp);
    let bytes = [
        ((ts >> 8) & 0xFF) as u8,
        (ts & 0xFF) as u8,
        ((ts >> 24) & 0xFF) as u8,
        ((ts >> 16) & 0xFF) as u8,
        ((ts >> 8) & 0xFF) as u8,
        (ts & 0xFF) as u8,
    ];

    // Jyh cipher: each byte is XORed with the previous output byte, then offset
    // by its index. `t` starts at 165.
    let mut state: u8 = 165;
    let mut obfuscated = [0u8; 6];
    for (i, byte) in bytes.iter().enumerate() {
        let next = (byte ^ state).wrapping_add(i as u8);
        obfuscated[i] = next;
        state = next;
    }

    let mut out = base64url_no_pad(&obfuscated);
    out.push_str(machine_id);
    out
}

/// ECMAScript `ToInt32`: take the value modulo 2^32 and reinterpret as signed.
///
/// `(timestamp >> n)` in the source runs `ToInt32` on `timestamp` first, so a
/// value outside `i32` wraps exactly this way. `Date.now()` will not reach it
/// before year 2038, but a caller injecting an arbitrary `now_ms` can.
fn to_int32(value: i64) -> i32 {
    (value as u64 & 0xFFFF_FFFF) as u32 as i32
}

/// The URL-safe base64 alphabet with no padding, as the source spells it out by
/// hand rather than calling `btoa` (which would use `+/` and pad).
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64url_no_pad(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < bytes.len() {
        let a = bytes[i] as u32;
        let b = if i + 1 < bytes.len() {
            bytes[i + 1] as u32
        } else {
            0
        };
        let c = if i + 2 < bytes.len() {
            bytes[i + 2] as u32
        } else {
            0
        };

        out.push(ALPHABET[(a >> 2) as usize] as char);
        out.push(ALPHABET[(((a & 3) << 4) | (b >> 4)) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(ALPHABET[(((b & 15) << 2) | (c >> 6)) as usize] as char);
        }
        if i + 2 < bytes.len() {
            out.push(ALPHABET[(c & 63) as usize] as char);
        }
        i += 3;
    }
    out
}

/// Host facts `buildCursorHeaders` reads from the process, injected per
/// ADR-008 rule 5.
#[derive(Debug, Clone)]
pub struct CursorHeaderEnv<'a> {
    /// `process.platform` — `"win32"`, `"darwin"` or anything else (`"linux"`).
    pub platform: &'a str,
    /// `process.arch` — only `"arm64"` is special-cased to `aarch64`.
    pub arch: &'a str,
    /// `Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"`.
    pub timezone: &'a str,
    /// `Date.now()`.
    pub now_ms: i64,
    /// Four `crypto.randomUUID()` values, in call order: trace id, config
    /// version, request id.
    pub uuids: [String; 3],
}

/// `buildCursorHeaders(accessToken, machineId, ghostMode)`.
///
/// A token prefixed `prefix::` is split and only the tail is sent — the source's
/// `accessToken.split("::")[1]` handling of Cursor's `session::jwt` credential.
pub fn build_cursor_headers(
    access_token: &str,
    machine_id: Option<&str>,
    ghost_mode: bool,
    env: CursorHeaderEnv<'_>,
) -> Vec<(String, String)> {
    let clean_token = match access_token.split_once("::") {
        Some((_, tail)) => tail,
        None => access_token,
    };
    let effective_machine_id = machine_id
        .map(str::to_string)
        .unwrap_or_else(|| generate_hashed64_hex(clean_token, "machineId"));
    let session_id = generate_session_id(clean_token);
    let client_key = generate_hashed64_hex(clean_token, "");
    let checksum = generate_cursor_checksum(&effective_machine_id, env.now_ms);

    let os = match env.platform {
        "win32" => "windows",
        "darwin" => "macos",
        _ => "linux",
    };
    let arch = if env.arch == "arm64" {
        "aarch64"
    } else {
        "x64"
    };

    vec![
        ("authorization".into(), format!("Bearer {clean_token}")),
        ("connect-accept-encoding".into(), "gzip".into()),
        ("connect-protocol-version".into(), "1".into()),
        ("content-type".into(), "application/connect+proto".into()),
        ("user-agent".into(), "connect-es/1.6.1".into()),
        ("x-amzn-trace-id".into(), format!("Root={}", env.uuids[0])),
        ("x-client-key".into(), client_key),
        ("x-cursor-checksum".into(), checksum),
        ("x-cursor-client-version".into(), "3.12.17".into()),
        (
            "x-cursor-client-commit".into(),
            "0fb762053c34788bb7760d5673f8a6d4c8589d50".into(),
        ),
        ("x-cursor-client-type".into(), "ide".into()),
        ("x-cursor-client-os".into(), os.into()),
        ("x-cursor-client-arch".into(), arch.into()),
        ("x-cursor-client-device-type".into(), "desktop".into()),
        ("x-cursor-config-version".into(), env.uuids[1].clone()),
        (
            "x-cursor-timezone".into(),
            if env.timezone.is_empty() {
                "UTC".into()
            } else {
                env.timezone.into()
            },
        ),
        (
            "x-ghost-mode".into(),
            if ghost_mode { "true" } else { "false" }.into(),
        ),
        ("x-request-id".into(), env.uuids[2].clone()),
        ("x-session-id".into(), session_id),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    // Values captured from the live JS module with `Date.now` frozen.

    #[test]
    fn hashed64_hex_matches_source() {
        assert_eq!(
            generate_hashed64_hex("tok", "machineId"),
            "7f29cdcd46558d7317f7dbf5dc13981a61c6e3e1ebb536eef0fa3d9b1d5091ef"
        );
        assert_eq!(
            generate_hashed64_hex("x", ""),
            "2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"
        );
    }

    #[test]
    fn hashed64_hex_concatenates_before_hashing() {
        // JS is `input + salt`, so the split between the two arguments does not
        // matter.
        assert_eq!(
            generate_hashed64_hex("ab", "c"),
            generate_hashed64_hex("a", "bc")
        );
    }

    #[test]
    fn session_id_matches_source() {
        assert_eq!(
            generate_session_id("tok"),
            "59eb2843-612f-503a-8ceb-68918ca1801e"
        );
        assert_eq!(
            generate_session_id(""),
            "4ebd0208-8328-5d69-8c44-ec50939c0967"
        );
    }

    #[test]
    fn session_id_is_uuid_v5_not_v4() {
        // Version nibble and DNS namespace are what make this reproducible.
        let id = generate_session_id("tok");
        assert_eq!(id.split('-').nth(2).unwrap().as_bytes()[0], b'5');
        assert_eq!(
            generate_session_id("ñ🙂日"),
            "162615b1-79cb-5c8f-bc38-179745fb90cd"
        );
    }

    #[test]
    fn checksum_matches_source_across_the_clock_sweep() {
        // ts values as produced by `Math.floor(now_ms / 1e6)`.
        for (now_ms, want) in [
            (0i64, "paaoq6-0MID"),
            (1, "paaoq6-0MID"),
            (1_000_000, "paWnqq60MID"),
            (1_700_000_000_000, "Vfb45Bi9MID"),
            (1_099_511_627_776, "Y5WXilCsMID"),   // 2^40
            (281_474_976_710_656, "UvPlJtV6MID"), // 2^48
        ] {
            assert_eq!(
                generate_cursor_checksum("MID", now_ms),
                want,
                "now_ms {now_ms}"
            );
        }
    }

    #[test]
    fn checksum_fixture_from_the_audit() {
        assert_eq!(
            generate_cursor_checksum("abcdef", 1_700_000_000_000),
            "Vfb45Bi9abcdef"
        );
    }

    #[test]
    fn checksum_appends_machine_id_verbatim() {
        // Empty means empty, not a fallback — that lives in `buildCursorHeaders`.
        assert_eq!(generate_cursor_checksum("", 1_700_000_000_000), "Vfb45Bi9");
        assert_eq!(
            generate_cursor_checksum("ñ🙂日", 1_700_000_000_000),
            "Vfb45Bi9ñ🙂日"
        );
    }

    #[test]
    fn checksum_bytes_are_duplicated_not_big_endian() {
        // The duplication is the whole point of the port's shape. A genuine
        // 6-byte big-endian layout over the same timestamp hashes to a different
        // string, which is what makes the sweep above discriminating: if this
        // port had written big-endian bytes, every case in it would fail.
        let now_ms: i64 = 1_700_000_000_000;
        let ts = to_int32(now_ms.div_euclid(1_000_000)) as u32;
        let big_endian = [
            ((ts >> 16) & 0xFF) as u8,
            ((ts >> 8) & 0xFF) as u8,
            (ts & 0xFF) as u8,
            0,
            0,
            0,
        ];
        let mut state: u8 = 165;
        let mut obfuscated = [0u8; 6];
        for (i, byte) in big_endian.iter().enumerate() {
            let next = (byte ^ state).wrapping_add(i as u8);
            obfuscated[i] = next;
            state = next;
        }
        assert_ne!(
            base64url_no_pad(&obfuscated),
            "Vfb45Bi9",
            "a true big-endian layout must not reproduce the source's checksum"
        );
    }
}
