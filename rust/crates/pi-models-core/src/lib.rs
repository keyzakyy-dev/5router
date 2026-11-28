//! Port of the pure parts of `src/shared/utils/piModels.js` (Cluster 1b, stage 2).
//!
//! The whole module is pure: it builds/reads Pi `models.json` entries from
//! values the caller already holds. Nothing here touches the filesystem, the
//! environment, or `~/.pi/agent/models.json` — the settings route and the CLI
//! card do that and stay in JavaScript. Every export is ported.
//!
//! # Fidelity notes
//!
//! * `sanitizeCap` uses JS `Number(value)`, not `parseInt`: `true` is 1, a
//!   numeric string is accepted, `[]` is 0, `NaN`/`Infinity` fall back.
//! * `formatTokens` reproduces `Math.round`, `toFixed(2)` and `+`, including
//!   `"NaNk"` for uncoercible values and exponent form above 1e21.
//! * `readPiModels` keys `caps` with `String(entry.id)`; a missing id becomes
//!   `"undefined"` (as in JS), while the `ids` array gets `null` for it.
//! * `capOptions` uses `includes` (SameValueZero, so `1` matches `1.0`) and a
//!   stable sort by `a - b`, where a `NaN` difference compares equal.
//! * Object key order is meaningful and preserved: the workspace enables
//!   `serde_json/preserve_order`.
//!
//! # Known deviation
//!
//! Spreading a non-object `caps` (`{...[1,2]}` -> `{0:1,1:2}`) is not
//! reproduced; only a JSON object overrides Pi's defaults. Every key such a
//! spread could add is numeric and never read by `buildPiModelEntry`, so the
//! entry is unchanged — but `piModelCaps` itself would differ. Only arguments a
//! typed caller can produce are compared.

use serde_json::{Map, Number, Value};

/// The provider key 5Router writes into `~/.pi/agent/models.json`.
pub const PI_PROVIDER_KEY: &str = "5router";
/// The key earlier builds wrote. Still read so an existing config keeps working.
pub const PI_LEGACY_PROVIDER_KEY: &str = "9router";
/// Both spellings, in the order they are tried.
pub const PI_PROVIDER_KEYS: [&str; 2] = [PI_PROVIDER_KEY, PI_LEGACY_PROVIDER_KEY];
pub const PI_CONTEXT_WINDOWS: [u32; 4] = [200_000, 400_000, 600_000, 1_000_000];
pub const PI_MAX_TOKENS: [u32; 4] = [16_000, 32_000, 64_000, 128_000];
pub const PI_THINKING_LEVELS: [&str; 7] =
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const PI_ALL_THINKING_LEVELS: [&str; 7] = PI_THINKING_LEVELS;
pub const PI_DEFAULT_THINKING_LEVELS: [&str; 5] = ["off", "minimal", "low", "medium", "high"];
pub const PI_INPUT_VALUES: [&str; 2] = ["text", "image"];

pub const PI_DEFAULT_CONTEXT_WINDOW: f64 = 200_000.0;
pub const PI_DEFAULT_MAX_TOKENS: f64 = 64_000.0;
pub const PI_MAX_CONTEXT_WINDOW: f64 = 2_000_000.0;
pub const PI_MAX_MAX_TOKENS: f64 = 200_000.0;

/// `PI_DEFAULT_CAPS`, in source key order.
pub fn pi_default_caps() -> Value {
    let mut m = Map::new();
    m.insert("contextWindow".into(), num(PI_DEFAULT_CONTEXT_WINDOW));
    m.insert("maxTokens".into(), num(PI_DEFAULT_MAX_TOKENS));
    m.insert("input".into(), str_array(&["text"]));
    m.insert("reasoning".into(), Value::Bool(false));
    m.insert("thinkingLevels".into(), Value::Null);
    Value::Object(m)
}

/// `PI_CAP_LIMITS`.
pub fn pi_cap_limits() -> Value {
    let mut m = Map::new();
    m.insert("contextWindow".into(), num(PI_MAX_CONTEXT_WINDOW));
    m.insert("maxTokens".into(), num(PI_MAX_MAX_TOKENS));
    Value::Object(m)
}

/// `PI_LEVEL_VALUES` — 9Router spells "off" as "none".
pub fn pi_level_values() -> Value {
    let mut m = Map::new();
    m.insert("off".into(), Value::String("none".into()));
    Value::Object(m)
}

/// `piLevelValue(level)` — `PI_LEVEL_VALUES[level] ?? level`.
pub fn pi_level_value(level: &str) -> String {
    match level {
        "off" => "none".to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------
// JS value semantics
// ---------------------------------------------------------------------------

/// `Number(value)`.
pub fn js_to_number(v: &Value) -> f64 {
    match v {
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => string_to_number(s),
        // `Array.prototype.toString` joins with ",", so only 0- and 1-element
        // arrays can parse: `[]` -> "" -> 0, `[1500]` -> "1500".
        Value::Array(items) => match items.as_slice() {
            [] => 0.0,
            [Value::Null] => 0.0,
            [only] => string_to_number(&js_string(only)),
            _ => f64::NAN,
        },
        Value::Object(_) => f64::NAN,
    }
}

/// `String(value)`.
pub fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_to_string(n.as_f64().unwrap_or(f64::NAN)),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// ECMAScript `StringNumericLiteral` -> number (`Number("…")`).
fn string_to_number(s: &str) -> f64 {
    // JS trims WhiteSpace and LineTerminator, which includes U+FEFF.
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
    let mut mantissa_digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        mantissa_digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            mantissa_digits += 1;
        }
    }
    if mantissa_digits == 0 {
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

/// ECMAScript `Number::toString(x, 10)`.
fn js_number_to_string(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    if x == 0.0 {
        return "0".to_string(); // covers -0
    }
    let sign = if x < 0.0 { "-" } else { "" };
    let a = x.abs();
    if (1e-6..1e21).contains(&a) {
        let (digits, exp10) = shortest_digits(a);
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
    let (digits, exp10) = shortest_digits(a);
    let mantissa = if digits.len() == 1 {
        digits
    } else {
        format!("{}.{}", &digits[..1], &digits[1..])
    };
    let exp_sign = if exp10 < 0 { '-' } else { '+' };
    format!("{sign}{mantissa}e{exp_sign}{}", exp10.abs())
}

fn shortest_digits(a: f64) -> (String, i32) {
    let sci = format!("{a:e}");
    let (mantissa, exp) = sci.split_once('e').expect("`{:e}` always has an exponent");
    let exp: i32 = exp.parse().expect("integer exponent");
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let trimmed = digits.trim_end_matches('0');
    let digits = if trimmed.is_empty() { "0" } else { trimmed };
    (digits.to_string(), exp)
}

/// `Math.round(x)` — halves round toward +Infinity.
fn js_math_round(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let f = x.floor();
    if x - f >= 0.5 {
        f + 1.0
    } else {
        f
    }
}

/// `Number.prototype.toFixed(2)`.
fn js_to_fixed2(x: f64) -> String {
    if !x.is_finite() || x.abs() >= 1e21 {
        return js_number_to_string(x);
    }
    let neg = x < 0.0;
    // 40 decimals is enough to decide every tie: a tie at 2 decimals needs its
    // decimal expansion to end by digit 3, and any non-tie f64 is at least an
    // ulp (>= 1e-17 near 0.005) away from one.
    let s = format!("{:.40}", x.abs());
    let (int_part, frac) = s.split_once('.').expect("fixed formatting has a point");
    let round_up = frac.as_bytes()[2] >= b'5';
    let mut digits: Vec<u8> = format!("{int_part}{}", &frac[..2]).into_bytes();
    if round_up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let split = digits.len() - 2;
    let int = String::from_utf8_lossy(&digits[..split]).to_string();
    let frac = String::from_utf8_lossy(&digits[split..]).to_string();
    let body = if frac == "00" {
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

/// A `Value` as `JSON.stringify` would emit the same JS number.
fn num(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null; // JSON.stringify(NaN/Infinity) is "null"
    }
    if x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_992.0 {
        return Value::Number(Number::from(x as i64));
    }
    Number::from_f64(x).map_or(Value::Null, Value::Number)
}

fn str_array(items: &[&str]) -> Value {
    Value::Array(items.iter().map(|s| Value::String((*s).into())).collect())
}

/// JS truthiness.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `Array.prototype.includes` — SameValueZero.
fn js_includes(values: &[Value], needle: &Value) -> bool {
    values.iter().any(|v| js_same_value_zero(v, needle))
}

fn js_same_value_zero(a: &Value, b: &Value) -> bool {
    if let (Value::Number(x), Value::Number(y)) = (a, b) {
        let (x, y) = (
            x.as_f64().unwrap_or(f64::NAN),
            y.as_f64().unwrap_or(f64::NAN),
        );
        return x == y || (x.is_nan() && y.is_nan());
    }
    a == b
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object().and_then(|o| o.get(key))
}

// ---------------------------------------------------------------------------
// Ported exports
// ---------------------------------------------------------------------------

/// `formatTokens(n)` — `"1.5M"` below the megabyte boundary, `"1000k"` above.
pub fn format_tokens(n: &Value) -> String {
    let x = js_to_number(n);
    if x >= 1_000_000.0 {
        let fixed = js_to_fixed2(x / 1_000_000.0);
        // `+(…).toFixed(2)` -> number -> template literal.
        let back = string_to_number(&fixed);
        format!("{}M", js_number_to_string(back))
    } else {
        format!("{}k", js_number_to_string(js_math_round(x / 1000.0)))
    }
}

/// `sanitizeCap(v, fallback, max)` — `Number(v)`, finite, `> 0`, `<= max`.
pub fn sanitize_cap(v: &Value, fallback: f64, max: f64) -> f64 {
    let n = js_to_number(v);
    if n.is_finite() && n > 0.0 && n <= max {
        n
    } else {
        fallback
    }
}

/// `capOptions(values, current)` — append `current` and sort numerically.
pub fn cap_options(values: &[Value], current: &Value) -> Vec<Value> {
    if js_includes(values, current) {
        return values.to_vec();
    }
    let mut out = values.to_vec();
    out.push(current.clone());
    out.sort_by(|a, b| {
        let d = js_to_number(a) - js_to_number(b);
        if d < 0.0 {
            std::cmp::Ordering::Less
        } else if d > 0.0 {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal // includes NaN, which compares equal
        }
    });
    out
}

/// `piModelCaps(caps)` — Pi's defaults with the caller's capabilities on top.
pub fn pi_model_caps(caps: &Value) -> Map<String, Value> {
    let Value::Object(defaults) = pi_default_caps() else {
        unreachable!("pi_default_caps returns an object")
    };
    let mut merged = defaults;
    if let Value::Object(over) = caps {
        for (k, v) in over {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged
}

/// `readThinkingLevels(map)` — the levels a stored map leaves supported.
///
/// No map (or a non-object) means Pi's default set; an explicit `null` removes
/// a level, and `xhigh` / `max` count only when a provider value is mapped.
pub fn read_thinking_levels(map: &Value) -> Vec<&'static str> {
    let Value::Object(obj) = map else {
        return PI_DEFAULT_THINKING_LEVELS.to_vec();
    };
    PI_THINKING_LEVELS
        .iter()
        .filter(|level| {
            let mapped = obj.get(**level);
            if mapped == Some(&Value::Null) {
                return false;
            }
            if **level == "xhigh" || **level == "max" {
                return mapped.is_some();
            }
            true
        })
        .copied()
        .collect()
}

/// `levelsFromServer(raw)` — 9Router's level set in Pi's vocabulary.
///
/// `None` for a missing/empty list or a level Pi cannot express, so an
/// unfamiliar model keeps Pi's defaults.
pub fn levels_from_server(raw: &Value) -> Option<Vec<&'static str>> {
    let Value::Array(items) = raw else {
        return None;
    };
    if items.is_empty() {
        return None;
    }
    let mut seen: Vec<&'static str> = Vec::new();
    for item in items {
        let Value::String(s) = item else {
            return None;
        };
        let level = if s == "none" { "off" } else { s.as_str() };
        let known = PI_THINKING_LEVELS.iter().find(|l| **l == level)?;
        seen.push(known);
    }
    Some(
        PI_THINKING_LEVELS
            .iter()
            .filter(|level| seen.contains(*level))
            .copied()
            .collect(),
    )
}

/// `thinkingLevelMapFromLevels(levels)` — a full Pi level -> provider-value map.
pub fn thinking_level_map_from_levels(levels: &[Value]) -> Value {
    let mut m = Map::new();
    for level in PI_THINKING_LEVELS {
        let value = if levels.iter().any(|v| v.as_str() == Some(level)) {
            Value::String(pi_level_value(level))
        } else {
            Value::Null
        };
        m.insert(level.to_string(), value);
    }
    Value::Object(m)
}

/// `capsFromModelInfo(info)` — starting capabilities for a model added to the
/// card, in the source's key order (`contextWindow`, `maxTokens`, `input`,
/// `reasoning`, `thinkingLevels`).
pub fn caps_from_model_info(info: &Value) -> Value {
    let mut m = Map::new();
    m.insert(
        "contextWindow".into(),
        num(sanitize_cap(
            get(info, "contextWindow").unwrap_or(&Value::Null),
            PI_DEFAULT_CONTEXT_WINDOW,
            PI_MAX_CONTEXT_WINDOW,
        )),
    );
    m.insert(
        "maxTokens".into(),
        num(sanitize_cap(
            get(info, "maxOutput").unwrap_or(&Value::Null),
            PI_DEFAULT_MAX_TOKENS,
            PI_MAX_MAX_TOKENS,
        )),
    );
    let vision = get(info, "vision").is_some_and(js_truthy);
    m.insert(
        "input".into(),
        str_array(if vision {
            &["text", "image"]
        } else {
            &["text"]
        }),
    );
    m.insert(
        "reasoning".into(),
        Value::Bool(get(info, "reasoning") == Some(&Value::Bool(true))),
    );
    m.insert(
        "thinkingLevels".into(),
        match levels_from_server(get(info, "thinking_levels").unwrap_or(&Value::Null)) {
            Some(levels) => str_array(&levels),
            None => Value::Null,
        },
    );
    Value::Object(m)
}

/// `piInputHasImage(caps)`.
pub fn pi_input_has_image(caps: &Value) -> bool {
    get(caps, "input")
        .and_then(Value::as_array)
        .is_some_and(|items| items.iter().any(|v| v.as_str() == Some("image")))
}

/// `buildPiModelEntry(id, caps)` — one Pi `models.json` entry.
///
/// `thinkingLevelMap` is `{}` when thinking is off, a full map when the levels
/// are known, and absent when they are not. It is never `null`: Pi's
/// ThinkingLevelMapSchema is an object and a null map invalidates the file.
pub fn build_pi_model_entry(id: &str, caps: &Value) -> Value {
    let merged = pi_model_caps(caps);
    let nested = Value::Object(merged.clone());
    let reasoning = merged.get("reasoning") == Some(&Value::Bool(true));

    let mut entry = Map::new();
    entry.insert("id".into(), Value::String(id.to_string()));
    entry.insert("name".into(), Value::String(id.to_string()));
    entry.insert(
        "contextWindow".into(),
        merged.get("contextWindow").cloned().unwrap_or(Value::Null),
    );
    entry.insert(
        "maxTokens".into(),
        merged.get("maxTokens").cloned().unwrap_or(Value::Null),
    );
    entry.insert(
        "input".into(),
        str_array(if pi_input_has_image(&nested) {
            &["text", "image"]
        } else {
            &["text"]
        }),
    );
    entry.insert("reasoning".into(), Value::Bool(reasoning));

    if !reasoning {
        entry.insert("thinkingLevelMap".into(), Value::Object(Map::new()));
    } else if let Some(Value::Array(levels)) = merged.get("thinkingLevels") {
        entry.insert(
            "thinkingLevelMap".into(),
            thinking_level_map_from_levels(levels),
        );
    }

    Value::Object(entry)
}

/// `readPiModels(cfg)` — the card's model list and caps from a Pi config.
///
/// A string entry contributes only its id. A non-string entry contributes caps
/// keyed by `String(entry.id)` — `"undefined"` when the id is missing, exactly
/// as the JS object key comes out — while `ids` carries `null` for it.
pub fn read_pi_models(cfg: &Value) -> Option<Value> {
    // Both spellings: the rebrand's own, then the one earlier builds wrote.
    let list = get(cfg, "providers").and_then(|p| {
        PI_PROVIDER_KEYS
            .iter()
            .find_map(|key| get(p, key).and_then(|entry| get(entry, "models")))
    })?;
    let Value::Array(items) = list else {
        return None;
    };
    if items.is_empty() {
        return None;
    }

    let mut ids: Vec<Value> = Vec::new();
    let mut caps = Map::new();
    for entry in items {
        match entry {
            Value::String(s) => ids.push(Value::String(s.clone())),
            other => {
                let raw_id = get(other, "id").cloned();
                let key = match &raw_id {
                    Some(v) => js_string(v),
                    None => "undefined".to_string(),
                };
                let mut c = Map::new();
                c.insert(
                    "contextWindow".into(),
                    num(sanitize_cap(
                        get(other, "contextWindow").unwrap_or(&Value::Null),
                        PI_DEFAULT_CONTEXT_WINDOW,
                        PI_MAX_CONTEXT_WINDOW,
                    )),
                );
                c.insert(
                    "maxTokens".into(),
                    num(sanitize_cap(
                        get(other, "maxTokens").unwrap_or(&Value::Null),
                        PI_DEFAULT_MAX_TOKENS,
                        PI_MAX_MAX_TOKENS,
                    )),
                );
                c.insert(
                    "input".into(),
                    str_array(if pi_input_has_image(other) {
                        &["text", "image"]
                    } else {
                        &["text"]
                    }),
                );
                c.insert(
                    "reasoning".into(),
                    Value::Bool(get(other, "reasoning") == Some(&Value::Bool(true))),
                );
                c.insert(
                    "thinkingLevels".into(),
                    str_array(&read_thinking_levels(
                        get(other, "thinkingLevelMap").unwrap_or(&Value::Null),
                    )),
                );
                caps.insert(key, Value::Object(c));
                ids.push(raw_id.unwrap_or(Value::Null));
            }
        }
    }

    let mut out = Map::new();
    out.insert("ids".into(), Value::Array(ids));
    out.insert("caps".into(), Value::Object(caps));
    Some(Value::Object(out))
}

/// `sanitizePiInput(input)` — known values only, deduplicated, else absent.
pub fn sanitize_pi_input(input: &Value) -> Option<Vec<Value>> {
    let Value::Array(items) = input else {
        return None;
    };
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        let Some(s) = item.as_str() else { continue };
        if !PI_INPUT_VALUES.contains(&s) || js_includes(&out, item) {
            continue;
        }
        out.push(item.clone());
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// `sanitizePiThinkingLevelMap(map)` — Pi's levels holding a string or `null`.
pub fn sanitize_pi_thinking_level_map(map: &Value) -> Option<Map<String, Value>> {
    let Value::Object(obj) = map else {
        return None;
    };
    let mut clean = Map::new();
    for level in PI_ALL_THINKING_LEVELS {
        if let Some(v @ (Value::String(_) | Value::Null)) = obj.get(level) {
            clean.insert(level.to_string(), v.clone());
        }
    }
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// `sanitizePiModelCaps(raw)` — the capability fields Pi would accept.
pub fn sanitize_pi_model_caps(raw: &Value) -> Map<String, Value> {
    let mut clean = Map::new();
    if let Some(input) = sanitize_pi_input(get(raw, "input").unwrap_or(&Value::Null)) {
        clean.insert("input".into(), Value::Array(input));
    }
    if let Some(Value::Bool(b)) = get(raw, "reasoning") {
        clean.insert("reasoning".into(), Value::Bool(*b));
    }
    if let Some(map) =
        sanitize_pi_thinking_level_map(get(raw, "thinkingLevelMap").unwrap_or(&Value::Null))
    {
        clean.insert("thinkingLevelMap".into(), Value::Object(map));
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn format_tokens_matches_js() {
        assert_eq!(format_tokens(&json!(1_000_000)), "1M");
        assert_eq!(format_tokens(&json!(1_500_000)), "1.5M");
        assert_eq!(format_tokens(&json!(1_125_000)), "1.13M");
        assert_eq!(format_tokens(&json!(1_999_999)), "2M");
        assert_eq!(format_tokens(&json!(999_999)), "1000k");
        assert_eq!(format_tokens(&json!(1500)), "2k");
        assert_eq!(format_tokens(&json!(0)), "0k");
        assert_eq!(format_tokens(&json!(-1)), "0k");
        assert_eq!(format_tokens(&json!(null)), "0k");
        assert_eq!(format_tokens(&json!("1500")), "2k");
        assert_eq!(format_tokens(&json!("abc")), "NaNk");
        assert_eq!(format_tokens(&json!(true)), "0k");
        assert_eq!(format_tokens(&json!([])), "0k");
        assert_eq!(format_tokens(&json!([1500])), "2k");
        assert_eq!(format_tokens(&json!([1, 2])), "NaNk");
        assert_eq!(format_tokens(&json!(1e30)), "1e+24M");
    }

    #[test]
    fn sanitize_cap_uses_number_coercion() {
        assert_eq!(sanitize_cap(&json!("40000"), 5.0, 200_000.0), 40_000.0);
        assert_eq!(sanitize_cap(&json!(true), 5.0, 200_000.0), 1.0);
        assert_eq!(sanitize_cap(&json!(null), 5.0, 200_000.0), 5.0);
        assert_eq!(sanitize_cap(&json!("nope"), 5.0, 200_000.0), 5.0);
        assert_eq!(sanitize_cap(&json!(0), 7.0, 200_000.0), 7.0);
        assert_eq!(sanitize_cap(&json!(-3), 7.0, 200_000.0), 7.0);
        assert_eq!(sanitize_cap(&json!(400_000), 7.0, 200_000.0), 7.0);
    }

    #[test]
    fn levels_from_server_rules() {
        assert_eq!(
            levels_from_server(&json!(["none", "low", "medium", "high"])),
            Some(vec!["off", "low", "medium", "high"])
        );
        assert_eq!(levels_from_server(&json!(["none", "thinking"])), None);
        assert_eq!(levels_from_server(&json!([])), None);
        assert_eq!(levels_from_server(&json!(null)), None);
        assert_eq!(
            levels_from_server(&json!(["max", "none", "high", "low"])),
            Some(vec!["off", "low", "high", "max"])
        );
    }

    #[test]
    fn thinking_map_shape() {
        let m = thinking_level_map_from_levels(&[json!("off"), json!("high")]);
        assert_eq!(
            m,
            json!({"off":"none","minimal":null,"low":null,"medium":null,"high":"high","xhigh":null,"max":null})
        );
        let entry = build_pi_model_entry("a/b", &json!({}));
        assert_eq!(
            entry,
            json!({"id":"a/b","name":"a/b","contextWindow":200000,"maxTokens":64000,"input":["text"],"reasoning":false,"thinkingLevelMap":{}})
        );
    }

    #[test]
    fn cap_options_matches_by_value_not_representation() {
        let values = vec![json!(200_000), json!(400_000)];
        assert_eq!(cap_options(&values, &json!(400_000.0)), values);
        assert_eq!(
            cap_options(&[json!(16_000), json!(32_000)], &json!(20_000)),
            vec![json!(16_000), json!(20_000), json!(32_000)]
        );
    }

    #[test]
    fn sanitizers_drop_invalid_fields() {
        assert_eq!(
            sanitize_pi_input(&json!(["text", "image", "video", "text"])),
            Some(vec![json!("text"), json!("image")])
        );
        assert_eq!(sanitize_pi_input(&json!("text")), None);
        assert_eq!(sanitize_pi_thinking_level_map(&json!({ "bogus": 1 })), None);
        assert_eq!(sanitize_pi_model_caps(&json!({})), Map::new());
    }
}
