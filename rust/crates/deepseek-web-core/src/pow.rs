//! `DeepSeekHashV1` — Keccak-f[1600] with **round 0 skipped**, SHA3-256 padding.
//!
//! Port of `open-sse/lib/deepseek-pow-hash.js` (`findDeepSeekPowNonce`) and the
//! challenge validation in `open-sse/lib/deepseek-pow.js`.
//!
//! # Why this is not SHA3-256
//!
//! Standard SHA3-256 runs all 24 Keccak rounds. DeepSeek's variant starts at
//! round 1 (`for (round = 24 - ROUNDS; round < 24; round++)` with
//! `ROUNDS = 23`) and keeps the SHA3 domain byte `0x06`. Substituting a
//! library SHA3-256 therefore produces a different digest for every input and
//! the proof-of-work would never validate — the oracle below pins that.
//!
//! # Bit order
//!
//! The source operates on a `Uint32Array` view of a 200-byte state (little
//! endian), so lane `i` of the Rust `[u64; 25]` state is the low half at
//! `2 * i` and the high half at `2 * i + 1`. Rotations in the source are split
//! into `rotlH`/`rotlL` pairs; a `u64` lane rotate is the same permutation, and
//! the vectors below (captured from the JS module) prove it.

/// `MAX_DEEPSEEK_POW_DIFFICULTY`.
pub const MAX_DEEPSEEK_POW_DIFFICULTY: u64 = 250_000;
/// `SHA3_PI` / `SHA3_ROTL` are rebuilt from the standard `rho`/`pi` tables.
const ROUNDS: usize = 23;
const BLOCK: usize = 136;
/// `DEEPSEEK_POW_ALGORITHM`.
pub const ALGORITHM: &str = "DeepSeekHashV1";

const RHO: [u32; 24] = [
    1, 3, 6, 10, 15, 21, 28, 36, 45, 55, 2, 14, 27, 41, 56, 8, 25, 43, 62, 18, 39, 61, 20, 44,
];

const PI: [u32; 24] = [
    10, 7, 11, 17, 18, 3, 5, 16, 8, 21, 24, 4, 15, 23, 19, 13, 12, 2, 20, 14, 22, 9, 6, 1,
];

/// The 24 round constants, Keccak-f[1600].
const RC: [u64; 24] = [
    0x0000_0000_0000_0001,
    0x0000_0000_0000_8082,
    0x8000_0000_0000_808a,
    0x8000_0000_8000_8000,
    0x0000_0000_0000_808b,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8009,
    0x0000_0000_0000_008a,
    0x0000_0000_0000_0088,
    0x0000_0000_8000_8009,
    0x0000_0000_8000_000a,
    0x0000_0000_8000_808b,
    0x8000_0000_0000_008b,
    0x8000_0000_0000_8089,
    0x8000_0000_0000_8003,
    0x8000_0000_0000_8002,
    0x8000_0000_0000_0080,
    0x0000_0000_0000_800a,
    0x8000_0000_8000_000a,
    0x8000_0000_8000_8081,
    0x8000_0000_0000_8080,
    0x0000_0000_8000_0001,
    0x8000_0000_8000_8008,
];

/// `keccakP(state, ROUNDS)` — rounds 1..24 of Keccak-f[1600].
fn keccak_p(state: &mut [u64; 25]) {
    // The constant is carried with the round number so the value is not merely
    // looked up again from an index.
    for constant in RC.iter().skip(24 - ROUNDS) {
        // θ
        let mut c = [0u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        // ρ and π
        let mut carried = state[1];
        for (target, rho) in PI.iter().zip(RHO.iter()) {
            let index = *target as usize;
            let next = state[index];
            state[index] = carried.rotate_left(*rho);
            carried = next;
        }
        // χ
        for y in 0..5 {
            let mut row = [0u64; 5];
            row.copy_from_slice(&state[5 * y..5 * y + 5]);
            for x in 0..5 {
                state[5 * y + x] = row[x] ^ (!row[(x + 1) % 5] & row[(x + 2) % 5]);
            }
        }
        // ι
        state[0] ^= constant;
    }
}

/// Absorb `bytes` into `state` starting at byte offset `pos`, finalising a block
/// each time it fills. Returns the new offset.
fn absorb(state: &mut [u64; 25], bytes: &[u8], mut pos: usize) -> usize {
    for byte in bytes {
        let lane = pos / 8;
        let shift = (pos % 8) * 8;
        state[lane] ^= (*byte as u64) << shift;
        pos += 1;
        if pos == BLOCK {
            keccak_p(state);
            pos = 0;
        }
    }
    pos
}

/// The digest bytes of a state after padding (`0x06 … 0x80`, SHA3 domain).
fn finish_block(state: &mut [u64; 25], pos: usize) -> [u8; 32] {
    let mut padded = *state;
    let lane = pos / 8;
    let shift = (pos % 8) * 8;
    padded[lane] ^= 0x06u64 << shift;
    let last = (BLOCK - 1) / 8;
    let last_shift = ((BLOCK - 1) % 8) * 8;
    padded[last] ^= 0x80u64 << last_shift;
    keccak_p(&mut padded);
    let mut out = [0u8; 32];
    for (index, chunk) in out.chunks_mut(8).enumerate() {
        chunk.copy_from_slice(&padded[index].to_le_bytes());
    }
    out
}

/// `findDeepSeekPowNonce(prefix, challenge, difficulty)` — the nonce whose
/// digest equals `challenge`, or `-1`.
///
/// The prefix is absorbed once and then snapshotted, so each nonce costs one
/// copy plus the final block rather than a re-absorb.
pub fn find_nonce(prefix: &str, challenge: &str, difficulty: u64) -> i64 {
    let Some(target) = hex_to_32(challenge) else {
        return -1;
    };
    let mut state = [0u64; 25];
    let snap_pos = absorb(&mut state, prefix.as_bytes(), 0);

    for nonce in 0..difficulty {
        let mut candidate = state;
        let pos = absorb(&mut candidate, nonce.to_string().as_bytes(), snap_pos);
        if pos > BLOCK - 1 {
            // A nonce can never cross a block boundary from a valid `snap_pos`
            // (< BLOCK), but a future re-key could; refuse rather than guess.
            continue;
        }
        let digest = finish_block(&mut candidate, pos);
        if digest == target {
            return nonce as i64;
        }
    }
    -1
}

/// The digest DeepSeekHashV1 produces for `prefix || nonce`, exposed so the
/// vectors below can pin the permutation itself.
pub fn digest(prefix: &str, nonce: u64) -> [u8; 32] {
    let mut state = [0u64; 25];
    let pos = absorb(&mut state, prefix.as_bytes(), 0);
    let pos = absorb(&mut state, nonce.to_string().as_bytes(), pos);
    finish_block(&mut state, pos)
}

fn hex_to_32(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// `validateChallenge(…)` from `deepseek-pow.js`: the shape checks the source
/// runs before it spends CPU.
pub fn validate_challenge(
    algorithm: &str,
    challenge: &str,
    salt: &str,
    difficulty: i64,
    expire_at: i64,
) -> Result<(String, String, u64), String> {
    if algorithm != ALGORITHM {
        return Err(format!("Unsupported DeepSeek PoW algorithm: {algorithm}"));
    }
    if challenge.len() != 64 || !challenge.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("DeepSeek PoW challenge must be a 64-character SHA3-256 hex digest".into());
    }
    if salt.is_empty() || salt.len() > 1024 {
        return Err("DeepSeek PoW salt must contain 1-1024 characters".into());
    }
    if difficulty < 1 || difficulty as u64 > MAX_DEEPSEEK_POW_DIFFICULTY {
        return Err(format!(
            "DeepSeek PoW difficulty must be an integer from 1 to {MAX_DEEPSEEK_POW_DIFFICULTY}"
        ));
    }
    if expire_at < 0 {
        return Err("DeepSeek PoW expiry must be a non-negative safe integer".into());
    }
    Ok((
        challenge.to_lowercase(),
        format!("{salt}_{expire_at}_"),
        difficulty as u64,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Golden digests captured from `open-sse/lib/deepseek-pow-hash.js` through
    /// `tests/compat/deepseek-pow-crosscheck.mjs`. Round 0 is skipped, so none of
    /// these equals the standard SHA3-256 of the same input.
    #[test]
    fn digests_match_the_js_oracle() {
        for &(prefix, nonce, expected) in GOLDEN {
            let got: String = digest(prefix, nonce)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            assert_eq!(&got, expected, "prefix={prefix} nonce={nonce}");
        }
    }

    /// The same keccak with **all 24 rounds** — the standard SHA3-256 of
    /// `prefix || nonce` with `0x06` padding. Used only to prove the port is
    /// not accidentally the library primitive.
    fn sha3_256_all_rounds(input: &[u8]) -> [u8; 32] {
        let mut state = [0u64; 25];
        let mut pos = 0usize;
        for byte in input {
            state[pos / 8] ^= (*byte as u64) << ((pos % 8) * 8);
            pos += 1;
            if pos == BLOCK {
                keccak_p_all(&mut state);
                pos = 0;
            }
        }
        state[pos / 8] ^= 0x06u64 << ((pos % 8) * 8);
        state[(BLOCK - 1) / 8] ^= 0x80u64 << (((BLOCK - 1) % 8) * 8);
        keccak_p_all(&mut state);
        let mut out = [0u8; 32];
        for (index, chunk) in out.chunks_mut(8).enumerate() {
            chunk.copy_from_slice(&state[index].to_le_bytes());
        }
        out
    }

    fn keccak_p_all(state: &mut [u64; 25]) {
        for constant in RC {
            let mut c = [0u64; 5];
            for x in 0..5 {
                c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
            }
            for x in 0..5 {
                let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
                for y in 0..5 {
                    state[x + 5 * y] ^= d;
                }
            }
            let mut carried = state[1];
            for (target, rho) in PI.iter().zip(RHO.iter()) {
                let index = *target as usize;
                let next = state[index];
                state[index] = carried.rotate_left(*rho);
                carried = next;
            }
            for y in 0..5 {
                let mut row = [0u64; 5];
                row.copy_from_slice(&state[5 * y..5 * y + 5]);
                for x in 0..5 {
                    state[5 * y + x] = row[x] ^ (!row[(x + 1) % 5] & row[(x + 2) % 5]);
                }
            }
            state[0] ^= constant;
        }
    }

    #[test]
    fn the_all_rounds_variant_matches_published_sha3_256() {
        // `SHA3-256("abc")` — the standard primitive, to prove the harness above
        // is a real SHA3 and therefore that the 23-round diff is meaningful.
        let digest: String = sha3_256_all_rounds(b"abc")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            digest,
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
    }

    #[test]
    fn round_zero_is_actually_skipped() {
        let standard: String = sha3_256_all_rounds("abc_0_1_0".as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let deepseek: String = digest("abc_0_1_", 0)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_ne!(
            deepseek, standard,
            "the port must not be plain SHA3-256: DeepSeek skips round 0"
        );
    }

    #[test]
    fn a_nonce_found_by_the_search_hashes_to_the_challenge() {
        // Difficulty 8 is cheap: the search must return a nonce whose digest is
        // the challenge, and the digest function must agree with the search.
        let prefix = "salt_1700000000_";
        let target: String = digest(prefix, 3)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(find_nonce(prefix, &target, 64), 3);
        // Above the nonce, the search gives up rather than inventing one.
        assert_eq!(find_nonce(prefix, &target, 3), -1);
    }

    #[test]
    fn challenge_validation_rejects_the_source_cases() {
        let challenge = "a".repeat(64);
        assert!(validate_challenge(ALGORITHM, &challenge, "s", 1, 0).is_ok());
        assert!(validate_challenge("Other", &challenge, "s", 1, 0).is_err());
        assert!(validate_challenge(ALGORITHM, "short", "s", 1, 0).is_err());
        assert!(validate_challenge(ALGORITHM, &challenge, "", 1, 0).is_err());
        assert!(validate_challenge(ALGORITHM, &challenge, "s", 0, 0).is_err());
        assert!(validate_challenge(ALGORITHM, &challenge, "s", 1, -1).is_err());
        assert!(validate_challenge(
            ALGORITHM,
            &challenge,
            "s",
            MAX_DEEPSEEK_POW_DIFFICULTY as i64 + 1,
            0
        )
        .is_err());
    }

    /// `(prefix, nonce, digest)` captured from the JS oracle
    /// (`open-sse/lib/deepseek-pow-hash.js`, same `keccakP`/tables) through
    /// `/tmp/pow_vectors.mjs`. Every value is the module's own output for that
    /// `prefix || nonce`, so a wrong rotation or a missing round breaks them.
    const GOLDEN: &[(&str, u64, &str)] = &[
        (
            "abc_0_1_",
            0,
            "463ddd8090afabce1bea8d3e91a5eb0e69ccf64948f09ba9ec714c8e5240b3ec",
        ),
        (
            "abc_0_1_",
            7,
            "632b3b472807608a43e933624f9df0f2af57ed3349e35bf8bc21f34dd91e198c",
        ),
        (
            "salt_x_1700000000_",
            42,
            "5557ee48b33b7a26dbee3f7778be2e5c2bf8e0af48ad67fc0861389085c41fb9",
        ),
        (
            "",
            0,
            "5f6176ce62563cb9559e52639ff73c0bd001bc731e6d1b9e9c2776bbb802b7a0",
        ),
        (
            "p_",
            1,
            "a476f7092abc9ef4cd37e4d3d7d387bf60dabd1f3cb37d5c2278ae1a11cc6614",
        ),
        (
            "oracle_1700000000_",
            999,
            "11b9de62f9d8db145944680e3bf35e265604e988433a1d24dd2e483a3096d64d",
        ),
    ];
}
