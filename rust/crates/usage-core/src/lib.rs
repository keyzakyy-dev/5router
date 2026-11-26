//! Port of `buildUsage` from `open-sse/translator/concerns/usage.js` (ADR-025).
//!
//! **Only `buildUsage`.** `toOpenAIUsage` and `USAGE_EXTRACTORS` stay in
//! JavaScript: `NaN`/`Infinity` reach their output untouched and
//! `USAGE_EXTRACTORS[kind]` walks the prototype chain, and neither has a
//! settled Rust contract yet.
//!
//! # The guards coerce, the values do not
//!
//! `cachedTokens > 0` is a relational comparison, which runs ToNumber on its
//! operand — but the emitted value is the **original**, not the number:
//!
//! ```text
//! cachedTokens: "5"  -> details present, cached_tokens: "5"
//! cachedTokens: true -> details present, cached_tokens: true
//! cachedTokens: [3]  -> details present, cached_tokens: [3]
//! cachedTokens: []   -> no details          (ToNumber([]) === 0)
//! ```
//!
//! [`js_to_number`] reproduces `ToNumber` for the guard, and the value stored is
//! a clone of the input value.
//!
//! # `undefined` versus `null`
//!
//! `prompt_tokens`, `completion_tokens` and `total_tokens` are written
//! unconditionally, so a missing property leaves the key present with the value
//! `undefined`; `null` keeps `null`. In JSON both serialise as `null`, so this
//! crate accepts `Option<&Value>` for them and stores `Value::Null` for both —
//! matching what the source produces once serialised (ADR-013's precedent).
//! `None` is `undefined`; `Some(Value::Null)` is `null`.

pub mod tracking;

use serde_json::{Map, Value};

/// `Number(value)` — ECMAScript `ToNumber`, used only by the `> 0` guards.
pub fn js_to_number(v: &Value) -> f64 {
    match v {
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

/// `String(value)` — only reached through a one-element array in [`js_to_number`].
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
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

/// ECMAScript `StringNumericLiteral` → number.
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

/// `value > 0` with ToNumber coercion. `NaN` compares false, as in JS.
fn is_positive(v: &Value) -> bool {
    js_to_number(v) > 0.0
}

/// `buildUsage({ promptTokens, completionTokens, totalTokens, cachedTokens,
/// cacheCreationTokens, reasoningTokens })`.
///
/// The three token arguments are `Option<&Value>` because the source writes
/// them unconditionally: a missing property leaves the key present holding
/// `undefined`. `JSON.stringify` **drops** a key whose value is `undefined`
/// but writes `null` for `null`, so `None` omits the key and
/// `Some(Value::Null)` writes it as `null`. Measured:
///
/// ```text
/// buildUsage({})                                   -> {}
/// buildUsage({promptTokens: null, ...})            -> {"prompt_tokens":null}
/// ```
///
/// `cached_tokens`/`cache_creation_tokens`/`reasoning_tokens` default to `0`
/// in the source; `None` here is that default and, being falsy, never opens a
/// details object.
pub fn build_usage(
    prompt_tokens: Option<&Value>,
    completion_tokens: Option<&Value>,
    total_tokens: Option<&Value>,
    cached_tokens: Option<&Value>,
    cache_creation_tokens: Option<&Value>,
    reasoning_tokens: Option<&Value>,
) -> Value {
    let mut usage = Map::new();
    // `undefined` drops the key in JSON; `null` keeps it.
    for (key, value) in [
        ("prompt_tokens", prompt_tokens),
        ("completion_tokens", completion_tokens),
        ("total_tokens", total_tokens),
    ] {
        if let Some(v) = value {
            usage.insert(key.into(), v.clone());
        }
    }

    let cached_positive = cached_tokens.is_some_and(is_positive);
    let creation_positive = cache_creation_tokens.is_some_and(is_positive);
    if cached_positive || creation_positive {
        let mut details = Map::new();
        if cached_positive {
            details.insert(
                "cached_tokens".into(),
                cached_tokens.cloned().unwrap_or(Value::Null),
            );
        }
        if creation_positive {
            details.insert(
                "cache_creation_tokens".into(),
                cache_creation_tokens.cloned().unwrap_or(Value::Null),
            );
        }
        usage.insert("prompt_tokens_details".into(), Value::Object(details));
    }

    if reasoning_tokens.is_some_and(is_positive) {
        let mut details = Map::new();
        details.insert(
            "reasoning_tokens".into(),
            reasoning_tokens.cloned().unwrap_or(Value::Null),
        );
        usage.insert("completion_tokens_details".into(), Value::Object(details));
    }

    Value::Object(usage)
}

// ---------------------------------------------------------------------------
// `toOpenAIUsage` — ADR-026
// ---------------------------------------------------------------------------

/// The five `kind`s production actually sends. Anything else is `None`
/// (ADR-026 deviation: the JS module would also answer for prototype keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
    Claude,
    Gemini,
    Kiro,
    Ollama,
    Commandcode,
}

impl UsageKind {
    /// `None` for a kind outside the production set — the deliberate contract.
    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "claude" => Some(Self::Claude),
            "gemini" => Some(Self::Gemini),
            "kiro" => Some(Self::Kiro),
            "ollama" => Some(Self::Ollama),
            "commandcode" => Some(Self::Commandcode),
            _ => None,
        }
    }
}

/// JS truthiness, for the `!raw` guard.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `n(v) => typeof v === "number" ? v : 0` — the extractors' field reader.
///
/// The value is kept as `f64`, not narrowed to JSON, so `NaN` and `Infinity`
/// survive the arithmetic exactly as they do in JS. `serde_json` cannot hold
/// either, so they are only turned into `null` when the object is built
/// ([`js_number_value`]).
fn n(raw: &Value, key: &str) -> f64 {
    match raw.as_object().and_then(|o| o.get(key)) {
        Some(Value::Number(x)) => x.as_f64().unwrap_or(f64::NAN),
        _ => 0.0,
    }
}

/// A computed `f64` as `JSON.stringify` would write it.
///
/// `NaN` and the infinities become `null`; an integral value inside the safe
/// range becomes a JSON integer (`1`, not `1.0`); everything else is the
/// shortest round-tripping float.
fn js_number_value(x: f64) -> Value {
    if !x.is_finite() {
        return Value::Null; // JSON.stringify(NaN/Infinity) is "null"
    }
    if x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_992.0 {
        return Value::Number(serde_json::Number::from(x as i64));
    }
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

/// Arguments for [`build_usage`], as the extractors produce them.
///
/// Kept as `f64` so non-finite results reach the guards intact; converted at
/// the last moment by [`Self::emit`].
struct UsageArgs {
    prompt: f64,
    completion: f64,
    total: f64,
    cached: Option<f64>,
    cache_creation: Option<f64>,
    reasoning: Option<f64>,
}

impl UsageArgs {
    fn emit(self) -> Value {
        let cached = self.cached.map(js_number_value);
        let creation = self.cache_creation.map(js_number_value);
        let reasoning = self.reasoning.map(js_number_value);
        build_usage(
            Some(&js_number_value(self.prompt)),
            Some(&js_number_value(self.completion)),
            Some(&js_number_value(self.total)),
            cached.as_ref(),
            creation.as_ref(),
            reasoning.as_ref(),
        )
    }
}

/// `toOpenAIUsage(raw, kind)` — provider-native usage → OpenAI usage object.
///
/// Returns `None` where the source returns `null` (unknown kind, or `raw` that
/// is missing / not an object). `[]` is an object in JS, so an empty array is
/// accepted and yields zeros — reproduced.
///
/// Non-finite values are *computed* with full JavaScript semantics (the guards
/// still compare them, `||` still treats them as truthy) and become `null`
/// only at serialisation. See ADR-026.
pub fn to_openai_usage(raw: &Value, kind: &str) -> Option<Value> {
    let extractor = UsageKind::parse(kind)?;
    if !js_truthy(raw) || !raw.is_object() && !raw.is_array() {
        return None;
    }

    let args = match extractor {
        UsageKind::Claude => {
            let input = n(raw, "input_tokens");
            let output = n(raw, "output_tokens");
            let cache_read = n(raw, "cache_read_input_tokens");
            let cache_create = n(raw, "cache_creation_input_tokens");
            let prompt = input + cache_read + cache_create;
            UsageArgs {
                prompt,
                completion: output,
                total: prompt + output,
                cached: Some(cache_read),
                cache_creation: Some(cache_create),
                reasoning: None,
            }
        }
        UsageKind::Gemini => {
            let cached = n(raw, "cachedContentTokenCount");
            let prompt = n(raw, "promptTokenCount");
            let thoughts = n(raw, "thoughtsTokenCount");
            let total = n(raw, "totalTokenCount");
            let mut candidates = n(raw, "candidatesTokenCount");
            // Fallback: derive candidates from total when upstream omits it.
            // `candidates === 0` is a strict compare, so -0 counts as 0 and
            // NaN does not.
            if candidates == 0.0 && total > 0.0 {
                candidates = total - prompt - thoughts;
                if candidates < 0.0 {
                    candidates = 0.0;
                }
            }
            UsageArgs {
                prompt,
                completion: candidates + thoughts,
                total,
                cached: Some(cached),
                cache_creation: None,
                reasoning: Some(thoughts),
            }
        }
        UsageKind::Kiro => {
            let input = n(raw, "inputTokens");
            let output = n(raw, "outputTokens");
            // `n(a) || n(b) || n(c)` — 0 and NaN are falsy, so the chain keeps
            // falling through to the next field.
            let cached = or_chain(&[
                n(raw, "cache_read_input_tokens"),
                n(raw, "cachedTokens"),
                n(raw, "cached_tokens"),
            ]);
            let creation = n(raw, "cache_creation_input_tokens");
            UsageArgs {
                prompt: input,
                completion: output,
                total: input + output,
                cached: if cached > 0.0 { Some(cached) } else { None },
                cache_creation: if creation > 0.0 { Some(creation) } else { None },
                reasoning: None,
            }
        }
        UsageKind::Ollama => {
            let input = n(raw, "prompt_eval_count");
            let output = n(raw, "eval_count");
            UsageArgs {
                prompt: input,
                completion: output,
                total: input + output,
                cached: Some(n(raw, "prompt_eval_cached_count")),
                cache_creation: None,
                reasoning: None,
            }
        }
        UsageKind::Commandcode => {
            let input = n(raw, "inputTokens");
            let output = n(raw, "outputTokens");
            // `typeof raw.totalTokens === "number"` — a numeric string does not
            // qualify and falls back to the sum.
            let total = match raw.as_object().and_then(|o| o.get("totalTokens")) {
                Some(Value::Number(x)) => x.as_f64().unwrap_or(f64::NAN),
                _ => input + output,
            };
            let details = raw
                .as_object()
                .and_then(|o| o.get("inputTokenDetails"))
                .filter(|v| v.is_object());
            let read = details.map_or(0.0, |d| n(d, "cacheReadTokens"));
            let write = details.map_or(0.0, |d| n(d, "cacheWriteTokens"));
            UsageArgs {
                prompt: input,
                completion: output,
                total,
                cached: Some(read),
                cache_creation: Some(write),
                reasoning: None,
            }
        }
    };

    Some(args.emit())
}

/// `a || b || c` for numeric operands: the first truthy (non-zero, non-NaN)
/// value, or the last one when none is truthy (matching `||`'s final operand).
fn or_chain(values: &[f64]) -> f64 {
    for v in values {
        if *v != 0.0 && !v.is_nan() {
            return *v;
        }
    }
    *values.last().expect("non-empty chain")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn build(
        p: Value,
        c: Value,
        t: Value,
        cached: Option<Value>,
        creation: Option<Value>,
        reasoning: Option<Value>,
    ) -> Value {
        build_usage(
            Some(&p),
            Some(&c),
            Some(&t),
            cached.as_ref(),
            creation.as_ref(),
            reasoning.as_ref(),
        )
    }

    #[test]
    fn no_details_without_positive_cache_or_reasoning() {
        assert_eq!(
            build(json!(1), json!(2), json!(3), None, None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3})
        );
        assert_eq!(
            build(
                json!(1),
                json!(2),
                json!(3),
                Some(json!(0)),
                Some(json!(0)),
                Some(json!(0))
            ),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3})
        );
        assert_eq!(
            build(
                json!(1),
                json!(2),
                json!(3),
                Some(json!(-1)),
                None,
                Some(json!(-5))
            ),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3})
        );
    }

    #[test]
    fn details_open_only_for_positive_values() {
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!(4)), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cached_tokens":4}})
        );
        assert_eq!(
            build(json!(1), json!(2), json!(3), None, Some(json!(7)), None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cache_creation_tokens":7}})
        );
        assert_eq!(
            build(
                json!(1),
                json!(2),
                json!(3),
                Some(json!(4)),
                Some(json!(7)),
                Some(json!(9))
            ),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cached_tokens":4,"cache_creation_tokens":7},
                   "completion_tokens_details":{"reasoning_tokens":9}})
        );
    }

    #[test]
    fn guards_coerce_but_values_are_stored_verbatim() {
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!("5")), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cached_tokens":"5"}})
        );
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!(true)), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cached_tokens":true}})
        );
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!([3])), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,
                   "prompt_tokens_details":{"cached_tokens":[3]}})
        );
        // ToNumber([]) === 0, so no details object.
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!([])), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3})
        );
        // "abc" is NaN, which compares false.
        assert_eq!(
            build(json!(1), json!(2), json!(3), Some(json!("abc")), None, None),
            json!({"prompt_tokens":1,"completion_tokens":2,"total_tokens":3})
        );
    }

    #[test]
    fn token_values_pass_through_unchanged() {
        assert_eq!(
            build(json!("abc"), Value::Null, json!(3), None, None, None),
            json!({"prompt_tokens":"abc","completion_tokens":null,"total_tokens":3})
        );
        // A missing property is `undefined`: JSON drops the key entirely.
        assert_eq!(build_usage(None, None, None, None, None, None), json!({}));
    }

    #[test]
    fn output_key_order_matches_the_source() {
        let out = build(
            json!(1),
            json!(2),
            json!(3),
            Some(json!(4)),
            Some(json!(7)),
            Some(json!(9)),
        );
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3,"prompt_tokens_details":{"cached_tokens":4,"cache_creation_tokens":7},"completion_tokens_details":{"reasoning_tokens":9}}"#
        );
    }

    #[test]
    fn unknown_kind_is_none_and_raw_guards_follow_the_source() {
        for kind in ["constructor", "toString", "valueOf", "", "CLAUDE", "openai"] {
            assert_eq!(
                to_openai_usage(&json!({"input_tokens": 1}), kind),
                None,
                "{kind}"
            );
        }
        for raw in [
            Value::Null,
            json!(5),
            json!(true),
            json!(false),
            json!(""),
            json!("str"),
        ] {
            assert_eq!(to_openai_usage(&raw, "claude"), None);
        }
        // `[]` is an object in JS, so it passes the guard and yields zeros.
        assert_eq!(
            to_openai_usage(&json!([]), "claude"),
            Some(json!({"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}))
        );
    }

    #[test]
    fn non_finite_is_computed_then_nulled_at_the_boundary() {
        // Two finite operands whose sum overflows.
        let out = to_openai_usage(
            &json!({"input_tokens": 1e308, "output_tokens": 1, "cache_read_input_tokens": 1e308}),
            "claude",
        )
        .expect("object raw");
        assert_eq!(out["prompt_tokens"], Value::Null);
        assert_eq!(out["total_tokens"], Value::Null);
        assert_eq!(out["completion_tokens"], json!(1));
        // The guard compared the real `1e308`, not a null, so details exist.
        assert_eq!(
            out["prompt_tokens_details"],
            json!({"cached_tokens": 1e308})
        );
    }

    #[test]
    fn kiro_or_chain_falls_through_zero() {
        let out = to_openai_usage(
            &json!({"inputTokens": 10, "outputTokens": 5,
                    "cache_read_input_tokens": 0, "cachedTokens": 0, "cached_tokens": 6}),
            "kiro",
        )
        .expect("object raw");
        assert_eq!(out["prompt_tokens_details"], json!({"cached_tokens": 6}));

        let none = to_openai_usage(
            &json!({"inputTokens": 10, "outputTokens": 5, "cache_read_input_tokens": 0}),
            "kiro",
        )
        .expect("object raw");
        assert!(none.get("prompt_tokens_details").is_none());
    }

    #[test]
    fn gemini_fallback_and_commandcode_total() {
        assert_eq!(
            to_openai_usage(
                &json!({"promptTokenCount": 100, "candidatesTokenCount": 0,
                        "thoughtsTokenCount": 0, "totalTokenCount": 150}),
                "gemini"
            )
            .unwrap()["completion_tokens"],
            json!(50)
        );
        assert_eq!(
            to_openai_usage(
                &json!({"promptTokenCount": 200, "candidatesTokenCount": 0, "totalTokenCount": 100}),
                "gemini"
            )
            .unwrap()["completion_tokens"],
            json!(0)
        );
        assert_eq!(
            to_openai_usage(
                &json!({"inputTokens": 10, "outputTokens": 5, "totalTokens": "99"}),
                "commandcode"
            )
            .unwrap()["total_tokens"],
            json!(15)
        );
    }

    #[test]
    fn number_coercion_matches_javascript() {
        assert_eq!(js_to_number(&json!(null)), 0.0);
        assert_eq!(js_to_number(&json!(true)), 1.0);
        assert_eq!(js_to_number(&json!(" 5 ")), 5.0);
        assert_eq!(js_to_number(&json!("0x10")), 16.0);
        assert_eq!(js_to_number(&json!([])), 0.0);
        assert_eq!(js_to_number(&json!([3])), 3.0);
        assert!(js_to_number(&json!([1, 2])).is_nan());
        assert!(js_to_number(&json!({})).is_nan());
        assert!(js_to_number(&json!("abc")).is_nan());
    }
}
