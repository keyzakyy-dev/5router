//! ECMAScript `Number::toString(x, 10)` — the number half of `String(value)`
//! and of `JSON.stringify`.
//!
//! Extracted from `db-version-core` (ADR-046) when `sse-framing-core` needed the
//! same rule: `JSON.stringify(-0)` is `"0"`, `JSON.stringify(1.0)` is `"1"`, and
//! `serde_json`'s `to_string` emits `-0.0` and `1.0`. Two copies of this would
//! drift, so there is one.

use serde_json::Number;

/// `String(n)` for a JSON number.
///
/// Rust's `{}` uses a different fixed/exponential switch-over and never emits
/// `e+N`; `{:?}` picks the right digits but always uses Rust's exponent form.
/// The spec's thresholds are plain notation for `1e-6 <= |x| < 1e21`
/// (inclusive lower bound: `1e-6` prints as `"0.000001"`, `9.9e-7` as
/// `"9.9e-7"`), exponential outside, with at least one fractional digit
/// dropped.
pub fn js_number_to_string(n: &Number) -> String {
    // JS numbers are f64; re-interpret the JSON number through f64 so a `u64`
    // that cannot survive JS precision is rounded the same way `JSON.parse` does.
    let Some(x) = n.as_f64() else {
        return n.to_string();
    };
    if x == 0.0 {
        return "0".to_string(); // covers -0
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let a = x.abs();
    if (1e-6..1e21).contains(&a) {
        // Shortest round-trip digits with the decimal point placed by hand.
        let (digits, exp10) = shortest_digits(a);
        let k = digits.len() as i32; // number of significant digits
        let point = exp10 + 1; // position of the decimal point relative to digits
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point >= k {
            format!("{}{}", digits, "0".repeat((point - k) as usize))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        return format!("{sign}{body}");
    }
    // Exponential form: one leading digit, then `.` + rest if any, `e±N`.
    let (digits, exp10) = shortest_digits(a);
    let mantissa = if digits.len() == 1 {
        digits
    } else {
        format!("{}.{}", &digits[..1], &digits[1..])
    };
    let exp_sign = if exp10 < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exp_sign}{}", exp10.abs())
}

/// Shortest round-trip decimal digits of a positive finite `f64`, plus the
/// exponent `e` such that the value is `0.d1d2… × 10^(e+1)`.
///
/// Rust's `{:e}` formatting already produces the shortest round-tripping digit
/// string, so it is reused rather than reimplementing Grisu/Ryu.
fn shortest_digits(a: f64) -> (String, i32) {
    let sci = format!("{a:e}"); // e.g. "1.234e20" or "5e-324"
    let (mantissa, exp) = sci.split_once('e').expect("`{:e}` always has an exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    // The exponent is that of `d.ddd`, i.e. value = digits × 10^exp where the
    // first digit sits at 10^exp. Convert to "point after first digit" form.
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    (digits.to_string(), exp)
}

/// `Number(value)` — ECMAScript `ToNumber`.
///
/// The parser is a copy of the one in `pi-models-core` / `usage-core` /
/// `utils-core::session_manager`; this crate is a leaf, so the first of those to
/// depend on it can drop its copy.
pub fn js_to_number(value: &serde_json::Value) -> f64 {
    use serde_json::Value;
    match value {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => string_to_number(s),
        // `Array.prototype.toString` joins with ",": `[]` -> "" -> 0,
        // `[3]` -> "3" -> 3, `[1,2]` -> "1,2" -> NaN.
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [Value::Null] => 0.0,
            [only] => string_to_number(&js_string(only)),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// ECMAScript `StringNumericLiteral` -> number.
fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if t.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [
        ("0x", 16u32),
        ("0X", 16),
        ("0b", 2),
        ("0B", 2),
        ("0o", 8),
        ("0O", 8),
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            if rest.is_empty() {
                return f64::NAN;
            }
            let mut acc = 0.0f64;
            for c in rest.chars() {
                match c.to_digit(radix) {
                    Some(d) => acc = acc * f64::from(radix) + f64::from(d),
                    None => return f64::NAN,
                }
            }
            return acc;
        }
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let b = t.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return f64::NAN;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return f64::NAN;
        }
    }
    if i != b.len() {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// `Number.prototype.toFixed(digits)`.
///
/// Rounding is done on the exact decimal expansion of the f64 (via 40 fixed
/// places), so ties follow the spec's "closest, larger on a tie" rule — which is
/// why `(1.15).toFixed(1)` is `"1.1"` (the f64 sits just below 1.15).
pub fn js_to_fixed(x: f64, digits: usize) -> String {
    if !x.is_finite() || x.abs() >= 1e21 {
        return js_number_to_string(&serde_json::Number::from_f64(x).unwrap_or_else(|| 0.into()));
    }
    let neg = x < 0.0;
    // 40 decimals is enough to decide every tie at any realistic digit count.
    let s = format!("{:.40}", x.abs());
    let (int_part, frac) = s.split_once('.').expect("fixed formatting has a point");
    let round_up = frac.as_bytes().get(digits).is_some_and(|d| *d >= b'5');
    let mut out_digits: Vec<u8> = format!("{int_part}{}", &frac[..digits]).into_bytes();
    if round_up {
        let mut i = out_digits.len();
        loop {
            if i == 0 {
                out_digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if out_digits[i] == b'9' {
                out_digits[i] = b'0';
            } else {
                out_digits[i] += 1;
                break;
            }
        }
    }
    let split = out_digits.len() - digits;
    let int = String::from_utf8_lossy(&out_digits[..split]).to_string();
    let frac = String::from_utf8_lossy(&out_digits[split..]).to_string();
    let body = if digits == 0 {
        int
    } else {
        format!("{int}.{frac}")
    };
    if neg {
        format!("-{body}")
    } else {
        body
    }
}

/// `String(value)` for a JSON value — the `toString` part of `JSON.stringify`
/// for scalars, `join(",")` for arrays and `[object Object]` for objects.
///
/// Deliberately **not** a JSON serializer: `js_json_stringify` below is the
/// serializer, and they disagree on arrays and objects exactly as JS does.
pub fn js_string(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                // `Array.prototype.join` renders null/undefined as "".
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `JSON.stringify(value)` with JS number text.
///
/// Differs from `serde_json::to_string` only in number formatting: JS writes
/// `-0` as `0`, `1.0` as `1`, and never emits a trailing `.0`. Object key order
/// is insertion order in both (`preserve_order`).
pub fn js_json_stringify(value: &serde_json::Value) -> String {
    let mut out = String::new();
    write_json_stringify(value, &mut out);
    out
}

/// `JSON.stringify(value, null, indent)` — the same output as
/// [`js_json_stringify`] with `indent` spaces per level.
///
/// JS puts a container's closing bracket on its own line and writes `[]`/`{}`
/// for empty ones; there is no trailing newline.
pub fn js_json_stringify_indent(value: &serde_json::Value, indent: usize) -> String {
    let mut out = String::new();
    write_json_indent(value, indent, 0, &mut out);
    out
}

fn write_json_indent(value: &serde_json::Value, indent: usize, level: usize, out: &mut String) {
    use serde_json::Value;
    let pad = |out: &mut String, level: usize| {
        out.push('\n');
        for _ in 0..(indent * level) {
            out.push(' ');
        }
    };
    match value {
        Value::Array(items) if !items.is_empty() => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, level + 1);
                write_json_indent(item, indent, level + 1, out);
            }
            pad(out, level);
            out.push(']');
        }
        Value::Object(map) if !map.is_empty() => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                pad(out, level + 1);
                push_json_string(key, out);
                out.push_str(": ");
                write_json_indent(item, indent, level + 1, out);
            }
            pad(out, level);
            out.push('}');
        }
        // Scalars and empty containers: no inner line break, no padding.
        other => write_json_stringify(other, out),
    }
}

fn write_json_stringify(value: &serde_json::Value, out: &mut String) {
    use serde_json::Value;
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&js_number_to_string(n)),
        Value::String(s) => push_json_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_stringify(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (key, item)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_string(key, out);
                out.push(':');
                write_json_stringify(item, out);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify(s)` for a string, including the escaping JS performs that
/// differs from `serde_json`'s: JS does not escape `/`, does escape
/// `\u2028`/`\u2029`, and keeps non-ASCII as UTF-8.
fn push_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(v: serde_json::Value) -> String {
        js_json_stringify(&v)
    }

    // Expected values measured from Node:
    //   node -e 'console.log(JSON.stringify(x))' for each input.
    #[test]
    fn numbers_match_json_stringify() {
        assert_eq!(n(json!(-0.0)), "0");
        assert_eq!(n(json!(1.0)), "1");
        assert_eq!(n(json!(0.1)), "0.1");
        assert_eq!(n(json!(9007199254740991i64)), "9007199254740991");
        assert_eq!(n(json!(1e21)), "1e+21");
        assert_eq!(n(json!(1e-7)), "1e-7");
        assert_eq!(n(json!(0.000001)), "0.000001");
        assert_eq!(n(json!(12345678901234567890.0)), "12345678901234567000");
    }

    #[test]
    fn strings_match_json_stringify_escaping() {
        assert_eq!(n(json!("héllo 😀")), "\"héllo 😀\"");
        assert_eq!(n(json!("a/b")), "\"a/b\"");
        assert_eq!(n(json!("\u{2028}\u{2029}")), "\"\\u2028\\u2029\"");
        assert_eq!(
            n(json!("q\"\\\n\t\r\u{8}\u{c}")),
            "\"q\\\"\\\\\\n\\t\\r\\b\\f\""
        );
        assert_eq!(n(json!("\u{1}")), "\"\\u0001\"");
    }

    #[test]
    fn containers_keep_order_and_types() {
        assert_eq!(
            n(json!({"z": 1, "a": [true, null, -0.0]})),
            "{\"z\":1,\"a\":[true,null,0]}"
        );
        assert_eq!(n(json!([])), "[]");
        assert_eq!(n(json!({})), "{}");
    }

    // Measured from Node: `JSON.stringify(v, null, 2)`.
    #[test]
    fn indented_output_matches_node() {
        let p = |v: serde_json::Value| js_json_stringify_indent(&v, 2);
        assert_eq!(p(json!({"a": 1})), "{\n  \"a\": 1\n}");
        assert_eq!(
            p(json!({"a": [1, 2], "b": {"c": null}})),
            "{\n  \"a\": [\n    1,\n    2\n  ],\n  \"b\": {\n    \"c\": null\n  }\n}"
        );
        assert_eq!(p(json!([])), "[]");
        assert_eq!(p(json!({})), "{}");
        assert_eq!(p(json!([[]])), "[\n  []\n]");
        assert_eq!(p(json!("x")), "\"x\"");
    }

    #[test]
    fn js_string_is_not_json_stringify() {
        assert_eq!(js_string(&json!([1, null, 2])), "1,,2");
        assert_eq!(js_string(&json!({"a": 1})), "[object Object]");
        assert_eq!(js_string(&json!(-0.0)), "0");
    }

    // Measured from Node: `(x).toFixed(1)`.
    #[test]
    fn to_fixed_matches_node() {
        assert_eq!(js_to_fixed(2.0, 1), "2.0");
        assert_eq!(js_to_fixed(2.5, 1), "2.5");
        // 1.15 is stored just below 1.15, so the tie rounds down.
        assert_eq!(js_to_fixed(1.15, 1), "1.1");
        assert_eq!(js_to_fixed(1.45, 1), "1.4");
        assert_eq!(js_to_fixed(0.25, 1), "0.3");
        assert_eq!(js_to_fixed(123.456, 1), "123.5");
        assert_eq!(js_to_fixed(9.99, 1), "10.0");
        assert_eq!(js_to_fixed(-1.25, 1), "-1.3");
        assert_eq!(js_to_fixed(0.05, 1), "0.1");
        assert_eq!(js_to_fixed(1e21, 1), "1e+21");
    }

    #[test]
    fn to_number_matches_js_coercion() {
        assert_eq!(js_to_number(&json!(null)), 0.0);
        assert_eq!(js_to_number(&json!(true)), 1.0);
        assert_eq!(js_to_number(&json!(" 42 ")), 42.0);
        assert_eq!(js_to_number(&json!("")), 0.0);
        assert_eq!(js_to_number(&json!("0x10")), 16.0);
        assert_eq!(js_to_number(&json!([])), 0.0);
        assert_eq!(js_to_number(&json!([3])), 3.0);
        assert!(js_to_number(&json!("abc")).is_nan());
        assert!(js_to_number(&json!({})).is_nan());
    }
}
