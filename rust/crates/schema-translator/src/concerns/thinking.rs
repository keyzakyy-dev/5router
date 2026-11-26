//! Port of `open-sse/translator/concerns/thinking.js`.
//!
//! Six exports, no imports in the source, no I/O, no state.
//!
//! # Four different normalisations, not one
//!
//! The source spells each conversion slightly differently, and the differences
//! are measurable:
//!
//! | function | normalisation |
//! |---|---|
//! | `effortToBudget` | `String(x).toLowerCase()` — **no** trim |
//! | `effortToThinkingLevel` | `String(x).toLowerCase().trim()` |
//! | `budgetToLevel` | `Number(x)` |
//! | `budgetToEffort` | the raw value, compared with `<=` (which coerces) |
//!
//! So `effortToBudget(" high ")` is `undefined` while
//! `effortToThinkingLevel(" high ")` is `"high"`, and `budgetToEffort({})` is
//! `"high"` (NaN comparisons are false, so it falls through) while
//! `budgetToLevel({})` is `null` (`!NaN` is true). Merging the helpers would
//! silently break all four.
//!
//! # The two threshold tables are different
//!
//! `budgetToLevel` uses midpoints of `LEVEL_TO_BUDGET` (768 / 4096 / 16384 /
//! 28672 / 80384); `budgetToEffort` is a separate three-tier split (2048 /
//! 16384). They are kept as written.
//!
//! # Deliberate deviation: prototype properties
//!
//! `LEVEL_TO_BUDGET` is an object literal, so `LEVEL_TO_BUDGET[name]` walks the
//! prototype chain. Measured on the live module:
//!
//! ```text
//! effortToBudget("constructor") -> function Object()
//! effortToBudget("__proto__")   -> {}
//! effortToBudget("toString")    -> undefined (a function, but still truthy to `if`)
//! ```
//!
//! No Rust `match` can return a function or `Object.prototype`, and nothing in
//! the source intends those, so all three return `None` here. **This is a
//! recorded divergence, not a match** — the crosscheck asserts the two results
//! differ rather than pretending they agree (ADR-030).

use serde_json::Value;

use super::js_truthy;

/// `EFFORT_LEVELS` — discrete effort levels, ordered low→high.
pub const EFFORT_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];

/// `LEVEL_TO_BUDGET` — web-standard level → `budget_tokens`.
pub const LEVEL_TO_BUDGET: [(&str, i64); 7] = [
    ("none", 0),
    ("minimal", 512),
    ("low", 1024),
    ("medium", 8192),
    ("high", 24576),
    ("xhigh", 32768),
    ("max", 128000),
];

/// `effortToBudget(effort)`.
///
/// `None` is JS `undefined` (unknown level). `0` is a real answer: `none` means
/// "no thinking", which is not the same as "not recognised".
///
/// No `trim()`: `" high "` misses. Prototype names (`constructor`, `__proto__`,
/// `toString`, …) return `None` — see the module docs.
pub fn effort_to_budget(effort: &Value) -> Option<i64> {
    if !js_truthy(effort) {
        return None;
    }
    // `String(effort).toLowerCase()` — no trim, so a padded name misses.
    match js_to_string(effort).to_lowercase().as_str() {
        "none" => Some(0),
        "minimal" => Some(512),
        "low" => Some(1024),
        "medium" => Some(8192),
        "high" => Some(24576),
        "xhigh" => Some(32768),
        "max" => Some(128000),
        _ => None,
    }
}

/// `effortToThinkingLevel(effort)` — *does* trim, and never returns `undefined`:
/// an unrecognised value is passed through as its lowercased string.
///
/// ```text
/// effortToThinkingLevel(null)      -> "null"
/// effortToThinkingLevel(undefined) -> "undefined"
/// effortToThinkingLevel({})        -> "[object object]"
/// ```
pub fn effort_to_thinking_level(effort: &Value) -> String {
    let e = js_to_string(effort).to_lowercase();
    let e = e.trim_matches(js_whitespace);
    if e == "none" || e == "off" {
        return "minimal".to_string();
    }
    if e == "max" {
        return "high".to_string();
    }
    e.to_string()
}

/// `budgetToLevel(budget)` — reverse map through `Number()` and midpoints.
///
/// `None` is JS `null`. `Infinity` is `"max"`.
pub fn budget_to_level(budget: &Value) -> Option<&'static str> {
    let b = js_to_number(budget);
    // `if (!b || b <= 0)` — NaN is falsy, so `{}` and `[1,2]` both stop here.
    if !b.is_finite() && !b.is_infinite() {
        return None; // NaN
    }
    if b == 0.0 || b <= 0.0 {
        return None;
    }
    Some(if b <= 768.0 {
        "minimal"
    } else if b <= 4096.0 {
        "low"
    } else if b <= 16384.0 {
        "medium"
    } else if b <= 28672.0 {
        "high"
    } else if b <= 80384.0 {
        "xhigh"
    } else {
        "max"
    })
}

/// `budgetToEffort(budget)` — the Gemini `thinkingBudget` reverse map.
///
/// Unlike `budgetToLevel`, the source does **not** call `Number()` first:
///
/// ```js
/// if (!budget || budget <= 0) return null;
/// ```
///
/// `!budget` is truthiness and `budget <= 0` coerces, so a non-numeric object is
/// truthy, fails every `<=` comparison (NaN), and lands on `"high"`.
pub fn budget_to_effort(budget: &Value) -> Option<&'static str> {
    if !js_truthy(budget) {
        return None;
    }
    let b = js_to_number(budget);
    // NaN `<= 0` is false, so a non-numeric value does not stop here.
    if b <= 0.0 {
        return None;
    }
    Some(if b <= 2048.0 {
        "low"
    } else if b <= 16384.0 {
        "medium"
    } else {
        "high"
    })
}

/// `String.prototype.trim`'s whitespace set (ECMAScript `WhiteSpace` +
/// `LineTerminator`). Rust's `char::is_whitespace` differs at the edges, so the
/// set is spelled out.
fn js_whitespace(c: char) -> bool {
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

/// `String(value)`.
fn js_to_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_to_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// `Number(value)` — ECMAScript `ToNumber`. Same implementation as
/// `usage-core`'s (its own copy, per the repo's per-crate convention).
///
/// `pub(crate)` so `thinking_unified` can reuse it rather than carry a third copy.
pub(crate) fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => string_to_number(s),
        // `Array.prototype.toString` joins with ",": `[]` -> "" -> 0,
        // `[3]` -> "3" -> 3, `[1,2]` -> "1,2" -> NaN, `[[3]]` -> "3" -> 3.
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [Value::Null] => 0.0,
            [only] => string_to_number(&js_to_string(only)),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// ECMAScript `StringNumericLiteral` → number.
fn string_to_number(s: &str) -> f64 {
    let t = s.trim_matches(|c: char| js_whitespace(c) || c == '\u{feff}');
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
    let mut mantissa = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        mantissa += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            mantissa += 1;
        }
    }
    if mantissa == 0 {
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

/// ECMAScript `Number::toString(x, 10)` — see `concerns/reasoning.rs`.
fn js_number_to_string(n: &serde_json::Number) -> String {
    let Some(x) = n.as_f64() else {
        return n.to_string();
    };
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == 0.0 {
        return "0".to_string();
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let a = x.abs();
    let (digits, exp10) = shortest_digits(a);
    if (1e-6..1e21).contains(&a) {
        let k = digits.len() as i32;
        let point = exp10 + 1;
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
    let mantissa = if digits.len() == 1 {
        digits
    } else {
        format!("{}.{}", &digits[..1], &digits[1..])
    };
    let exp_sign = if exp10 < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exp_sign}{}", exp10.abs())
}

/// Shortest round-trip digits of a positive finite `f64`, plus the exponent.
fn shortest_digits(a: f64) -> (String, i32) {
    let sci = format!("{a:e}");
    let (mantissa, exp) = sci.split_once('e').expect("`{:e}` always has an exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    (digits.to_string(), exp)
}

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values are measured from the live module, never typed from memory.

    #[test]
    fn known_levels_map_through_every_function() {
        for (level, budget) in LEVEL_TO_BUDGET {
            assert_eq!(effort_to_budget(&json!(level)), Some(budget), "{level}");
        }
        assert_eq!(EFFORT_LEVELS.len(), 6);
        assert_eq!(effort_to_budget(&json!("none")), Some(0));
    }

    #[test]
    fn effort_to_budget_takes_no_trim() {
        assert_eq!(effort_to_budget(&json!("HIGH")), Some(24576));
        assert_eq!(effort_to_budget(&json!("High")), Some(24576));
        // No trim here, unlike effortToThinkingLevel.
        assert_eq!(effort_to_budget(&json!(" high ")), None);
    }

    #[test]
    fn effort_to_budget_falsy_inputs() {
        for v in [json!(null), json!(0), json!(""), json!(false)] {
            assert_eq!(effort_to_budget(&v), None, "{v}");
        }
        // Truthy but not a level name.
        for v in [json!(5), json!("  "), json!([]), json!({}), json!(true)] {
            assert_eq!(effort_to_budget(&v), None, "{v}");
        }
    }

    #[test]
    fn effort_to_budget_prototype_names_are_the_recorded_deviation() {
        // JS: "constructor" -> function Object(), "__proto__" -> {}. Rust: None.
        for name in ["constructor", "__proto__", "toString", "valueOf"] {
            assert_eq!(effort_to_budget(&json!(name)), None, "{name}");
        }
    }

    #[test]
    fn effort_to_thinking_level_stringifies_everything() {
        assert_eq!(effort_to_thinking_level(&json!("max")), "high");
        assert_eq!(effort_to_thinking_level(&json!("MAX")), "high");
        assert_eq!(effort_to_thinking_level(&json!(" max ")), "high");
        assert_eq!(effort_to_thinking_level(&json!("none")), "minimal");
        assert_eq!(effort_to_thinking_level(&json!("off")), "minimal");
        assert_eq!(effort_to_thinking_level(&json!("high")), "high");
        assert_eq!(effort_to_thinking_level(&json!(null)), "null");
        assert_eq!(effort_to_thinking_level(&Value::Null), "null");
        assert_eq!(effort_to_thinking_level(&json!(5)), "5");
        assert_eq!(effort_to_thinking_level(&json!(true)), "true");
        assert_eq!(effort_to_thinking_level(&json!([])), "");
        assert_eq!(effort_to_thinking_level(&json!(["x"])), "x");
        assert_eq!(effort_to_thinking_level(&json!([1, 2])), "1,2");
        assert_eq!(effort_to_thinking_level(&json!({})), "[object object]");
    }

    #[test]
    fn budget_to_level_thresholds() {
        for (budget, want) in [
            (768, "minimal"),
            (769, "low"),
            (4096, "low"),
            (4097, "medium"),
            (16384, "medium"),
            (16385, "high"),
            (28672, "high"),
            (28673, "xhigh"),
            (80384, "xhigh"),
            (80385, "max"),
            (128000, "max"),
        ] {
            assert_eq!(budget_to_level(&json!(budget)), Some(want), "{budget}");
        }
    }

    #[test]
    fn budget_to_level_coerces_with_number() {
        assert_eq!(budget_to_level(&json!("8192")), Some("medium"));
        assert_eq!(budget_to_level(&json!("0x10")), Some("minimal"));
        assert_eq!(budget_to_level(&json!(true)), Some("minimal"));
        assert_eq!(budget_to_level(&json!([9000])), Some("medium"));
        assert_eq!(budget_to_level(&json!([[3]])), Some("minimal"));
        // `!b` catches NaN and 0.
        for v in [
            json!(null),
            json!(0),
            json!(""),
            json!([]),
            json!({}),
            json!([1, 2]),
            json!("abc"),
        ] {
            assert_eq!(budget_to_level(&v), None, "{v}");
        }
    }

    #[test]
    fn budget_to_level_handles_infinity() {
        let inf: Value = serde_json::from_str("1e400").unwrap_or(Value::Null);
        // JSON has no Infinity literal; the source sees a float. Test the branch
        // through string coercion, which reaches the same clamp.
        assert_eq!(budget_to_level(&json!("Infinity")), Some("max"));
        assert_eq!(budget_to_level(&inf), None); // 1e400 is not representable
    }

    #[test]
    fn budget_to_effort_table_differs_from_budget_to_level() {
        for (budget, want) in [
            (1, "low"),
            (2048, "low"),
            (2049, "medium"),
            (16384, "medium"),
            (16385, "high"),
            (80385, "high"), // budgetToLevel says "max" here
        ] {
            assert_eq!(budget_to_effort(&json!(budget)), Some(want), "{budget}");
        }
    }

    #[test]
    fn budget_to_effort_falls_through_on_nan() {
        // `!budget` is false for these, and every `<=` comparison with NaN is
        // false, so the source returns "high".
        for v in [json!({}), json!([1, 2]), json!("abc"), json!("12px")] {
            assert_eq!(budget_to_effort(&v), Some("high"), "{v}");
        }
        assert_eq!(budget_to_effort(&json!(true)), Some("low"));
        assert_eq!(budget_to_effort(&json!(" 2000 ")), Some("low"));
        assert_eq!(budget_to_effort(&json!("0x10")), Some("low"));
        assert_eq!(budget_to_effort(&json!([])), None); // Number([]) is 0
        assert_eq!(budget_to_effort(&json!([0])), None);
        assert_eq!(budget_to_effort(&json!([9000])), Some("medium"));
    }

    #[test]
    fn budget_to_effort_falsy_inputs() {
        for v in [json!(null), json!(0), json!(""), json!(false), json!("  ")] {
            assert_eq!(budget_to_effort(&v), None, "{v}");
        }
    }
}
