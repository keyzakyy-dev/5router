//! Port of `extractJsonPath` from `src/lib/oauth/providers/_shared.js` (ADR-044).
//!
//! Walks a list of candidate key-paths down a JSON tree and returns the first
//! value that is usable as a string. The two production callers are the Trae and
//! Windsurf OAuth providers, which use it to read one field out of an upstream
//! response across several possible spellings.
//!
//! # The source
//!
//! ```js
//! export function extractJsonPath(root, paths) {
//!   for (const path of paths) {
//!     let cur = root;
//!     for (const key of path) {
//!       if (cur == null || typeof cur !== "object") { cur = undefined; break; }
//!       cur = cur[key];
//!     }
//!     if (typeof cur === "string" && cur.trim()) return cur.trim();
//!     if (typeof cur === "number") return String(cur);
//!   }
//!   return null;
//! }
//! ```
//!
//! # Five behaviours that are easy to lose in translation
//!
//! 1. **Candidates are tried in order; the first match wins.** A `null` in the
//!    middle of one candidate's path aborts *that* candidate only — the loop
//!    continues with the next one.
//! 2. **Strings are trimmed, and a string that is empty after trimming is
//!    skipped**, not returned. `"  "` falls through to the next candidate.
//! 3. **Numbers are stringified with `String(n)`**, which is ECMAScript's
//!    `Number::toString`, not Rust's `Display` and not `serde_json`'s
//!    serialiser. The three disagree: `1e20` is `"100000000000000000000"` in JS,
//!    `"1e+20"` from `serde_json`, and `"1e20"` from `{:e}`; `1e-7` is `"1e-7"`
//!    in JS but `"0.0000001"` from `Display`. [`js_number_to_string`] implements
//!    the spec algorithm directly.
//! 4. **Booleans, arrays and objects are never returned**, even though they are
//!    not `null`. They simply do not match either return branch.
//! 5. **A `null` root returns `null`** for every candidate: `cur == null` catches
//!    the root on the first key.
//!
//! # Out of contract
//!
//! `paths` is `&[&[&str]]`. The source accepts any key, and a non-string key
//! would be coerced by `cur[key]` (`{1: "x"}[1]` finds `"x"` via the numeric
//! property name). Neither production caller passes a non-string key, so that is
//! documented here rather than emulated.

use serde_json::Value;

/// `extractJsonPath(root, paths)`.
///
/// `paths` is a list of candidates, each a list of keys to descend. Returns the
/// first usable string, or `None` for the source's `null`.
pub fn extract_json_path(root: &Value, paths: &[&[&str]]) -> Option<String> {
    for path in paths {
        // `let cur = root`, then descend. `Option<&Value>` carries the source's
        // `undefined` after a broken path.
        let mut cur = Node::Ref(root);
        let mut broken = false;
        for key in *path {
            // `if (cur == null || typeof cur !== "object") { cur = undefined; break }`
            // — `typeof null === "object"`, but `== null` catches it first.
            let node = std::mem::replace(&mut cur, Node::Ref(root));
            let next = match node {
                Node::Ref(value) if value.is_object() || value.is_array() => step(value, key),
                // A `length` result is a number, so the source's `typeof` check
                // stops on the very next key.
                Node::Ref(_) | Node::Length(_) => None,
            };
            match next {
                Some(next) => cur = next,
                None => {
                    broken = true;
                    break;
                }
            }
        }

        if broken {
            continue;
        }
        let value = match cur {
            Node::Ref(value) => value,
            Node::Length(len) => {
                // `arr.length` is a number, so it takes the `String(n)` branch.
                return Some(js_number_to_string(len as f64));
            }
        };

        match value {
            Value::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
            Value::Number(n) => {
                // Every number `serde_json` can hold is finite (it cannot
                // represent NaN or Infinity), so the `f64` conversion is exact
                // for the JSON that reaches this function.
                if let Some(f) = n.as_f64() {
                    return Some(js_number_to_string(f));
                }
            }
            // Booleans, null, arrays and objects fall through to the next
            // candidate, exactly like the source's two `typeof` tests.
            Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => {}
        }
    }
    None
}

/// One `cur = cur[key]` step, including the array cases `Value::get` does not cover.
///
/// `Value::get` only indexes objects. In JS, `cur[key]` on an array reads the
/// element at a canonical decimal index and also exposes `length`:
///
/// ```text
/// [10,20]["0"]      -> 10        [10,20]["length"] -> 2
/// [10,20]["2"]      -> undefined [10,20]["01"]     -> undefined
/// [10,20]["-1"]     -> undefined [10,20]["1.0"]    -> undefined
/// ```
///
/// Only the canonical spelling maps to an element — `"01"`, `"1.0"`, `"+1"` and
/// `"-1"` are plain property names an array does not have. That matches
/// ECMAScript's array index definition (a canonical numeric string in
/// `0 ≤ i < 2^32−1`), so the parse below rejects anything with a leading zero or
/// a sign, which is what `str::parse` would otherwise accept.
fn step<'a>(value: &'a Value, key: &str) -> Option<Node<'a>> {
    if let Some(found) = value.get(key) {
        return Some(Node::Ref(found));
    }
    let Value::Array(items) = value else {
        return None;
    };
    if key == "length" {
        // Synthesised on read, not stored in the JSON. The source sees a number.
        return Some(Node::Length(items.len()));
    }
    items.get(canonical_array_index(key)?).map(Node::Ref)
}

/// The two things `cur[key]` can yield here: a value from the document, or the
/// `length` an array synthesises.
enum Node<'a> {
    Ref(&'a Value),
    Length(usize),
}

/// `"0"`, `"1"`, `"42"` — but not `"01"`, `"+1"`, `"-1"` or `"1.0"`.
fn canonical_array_index(key: &str) -> Option<usize> {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    key.parse().ok()
}

/// ECMAScript `String(n)` for a number — `Number::toString` (ECMA-262 §6.1.6.1.20).
///
/// Public because `NaN` and `Infinity` cannot be held by a `serde_json::Number`,
/// so the harness feeds them through this function to prove the parity the JSON
/// path can only imply.
///
/// # Where the digits come from, and why not `{:e}`
///
/// The spec picks the shortest digit string `s` that reads back as the same
/// number, and then:
///
/// > If there are two such possible values of `s`, choose the one that is even.
///
/// Rust's `{:e}` prints shortest-round-trip digits too, but it does **not**
/// implement that tie rule: it breaks an exact tie upward. Audit found 21 of 300
/// systematically-constructed ties where it printed odd while ECMAScript printed
/// even — e.g. `1912743926583305.2` (bits `431b2e8599294025`) came out
/// `…05.3`. So `{:e}` cannot be the digit source.
///
/// Instead this takes the **exact** decimal expansion from the binary value and
/// rounds it to the shortest length that round-trips, with ties going to even.
/// Every finite `f64` is `man × 2^exp`, and a power of two is a terminating
/// decimal, so the exact expansion is finite and can be produced with plain
/// integer arithmetic — no float rounding anywhere in the decision.
pub fn js_number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".to_string();
    }
    if n == 0.0 {
        // Covers `-0` too: `String(-0) === "0"`.
        return "0".to_string();
    }
    if n < 0.0 {
        return format!("-{}", js_number_to_string(-n));
    }
    if n.is_infinite() {
        return "Infinity".to_string();
    }

    let (digits, n_pos) = shortest_digits(n);
    let k = digits.len() as i32;

    if k <= n_pos && n_pos <= 21 {
        // Digits followed by trailing zeros: 1e20 -> "100000000000000000000"
        let mut out = digits;
        out.push_str(&"0".repeat((n_pos - k) as usize));
        return out;
    }
    if 0 < n_pos && n_pos <= 21 {
        // Decimal point inside the digits: 1.5 -> "1.5"
        let split = n_pos as usize;
        return format!("{}.{}", &digits[..split], &digits[split..]);
    }
    if -6 < n_pos && n_pos <= 0 {
        // Decimal point left of the digits: 1e-6 -> "0.000001"
        return format!("0.{}{}", "0".repeat((-n_pos) as usize), digits);
    }
    // Exponential form: 1e21 -> "1e+21", 1e-7 -> "1e-7"
    let sign = if n_pos > 0 { "+" } else { "-" };
    let magnitude = (n_pos - 1).abs();
    if k == 1 {
        format!("{digits}e{sign}{magnitude}")
    } else {
        format!("{}.{}e{sign}{magnitude}", &digits[..1], &digits[1..])
    }
}

/// The spec's `(s, n)`: the shortest digit string that reads back as `n`, and the
/// position of its decimal point.
///
/// Computed on the **exact** decimal expansion rather than on a nearest-float
/// guess. The loop stops at the first length at which one of the two decimals
/// straddling the exact value reads back as `n`; 17 significant digits is always
/// enough for a `f64`, so that is the bound.
///
/// Why both straddling decimals and not just the nearer one: on an exact power of
/// two the nearer decimal at a short length can fail to round-trip while the one
/// on the other side of the exact value succeeds, and ECMA-262 asks for the
/// shortest `s` that round-trips, not for the nearest one. Trying only the nearer
/// candidate printed 17 digits where JS prints 16 (`2^89` →
/// `6.1897001964269014e26` vs `6.189700196426902e26`).
fn shortest_digits(n: f64) -> (String, i32) {
    let (mantissa, exp2) = decompose(n);

    // `n == mantissa × 2^exp2`. A negative exponent contributes a factor of 5 in
    // the denominator (2^-e == 5^e / 10^e), so the exact decimal is
    // `mantissa × 5^max(0,-exp2)` with the point `max(0,-exp2)` digits from the
    // right. A non-negative exponent just shifts left.
    //
    // For `exp2 >= 0` there is no fractional part: the exact decimal is
    // `mantissa << exp2`, written out as an integer.
    let scale = exp2.min(0).unsigned_abs() as usize; // fractional decimal digits
    let base = big_from_u128(mantissa);
    let exact = if exp2 >= 0 {
        let shifted = big_shl(&base, exp2 as u32);
        let digits = big_uint_to_string(&shifted);
        // No fractional digits, so the point is at the end.
        let point = digits.len() as i32;
        return finish_shortest(&digits, point, n);
    } else {
        // `mantissa × 5^scale`, with the point `scale` digits from the right.
        big_uint_to_string(&big_mul_pow5(&base, scale))
    };
    let point = exact.len() as i32 - scale as i32;
    finish_shortest(&exact, point, n)
}

/// The spec's search: the shortest length at which either decimal straddling the
/// exact value reads back as `n`.
fn finish_shortest(exact: &str, point: i32, n: f64) -> (String, i32) {
    let trimmed = exact.trim_start_matches('0');
    if trimmed.is_empty() {
        return ("0".to_string(), 1);
    }
    let significant_point = point - (exact.len() - trimmed.len()) as i32;
    let significant = trimmed.as_bytes();

    // 17 significant decimal digits always identify a f64 uniquely, so one of
    // these lengths must round-trip.
    for len in 1..=17 {
        if significant.len() < len {
            // The exact value has fewer significant digits than requested: it is
            // its own form and reads back exactly.
            return (trimmed.to_string(), significant_point);
        }
        let kept = &significant[..len];
        let tail = &significant[len..];

        let (floor, ceil, ceil_pos) = straddle(kept, significant_point);
        // Where the exact value sits between the two candidates.
        let exact_tie = tail.first() == Some(&b'5') && !tail[1..].iter().any(|b| *b != b'0');
        let below_half = matches!(tail.first(), None | Some(b'0'..=b'4'));

        let floor_ok = parses_back_to(&trim(floor.clone()), significant_point, n);
        let ceil_ok = parses_back_to(&trim(ceil.clone()), ceil_pos, n);

        let chosen = match (floor_ok, ceil_ok) {
            (false, false) => continue,
            (true, false) => (floor, significant_point),
            (false, true) => (ceil, ceil_pos),
            (true, true) if below_half => (floor, significant_point),
            (true, true) if exact_tie => {
                // ECMA-262 §6.1.6.1.20: on a tie, take the even last digit.
                if (floor[floor.len() - 1] - b'0') % 2 == 1 {
                    (ceil, ceil_pos)
                } else {
                    (floor, significant_point)
                }
            }
            (true, true) => (ceil, ceil_pos),
        };
        return (trim(chosen.0), chosen.1);
    }
    unreachable!("17 significant digits always round-trip a f64")
}

/// The all-`9` carry of `bump` changes the digit count, so the point moves by one.
fn straddle(kept: &[u8], significant_point: i32) -> (Vec<u8>, Vec<u8>, i32) {
    let mut up: Vec<u8> = kept.to_vec();
    let mut n_pos = significant_point;
    let mut i = up.len();
    let carried_all = loop {
        if i == 0 {
            break true;
        }
        i -= 1;
        if up[i] == b'9' {
            up[i] = b'0';
        } else {
            up[i] += 1;
            break false;
        }
    };
    if carried_all {
        // `9…9 + 1 = 10…0`: same digit count, point one to the left.
        up.insert(0, b'1');
        up.pop();
        n_pos += 1;
    }
    (kept.to_vec(), up, n_pos)
}

/// Trailing zeros are not significant — they change `k`, not the value.
fn trim(mut digits: Vec<u8>) -> String {
    while digits.len() > 1 && digits.last() == Some(&b'0') {
        digits.pop();
    }
    String::from_utf8(digits).expect("ascii digits")
}

/// `f64` → `(mantissa, exp2)` with `n == mantissa × 2^exp2` exactly.
fn decompose(n: f64) -> (u128, i32) {
    let bits = n.to_bits();
    let raw_exp = ((bits >> 52) & 0x7FF) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    if raw_exp == 0 {
        // Subnormal: mantissa is the fraction, exponent is the fixed minimum.
        (frac as u128, -1074)
    } else {
        ((frac | (1u64 << 52)) as u128, raw_exp - 1075)
    }
}

/// Does `digits × 10^(n_pos − len)` parse back to `n`?
///
/// Parsing goes through the standard library's correctly-rounded decimal→binary
/// conversion, so this is the real test rather than an approximation.
fn parses_back_to(digits: &str, n_pos: i32, n: f64) -> bool {
    let k = digits.len() as i32;
    let rebuild = if k <= n_pos && n_pos <= 21 {
        format!("{}{}", digits, "0".repeat((n_pos - k) as usize))
    } else if 0 < n_pos && n_pos <= 21 {
        format!(
            "{}.{}",
            &digits[..n_pos as usize],
            &digits[n_pos as usize..]
        )
    } else if -6 < n_pos && n_pos <= 0 {
        format!("0.{}{}", "0".repeat((-n_pos) as usize), digits)
    } else {
        let sign = if n_pos > 0 { "+" } else { "-" };
        let magnitude = (n_pos - 1).abs();
        if k == 1 {
            format!("{digits}e{sign}{magnitude}")
        } else {
            format!("{}.{}e{sign}{magnitude}", &digits[..1], &digits[1..])
        }
    };
    rebuild.parse::<f64>().ok() == Some(n)
}

// --- exact integer helpers -------------------------------------------------
//
// `mantissa` is at most 53 bits, and `5^scale` reaches 5^1074 ≈ 2^2494, so the
// product is ~2547 bits ≈ 40 `u64` limbs. An array of 64 limbs is enough.

const LIMBS: usize = 64;

/// Little-endian `u64` limbs, most-significant trailing zeros trimmed implicitly.
type Big = [u64; LIMBS];

fn big_from_u128(v: u128) -> Big {
    let mut b = [0u64; LIMBS];
    b[0] = v as u64;
    b[1] = (v >> 64) as u64;
    b
}

fn big_mul_small(a: &Big, m: u64) -> Big {
    let mut out = [0u64; LIMBS];
    let mut carry: u128 = 0;
    for i in 0..LIMBS {
        let prod = a[i] as u128 * m as u128 + carry;
        out[i] = prod as u64;
        carry = prod >> 64;
    }
    out
}

fn big_uint_to_string(b: &Big) -> String {
    // Simple repeated division by 10^19 for a readable, allocation-light path.
    let mut limbs: Vec<u64> = b.to_vec();
    if limbs.iter().all(|l| *l == 0) {
        return "0".to_string();
    }
    let mut chunks: Vec<u64> = Vec::new();
    const CHUNK: u64 = 10_000_000_000_000_000_000; // 10^19
    loop {
        let mut rem: u128 = 0;
        let mut all_zero = true;
        for limb in limbs.iter_mut().rev() {
            let cur = (rem << 64) | *limb as u128;
            let q = cur / CHUNK as u128;
            rem = cur % CHUNK as u128;
            *limb = q as u64;
            if *limb != 0 {
                all_zero = false;
            }
        }
        chunks.push(rem as u64);
        if all_zero {
            break;
        }
    }
    let mut out = String::new();
    for (i, chunk) in chunks.iter().rev().enumerate() {
        if i == 0 {
            out.push_str(&chunk.to_string());
        } else {
            out.push_str(&format!("{chunk:019}"));
        }
    }
    out
}

fn big_shl(a: &Big, by: u32) -> Big {
    let mut out = [0u64; LIMBS];
    let word = (by / 64) as usize;
    let bit = by % 64;
    // A source limb lands at destination `i + word`, and its high bits spill into
    // `i + word + 1` when `bit != 0`.
    for (i, limb) in a.iter().enumerate() {
        if *limb == 0 {
            continue;
        }
        let dst = i + word;
        if dst < LIMBS {
            out[dst] |= limb << bit;
        }
        if bit != 0 && dst + 1 < LIMBS {
            out[dst + 1] |= limb >> (64 - bit);
        }
    }
    out
}

/// `a × 5^scale`.
fn big_mul_pow5(a: &Big, scale: usize) -> Big {
    let mut acc = *a;
    for _ in 0..scale {
        acc = big_mul_small(&acc, 5);
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn first_candidate_wins_and_null_mid_path_moves_on() {
        let root = json!({"a": null, "b": "y"});
        // `a.x` breaks on null; `b` is then found.
        assert_eq!(
            extract_json_path(&root, &[&["a", "x"], &["b"]]),
            Some("y".to_string())
        );
        assert_eq!(
            extract_json_path(&root, &[&["b"], &["a"]]),
            Some("y".to_string())
        );
    }

    #[test]
    fn strings_are_trimmed_and_blank_ones_skipped() {
        assert_eq!(
            extract_json_path(&json!({"a": "  x  "}), &[&["a"]]),
            Some("x".to_string())
        );
        assert_eq!(extract_json_path(&json!({"a": "   "}), &[&["a"]]), None);
        assert_eq!(
            extract_json_path(&json!({"a": "", "b": "y"}), &[&["a"], &["b"]]),
            Some("y".to_string())
        );
    }

    #[test]
    fn numbers_use_ecmascript_formatting() {
        for (value, want) in [
            (json!(0), "0"),
            (json!(5), "5"),
            (json!(-1), "-1"),
            (json!(1.5), "1.5"),
            (json!(0.1), "0.1"),
            (json!(1e20), "100000000000000000000"),
            (json!(1e21), "1e+21"),
            (json!(1e-6), "0.000001"),
            (json!(1e-7), "1e-7"),
            (json!(9007199254740992.0), "9007199254740992"),
        ] {
            assert_eq!(
                extract_json_path(&json!({"a": value}), &[&["a"]]),
                Some(want.to_string()),
                "{value}"
            );
        }
    }

    #[test]
    fn non_string_non_number_values_are_skipped() {
        for value in [
            json!(true),
            json!(false),
            json!([]),
            json!([1]),
            json!({}),
            json!({"x": 1}),
        ] {
            assert_eq!(
                extract_json_path(&json!({"a": value}), &[&["a"]]),
                None,
                "{value}"
            );
        }
    }

    #[test]
    fn null_root_and_primitives_return_none() {
        for root in [Value::Null, json!(5), json!("s"), json!(true), json!([])] {
            assert_eq!(extract_json_path(&root, &[&["a"]]), None, "{root}");
        }
        assert_eq!(extract_json_path(&Value::Null, &[]), None);
    }

    #[test]
    fn array_indices_and_length_follow_javascript() {
        // Canonical decimal indices read elements; `length` is synthesised.
        assert_eq!(
            extract_json_path(&json!({"a": [10, 20]}), &[&["a", "0"]]),
            Some("10".to_string())
        );
        assert_eq!(
            extract_json_path(&json!({"a": [10, 20]}), &[&["a", "1"]]),
            Some("20".to_string())
        );
        assert_eq!(
            extract_json_path(&json!({"a": [10, 20]}), &[&["a", "length"]]),
            Some("2".to_string())
        );
        // Non-canonical spellings are property names an array does not have.
        for key in ["01", "+1", "-1", "1.0", "2", ""] {
            assert_eq!(
                extract_json_path(&json!({"a": [10, 20]}), &[&["a", key]]),
                None,
                "{key}"
            );
        }
        // A numeric-looking key on an object is just a key.
        assert_eq!(
            extract_json_path(&json!({"a": {"0": "obj"}}), &[&["a", "0"]]),
            Some("obj".to_string())
        );
    }

    #[test]
    fn exact_ties_pick_the_even_digit() {
        // ECMA-262 §6.1.6.1.20: on an exact tie between two shortest digit
        // strings, choose the one whose last digit is even. `{:e}` breaks these
        // upward (odd), which is why the digit source is the exact expansion.
        //
        // Each value below is the f64 nearest its literal; the oracle is
        // `String(n)` in Node, captured here so the crate can assert it without a
        // runtime.
        for (n, want) in [
            (1912743926583305.2f64, "1912743926583305.2"),
            (31442975297735.812, "31442975297735.812"),
            (-1983158328230103.2, "-1983158328230103.2"),
            (1692423192126026.2, "1692423192126026.2"),
            (-90581637929303.62, "-90581637929303.62"),
        ] {
            assert_eq!(js_number_to_string(n), want, "{n}");
        }
    }

    #[test]
    fn numbers_near_the_notation_boundaries() {
        // The two branches `String(n)` switches notation at.
        assert_eq!(js_number_to_string(1e20), "100000000000000000000");
        assert_eq!(js_number_to_string(1e21), "1e+21");
        assert_eq!(
            js_number_to_string(999999999999999900000.0),
            "999999999999999900000"
        );
        assert_eq!(js_number_to_string(1e-6), "0.000001");
        assert_eq!(js_number_to_string(1e-7), "1e-7");
        // Smallest subnormal and the largest finite value.
        assert_eq!(js_number_to_string(5e-324), "5e-324");
        assert_eq!(js_number_to_string(f64::MAX), "1.7976931348623157e+308");
        assert_eq!(
            js_number_to_string(f64::MIN_POSITIVE),
            "2.2250738585072014e-308"
        );
    }

    #[test]
    fn numeric_string_formatting_matches_the_spec_buckets() {
        assert_eq!(js_number_to_string(f64::NAN), "NaN");
        assert_eq!(js_number_to_string(f64::INFINITY), "Infinity");
        assert_eq!(js_number_to_string(f64::NEG_INFINITY), "-Infinity");
        assert_eq!(js_number_to_string(0.0), "0");
        assert_eq!(js_number_to_string(-0.0), "0");
        assert_eq!(js_number_to_string(1e300), "1e+300");
        assert_eq!(js_number_to_string(5e-324), "5e-324");
        assert_eq!(js_number_to_string(1.0 / 3.0), "0.3333333333333333");
    }

    #[test]
    fn exact_powers_of_two_use_the_shorter_straddling_candidate() {
        // On an exact power of two the nearer decimal can fail to round-trip
        // while the one on the other side of the exact value succeeds. Printing
        // only the nearer candidate gave 17 digits here; JS prints 16.
        //
        // Each expectation is `String(n)` in Node for the f64 those bits carry.
        const ORACLE: [(u64, &str); 46] = [
            (0x0060000000000000, "7.120236347223045e-307"),
            (0x0100000000000000, "7.291122019556398e-304"),
            (0x0420000000000000, "8.209073602596753e-289"),
            (0x0660000000000000, "5.641232424577593e-278"),
            (0x0d70000000000000, "5.858190679279809e-244"),
            (0x0e80000000000000, "7.678447687145631e-239"),
            (0x0eb0000000000000, "6.142758149716505e-238"),
            (0x0f50000000000000, "6.290184345309701e-235"),
            (0x13e0000000000000, "5.940911144672375e-213"),
            (0x1480000000000000, "6.083493012144512e-210"),
            (0x1690000000000000, "5.225680706521042e-200"),
            (0x1730000000000000, "5.351097043477547e-197"),
            (0x1da0000000000000, "5.426657103235053e-166"),
            (0x2020000000000000, "5.966672584960166e-154"),
            (0x20f0000000000000, "4.887898181599368e-150"),
            (0x2160000000000000, "6.256509672447191e-148"),
            (0x2800000000000000, "5.075883674631299e-116"),
            (0x2910000000000000, "6.653062250012736e-111"),
            (0x2d70000000000000, "7.854549544476363e-90"),
            (0x3730000000000000, "7.174648137343064e-43"),
            (0x39e0000000000000, "6.310887241768095e-30"),
            (0x3b20000000000000, "6.617444900424222e-24"),
            (0x3d30000000000000, "5.684341886080802e-14"),
            (0x3e70000000000000, "5.960464477539063e-8"),
            (0x4580000000000000, "6.189700196426902e+26"),
            (0x4790000000000000, "5.316911983139664e+36"),
            (0x4830000000000000, "5.444517870735016e+39"),
            (0x4ab0000000000000, "5.986310706507379e+51"),
            (0x4b50000000000000, "6.129982163463556e+54"),
            (0x5120000000000000, "6.070840288205404e+82"),
            (0x5300000000000000, "6.518515124270356e+91"),
            (0x5580000000000000, "7.167183174968974e+103"),
            (0x5790000000000000, "6.156563468186638e+113"),
            (0x58d0000000000000, "6.455624695217272e+119"),
            (0x5940000000000000, "8.263199609878108e+121"),
            (0x5e00000000000000, "6.243497100631985e+144"),
            (0x6150000000000000, "5.623642243178996e+160"),
            (0x61f0000000000000, "5.758609657015292e+163"),
            (0x6290000000000000, "5.896816288783659e+166"),
            (0x63d0000000000000, "6.183260036827614e+172"),
            (0x6510000000000000, "6.483618076376552e+178"),
            (0x6c50000000000000, "5.386379163185535e+213"),
            (0x7220000000000000, "5.334411546303884e+241"),
            (0x75e0000000000000, "6.150157786156811e+259"),
            (0x77f0000000000000, "5.282945311356653e+269"),
            (0x7cf0000000000000, "6.386688990511104e+293"),
        ];
        for (bits, want) in ORACLE {
            assert_eq!(
                js_number_to_string(f64::from_bits(bits)),
                want,
                "bits {bits:#018x}"
            );
        }
    }

    #[test]
    fn values_adjacent_to_an_exact_power_of_two_are_untouched() {
        // The fix must move only the exact-power values, not their neighbours.
        for (bits, want) in [
            (0x457FFFFFFFFFFFFF, "6.189700196426901e+26"),
            (0x4580000000000000, "6.189700196426902e+26"),
            (0x4580000000000001, "6.189700196426903e+26"),
            (0x005FFFFFFFFFFFFF, "7.120236347223044e-307"),
            (0x0060000000000000, "7.120236347223045e-307"),
            (0x0060000000000001, "7.120236347223046e-307"),
        ] {
            assert_eq!(
                js_number_to_string(f64::from_bits(bits)),
                want,
                "bits {bits:#018x}"
            );
        }
    }

    #[test]
    fn subnormals_and_notated_boundaries_keep_the_js_form() {
        for (n, want) in [
            (5e-324, "5e-324"),
            (1e-323, "1e-323"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
            (f64::from_bits(0x0010000000000001), "2.225073858507202e-308"),
            (f64::MAX, "1.7976931348623157e+308"),
            (1e-7, "1e-7"),
            (1e-6, "0.000001"),
            (1e20, "100000000000000000000"),
            (1e21, "1e+21"),
        ] {
            assert_eq!(js_number_to_string(n), want, "{n:e}");
        }
    }
}
