//! Port of the pure half of `open-sse/utils/usageTracking.js` (ADR-058).
//!
//! | JS | Rust |
//! |---|---|
//! | `addBufferToUsage(usage)` | [`add_buffer_to_usage`] |
//! | `filterUsageForFormat(usage, targetFormat)` | [`filter_usage_for_format`] |
//! | `normalizeUsage(usage)` | [`normalize_usage`] |
//! | `canonicalizeUsage(usage)` | [`canonicalize_usage`] |
//! | `hasValidUsage(usage)` | [`has_valid_usage`] |
//! | `extractUsage(chunk)` | [`extract_usage`] |
//! | `mergeUsage(prev, next)` | [`merge_usage`] |
//! | `estimateInputTokens(body)` | [`estimate_input_tokens`] |
//! | `estimateOutputTokens(contentLength)` | [`estimate_output_tokens`] |
//! | `formatUsage(in, out, targetFormat)` | [`format_usage`] |
//! | `estimateUsage(body, contentLength, targetFormat)` | [`estimate_usage`] |
//!
//! **Not ported:** `logUsage` (a `console.log` behind `LOG_USAGE_VERBOSE`) and
//! `COLORS` (its only consumer). Neither reaches a client.
//!
//! Several functions **return their input unchanged** when it is not a plain
//! object (`null`, a string, an array for some). Those inputs have no `&Value`
//! equivalent in a Rust caller, but `filterUsageForFormat` and `addBufferToUsage`
//! still take `&Value` and clone it, so the identity branch is preserved where
//! it is representable.

use js_number_core::js_json_stringify;
use serde_json::{Map, Value};

/// `BUFFER_TOKENS` — headroom added so an estimate never lands exactly at the
/// context limit.
const BUFFER_TOKENS: f64 = 2000.0;

/// JS truthiness (`if (x)`). Local copy, per ADR-008 rule 1.
fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `typeof x === "object"` with `x` truthy — true for objects and arrays, false
/// for `null`.
fn is_object_like(v: &Value) -> bool {
    matches!(v, Value::Object(_) | Value::Array(_))
}

/// `Number(v)` restricted to the finite result, or `None` for `NaN`/`±Infinity`.
///
/// The source's `assignNumber` writes `Number(value)` when
/// `Number.isFinite(Number(value))`.
fn finite_number(v: &Value) -> Option<f64> {
    let n = crate::js_to_number(v);
    n.is_finite().then_some(n)
}

/// A finite `f64` back to a JSON number. `serde_json::from_f64` is `None` for
/// `NaN`/`Infinity`, which `finite_number` already filtered out.
fn number_value(n: f64) -> Value {
    let integral = n.fract() == 0.0 && n.abs() < 9e15;
    if integral {
        Value::Number(serde_json::Number::from(n as i64))
    } else {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

/// `addBufferToUsage(usage)` — adds [`BUFFER_TOKENS`] to each present token
/// total, computing a missing `total_tokens` from prompt + completion.
///
/// Arithmetic is JS arithmetic: `"5" + 2000` is the string `"52000"`, while
/// `5 + 2000` is `2005`. `js_to_number` would erase that, so each field is
/// added with the source's own `+`:
/// - a string operand concatenates (the other side rendered with `String()`),
/// - arrays/objects go through `ToPrimitive` → `ToNumber` only when the other
///   operand is a number, which it always is here (`BUFFER_TOKENS`).
///
/// The value written back is whatever JS produced, so a `null` operand yields
/// `2000` and an object yields `NaN` — but `NaN` cannot be stored in JSON, and
/// the source only ever sees finite numbers from `normalizeUsage`. Strings,
/// though, do occur, so the concatenation branch is reproduced.
pub fn add_buffer_to_usage(usage: &Value) -> Value {
    // `!usage || typeof usage !== "object"`. Arrays pass that check and
    // `{...usage}` spreads them into an object keyed by index, so `[1,2]`
    // becomes `{"0":1,"1":2}` — reproduced rather than short-circuited.
    let obj = match usage {
        Value::Object(obj) => obj.clone(),
        Value::Array(items) if !items.is_empty() => {
            let mut spread = Map::new();
            for (i, v) in items.iter().enumerate() {
                spread.insert(i.to_string(), v.clone());
            }
            spread
        }
        _ => return usage.clone(),
    };

    let mut result = obj.clone();
    for key in ["input_tokens", "prompt_tokens", "total_tokens"] {
        // `!== undefined` — a `null` value is added (`null + 2000` = 2000).
        if let Some(v) = obj.get(key) {
            result.insert(key.into(), add_buffer(v));
        }
    }

    // `result.prompt_tokens + result.completion_tokens` reads the **already
    // buffered** values, so `{prompt_tokens: 10, completion_tokens: 5}` yields
    // 2010 + 5 = 2015, not 15.
    if !obj.contains_key("total_tokens")
        && obj.contains_key("prompt_tokens")
        && obj.contains_key("completion_tokens")
    {
        let prompt = result.get("prompt_tokens").expect("checked").clone();
        let completion = result.get("completion_tokens").expect("checked").clone();
        result.insert("total_tokens".into(), js_add(&prompt, &completion));
    }

    Value::Object(result)
}

/// `v += 2000` for a non-null `v` (`undefined` is skipped by the caller).
fn add_buffer(v: &Value) -> Value {
    js_add(v, &number_value(BUFFER_TOKENS))
}

/// The `+` operator for a JSON operand pair: number addition when both sides
/// are numbers, string concatenation otherwise (JS `ToPrimitive` then `+`).
fn js_add(a: &Value, b: &Value) -> Value {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            number_value(x.as_f64().unwrap_or(0.0) + y.as_f64().unwrap_or(0.0))
        }
        (Value::Null, Value::Number(y)) => number_value(y.as_f64().unwrap_or(0.0)),
        (Value::Number(x), Value::Null) => number_value(x.as_f64().unwrap_or(0.0)),
        // Both `null` → `0 + 0`; `undefined + 2000` is already filtered out.
        (Value::Null, Value::Null) => number_value(0.0),
        (Value::Bool(x), Value::Bool(y)) => number_value(*x as i32 as f64 + *y as i32 as f64),
        _ => {
            let left = primitive_string(a);
            let right = primitive_string(b);
            Value::String(format!("{left}{right}"))
        }
    }
}

/// `ToPrimitive` for `+` when the other operand is a string: objects become
/// `[object Object]`, arrays join with `,`, `null`/`true`/numbers render as
/// their `String()`.
fn primitive_string(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => primitive_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// The field lists `filterUsageForFormat` keeps per target format, in source
/// order.
fn format_fields(target_format: &str) -> &'static [&'static str] {
    use formats_core::*;

    if target_format == CLAUDE {
        &[
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "estimated",
        ]
    } else if target_format == GEMINI || target_format == GEMINI_CLI || target_format == ANTIGRAVITY
    {
        &[
            "promptTokenCount",
            "candidatesTokenCount",
            "totalTokenCount",
            "cachedContentTokenCount",
            "thoughtsTokenCount",
            "estimated",
        ]
    } else if target_format == OPENAI_RESPONSES || target_format == OPENAI_RESPONSE {
        &[
            "input_tokens",
            "output_tokens",
            "input_tokens_details",
            "output_tokens_details",
            "estimated",
        ]
    } else {
        // OPENAI (the default), CODEX, KIRO, OLLAMA, …
        &[
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "cached_tokens",
            "reasoning_tokens",
            "prompt_tokens_details",
            "completion_tokens_details",
            "estimated",
        ]
    }
}

/// `filterUsageForFormat(usage, targetFormat)` — keeps only the fields the
/// target format accepts.
///
/// A key survives when it is present **and not `undefined`**; since a JSON
/// object cannot hold `undefined`, presence is enough. A `null` value survives.
pub fn filter_usage_for_format(usage: &Value, target_format: &str) -> Value {
    let Value::Object(obj) = usage else {
        return usage.clone();
    };

    let mut filtered = Map::new();
    for field in format_fields(target_format) {
        if let Some(v) = obj.get(*field) {
            filtered.insert(field.to_string(), v.clone());
        }
    }
    Value::Object(filtered)
}

/// `normalizeUsage(usage)` — a fresh object holding only the known token
/// fields, each coerced with `Number()` and kept only when finite.
///
/// Returns `None` for a non-object, an array, or an object that produced no
/// field at all.
pub fn normalize_usage(usage: &Value) -> Option<Value> {
    if !matches!(usage, Value::Object(_)) {
        return None;
    }

    let mut normalized = Map::new();
    for key in [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
        "cached_tokens",
        "reasoning_tokens",
    ] {
        // `if (value === undefined || value === null) return;`
        if let Some(v) = usage.get(key).filter(|v| !v.is_null()) {
            if let Some(n) = finite_number(v) {
                normalized.insert(key.into(), number_value(n));
            }
        }
    }

    // The two nested details are forwarded by reference, so a non-object value
    // (`typeof null === "object"` is true for `null`, but the source also
    // checks truthiness) is dropped.
    for key in ["prompt_tokens_details", "completion_tokens_details"] {
        if let Some(v @ (Value::Object(_) | Value::Array(_))) = usage.get(key) {
            normalized.insert(key.into(), v.clone());
        }
    }

    (!normalized.is_empty()).then(|| Value::Object(normalized))
}

/// `Number(v)` with `NaN` mapped to `0` — the source's `num()` helper.
fn num_or_zero(v: Option<&Value>) -> f64 {
    v.and_then(finite_number).unwrap_or(0.0)
}

/// First present operand of `a ?? b`, in JSON terms.
fn coalesce<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    a.filter(|v| !v.is_null()).or(b.filter(|v| !v.is_null()))
}

/// `canonicalizeUsage(usage)` — folds the cache fields into one convention:
/// `prompt_tokens` includes cache read + creation, `cached_tokens` is the read
/// subset.
///
/// The discriminator is the **absence** of `cached_tokens`, which is what makes
/// the function idempotent. `reasoning_tokens` is written only when positive.
pub fn canonicalize_usage(usage: &Value) -> Option<Value> {
    if !matches!(usage, Value::Object(_)) {
        return None;
    }

    let completion = num_or_zero(coalesce(
        usage.get("completion_tokens"),
        usage.get("output_tokens"),
    ));
    let reasoning = num_or_zero(usage.get("reasoning_tokens"));
    let cache_creation = num_or_zero(coalesce(
        usage.get("cache_creation_input_tokens"),
        usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cache_creation_tokens")),
    ));

    let mut prompt = num_or_zero(coalesce(
        usage.get("prompt_tokens"),
        usage.get("input_tokens"),
    ));
    let cached;

    let claude_path = usage.get("cached_tokens").is_none()
        && (usage.get("cache_read_input_tokens").is_some()
            || usage.get("cache_creation_input_tokens").is_some());
    if claude_path {
        cached = num_or_zero(usage.get("cache_read_input_tokens"));
        prompt += cached + cache_creation;
    } else {
        cached = num_or_zero(coalesce(
            usage.get("cached_tokens"),
            usage
                .get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens")),
        ));
    }

    let mut result = Map::new();
    result.insert("prompt_tokens".into(), number_value(prompt));
    result.insert("completion_tokens".into(), number_value(completion));
    result.insert("total_tokens".into(), number_value(prompt + completion));
    result.insert("cached_tokens".into(), number_value(cached));
    result.insert(
        "cache_creation_input_tokens".into(),
        number_value(cache_creation),
    );
    if reasoning > 0.0 {
        result.insert("reasoning_tokens".into(), number_value(reasoning));
    }
    Some(Value::Object(result))
}

/// `hasValidUsage(usage)` — true when at least one known token field is a
/// **number** greater than zero.
pub fn has_valid_usage(usage: &Value) -> bool {
    const TOKEN_FIELDS: [&str; 7] = [
        "prompt_tokens",
        "completion_tokens",
        "total_tokens",
        "input_tokens",
        "output_tokens",
        "promptTokenCount",
        "candidatesTokenCount",
    ];
    TOKEN_FIELDS.iter().any(|field| {
        usage
            .get(*field)
            .and_then(Value::as_f64)
            .is_some_and(|n| n > 0.0)
    })
}

/// Build the `{ prompt_tokens, completion_tokens, ... }` object an extractor
/// hands to `normalizeUsage`.
///
/// `undefined` is a *missing key* here: passing `None` omits it, which is what
/// `normalizeUsage`'s `value === undefined` guard then skips.
fn raw_usage(entries: Vec<(&str, Option<Value>)>) -> Value {
    let mut out = Map::new();
    for (key, value) in entries {
        if let Some(v) = value {
            out.insert(key.into(), v);
        }
    }
    Value::Object(out)
}

/// A field copied verbatim, `None` when the source object does not have it.
fn field(obj: &Value, key: &str) -> Option<Value> {
    obj.get(key).cloned()
}

/// The `x || 0` the extractors apply to `prompt_tokens`/`completion_tokens`,
/// in place on the raw map they hand to `normalizeUsage` (`undefined || 0`
/// writes `0`, so the key becomes present).
fn or_zero(raw: &mut Value) {
    let Some(map) = raw.as_object_mut() else {
        return;
    };
    for key in ["prompt_tokens", "completion_tokens"] {
        if !map.get(key).is_some_and(is_truthy) {
            map.insert(key.into(), Value::Number(0.into()));
        }
    }
}

/// `extractUsage(chunk)` — normalizes usage out of any supported chunk shape.
///
/// Branch order matters: Claude `message_start`, Claude `message_delta`,
/// Responses `response.completed`/`response.done`, OpenAI (including
/// DeepSeek's `prompt_cache_hit_tokens`), Gemini `usageMetadata` (also nested
/// under `response`), then Ollama NDJSON.
/// `extractUsage(chunk)` — normalizes usage out of any supported chunk shape.
///
/// Branch order matters: Claude `message_start`, Claude `message_delta`,
/// Responses `response.completed`/`response.done`, OpenAI (including
/// DeepSeek's `prompt_cache_hit_tokens`), Gemini `usageMetadata` (also nested
/// under `response`), then Ollama NDJSON.
pub fn extract_usage(chunk: &Value) -> Option<Value> {
    if !matches!(chunk, Value::Object(_)) {
        return None;
    }

    let kind = chunk.get("type").and_then(Value::as_str);

    if kind == Some("message_start") {
        if let Some(u @ Value::Object(_)) = chunk.get("message").and_then(|m| m.get("usage")) {
            return normalize_usage(&claude_usage(u));
        }
    }

    if kind == Some("message_delta") {
        if let Some(u @ Value::Object(_)) = chunk.get("usage") {
            return normalize_usage(&claude_usage(u));
        }
    }

    if matches!(kind, Some("response.completed" | "response.done")) {
        if let Some(u @ Value::Object(_)) = chunk.get("response").and_then(|r| r.get("usage")) {
            return normalize_usage(&responses_usage(u));
        }
    }

    if let Some(u @ Value::Object(_)) = chunk.get("usage") {
        if u.get("prompt_tokens").is_some() {
            return normalize_usage(&openai_usage(u));
        }
    }

    let usage_meta = chunk
        .get("usageMetadata")
        .or_else(|| chunk.get("response").and_then(|r| r.get("usageMetadata")))
        .filter(|v| is_truthy(v))
        .filter(|v| matches!(v, Value::Object(_)));
    if let Some(meta) = usage_meta {
        return normalize_usage(&gemini_usage(meta));
    }

    let is_ollama_final = chunk.get("done") == Some(&Value::Bool(true))
        && chunk
            .get("prompt_eval_count")
            .and_then(Value::as_f64)
            .is_some();
    if is_ollama_final {
        return normalize_usage(&ollama_usage(chunk));
    }

    None
}

/// Claude: `prompt_tokens` from `input_tokens || 0`, cache fields verbatim.
fn claude_usage(u: &Value) -> Value {
    let mut raw = raw_usage(vec![
        ("prompt_tokens", field(u, "input_tokens")),
        ("completion_tokens", field(u, "output_tokens")),
        (
            "cache_read_input_tokens",
            field(u, "cache_read_input_tokens"),
        ),
        (
            "cache_creation_input_tokens",
            field(u, "cache_creation_input_tokens"),
        ),
    ]);
    or_zero(&mut raw);
    raw
}

/// Responses API: `input_tokens || prompt_tokens || 0`, plus a synthesized
/// `prompt_tokens_details` when the cached count is truthy.
fn responses_usage(u: &Value) -> Value {
    let cached = u
        .get("input_tokens_details")
        .and_then(|d| d.get("cached_tokens"));
    let details = cached.filter(|v| is_truthy(v)).map(|v| {
        let mut d = Map::new();
        d.insert("cached_tokens".into(), v.clone());
        Value::Object(d)
    });
    let mut raw = raw_usage(vec![
        (
            "prompt_tokens",
            u.get("input_tokens")
                .filter(|v| is_truthy(v))
                .or_else(|| u.get("prompt_tokens"))
                .cloned(),
        ),
        (
            "completion_tokens",
            u.get("output_tokens")
                .filter(|v| is_truthy(v))
                .or_else(|| u.get("completion_tokens"))
                .cloned(),
        ),
        ("cached_tokens", cached.cloned()),
        (
            "reasoning_tokens",
            u.get("output_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .cloned(),
        ),
        ("prompt_tokens_details", details),
    ]);
    or_zero(&mut raw);
    raw
}

/// OpenAI / DeepSeek: `cached_tokens` from the details object, falling back to
/// `prompt_cache_hit_tokens`.
fn openai_usage(u: &Value) -> Value {
    let cached = coalesce(
        u.get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens")),
        u.get("prompt_cache_hit_tokens"),
    );
    let mut raw = raw_usage(vec![
        ("prompt_tokens", field(u, "prompt_tokens")),
        ("completion_tokens", field(u, "completion_tokens")),
        ("cached_tokens", cached.cloned()),
        (
            "reasoning_tokens",
            u.get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .cloned(),
        ),
        ("prompt_tokens_details", field(u, "prompt_tokens_details")),
        (
            "completion_tokens_details",
            field(u, "completion_tokens_details"),
        ),
    ]);
    or_zero(&mut raw);
    raw
}

/// Gemini `usageMetadata`.
fn gemini_usage(meta: &Value) -> Value {
    let mut raw = raw_usage(vec![
        ("prompt_tokens", field(meta, "promptTokenCount")),
        ("completion_tokens", field(meta, "candidatesTokenCount")),
        ("total_tokens", field(meta, "totalTokenCount")),
        ("cached_tokens", field(meta, "cachedContentTokenCount")),
        ("reasoning_tokens", field(meta, "thoughtsTokenCount")),
    ]);
    or_zero(&mut raw);
    raw
}

/// Ollama NDJSON: `total_tokens` is computed, not read.
fn ollama_usage(chunk: &Value) -> Value {
    let mut raw = raw_usage(vec![
        ("prompt_tokens", field(chunk, "prompt_eval_count")),
        ("completion_tokens", field(chunk, "eval_count")),
        (
            "total_tokens",
            Some(number_value(
                num_or_zero(chunk.get("prompt_eval_count")) + num_or_zero(chunk.get("eval_count")),
            )),
        ),
        // `chunk.prompt_eval_cached_count || 0` — always present.
        (
            "cached_tokens",
            Some(
                field(chunk, "prompt_eval_cached_count")
                    .filter(is_truthy)
                    .unwrap_or_else(|| Value::Number(0.into())),
            ),
        ),
    ]);
    or_zero(&mut raw);
    raw
}

/// `mergeUsage(prev, next)` — field-wise max for finite numbers, "latest wins"
/// for nested objects.
///
/// The one exception: when `next` carries cache fields and `prev` does not,
/// `next.prompt_tokens` replaces the accumulated value instead of max-ing it,
/// so a pre-cache total does not survive.
pub fn merge_usage(prev: Option<&Value>, next: Option<&Value>) -> Option<Value> {
    let prev = prev.filter(|v| is_truthy(v));
    let next = next.filter(|v| is_truthy(v));
    let (Some(prev), Some(next)) = (prev, next) else {
        return prev.or(next).cloned();
    };

    let Value::Object(prev_obj) = prev else {
        // `{...prev}` on a non-object spreads its index/characters/keys; every
        // caller passes a normalizeUsage() result or null.
        return Some(next.clone());
    };
    let Value::Object(next_obj) = next else {
        return Some(prev.clone());
    };

    let has_cache = |o: &Map<String, Value>| {
        o.get("cache_read_input_tokens")
            .is_some_and(|v| !v.is_null())
            || o.get("cache_creation_input_tokens")
                .is_some_and(|v| !v.is_null())
    };
    let prefer_next_input = has_cache(next_obj)
        && !has_cache(prev_obj)
        && next_obj.get("prompt_tokens").is_some_and(|v| !v.is_null());

    let mut merged = prev_obj.clone();
    for (key, value) in next_obj {
        match value {
            Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => {
                if key == "prompt_tokens" && prefer_next_input {
                    merged.insert(key.clone(), value.clone());
                } else {
                    let current = merged.get(key).and_then(Value::as_f64).unwrap_or(0.0);
                    let v = n.as_f64().unwrap_or(0.0);
                    merged.insert(key.clone(), number_value(current.max(v)));
                }
            }
            v if is_object_like(v) && is_truthy(v) => {
                merged.insert(key.clone(), v.clone());
            }
            _ => {}
        }
    }
    Some(Value::Object(merged))
}

/// `estimateInputTokens(body)` — `Math.ceil(JSON.stringify(body).length / 4)`,
/// with the JS **UTF-16** length.
///
/// `0` for a non-object. The source's `JSON.stringify` throws only on a cyclic
/// body, which a parsed request body cannot contain.
pub fn estimate_input_tokens(body: &Value) -> f64 {
    // `!body || typeof body !== "object"` — an array is an object and is
    // stringified as one (`[]` → 2 chars).
    if !is_truthy(body) || !is_object_like(body) {
        return 0.0;
    }
    let text = js_json_stringify(body);
    let len = text.encode_utf16().count();
    (len as f64 / 4.0).ceil()
}

/// `estimateOutputTokens(contentLength)` — `max(1, floor(n / 4))`, or `0` for a
/// falsy/negative length.
pub fn estimate_output_tokens(content_length: f64) -> f64 {
    // `!contentLength || contentLength <= 0` — keeps NaN falsy.
    if !content_length.is_finite() || content_length <= 0.0 {
        return 0.0;
    }
    1.0_f64.max((content_length / 4.0).floor())
}

/// `formatUsage(inputTokens, outputTokens, targetFormat)` — the estimated
/// usage shape with [`BUFFER_TOKENS`] already added.
pub fn format_usage(input_tokens: f64, output_tokens: f64, target_format: &str) -> Value {
    let mut usage = Map::new();
    if target_format == formats_core::CLAUDE {
        usage.insert("input_tokens".into(), number_value(input_tokens));
        usage.insert("output_tokens".into(), number_value(output_tokens));
    } else {
        usage.insert("prompt_tokens".into(), number_value(input_tokens));
        usage.insert("completion_tokens".into(), number_value(output_tokens));
        usage.insert(
            "total_tokens".into(),
            number_value(input_tokens + output_tokens),
        );
    }
    usage.insert("estimated".into(), Value::Bool(true));
    add_buffer_to_usage(&Value::Object(usage))
}

/// `estimateUsage(body, contentLength, targetFormat = FORMATS.OPENAI)`.
pub fn estimate_usage(body: &Value, content_length: f64, target_format: &str) -> Value {
    format_usage(
        estimate_input_tokens(body),
        estimate_output_tokens(content_length),
        target_format,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn buffer_arithmetic_follows_js_plus() {
        assert_eq!(
            add_buffer_to_usage(&json!({"prompt_tokens": 10, "completion_tokens": 5})),
            json!({"prompt_tokens": 2010, "completion_tokens": 5, "total_tokens": 2015})
        );
        // A string operand concatenates, exactly like `"5" + 2000` in JS.
        assert_eq!(
            add_buffer_to_usage(&json!({"prompt_tokens": "5"}))["prompt_tokens"],
            json!("52000")
        );
        // `null` is skipped (`!== undefined` passes but `+=` NaN would show; the
        // source guards on `!== undefined`, so null DOES add: 0 + 2000).
        assert_eq!(
            add_buffer_to_usage(&json!({"input_tokens": null}))["input_tokens"],
            json!(2000)
        );
        // Not an object → identity.
        assert_eq!(add_buffer_to_usage(&json!(null)), json!(null));
    }

    #[test]
    fn normalize_and_canonicalize() {
        assert_eq!(normalize_usage(&json!([])), None);
        assert_eq!(normalize_usage(&json!({})), None);
        assert_eq!(
            normalize_usage(&json!({"prompt_tokens": "12", "completion_tokens": "x"})),
            Some(json!({"prompt_tokens": 12}))
        );

        // Claude: cache folds into prompt.
        assert_eq!(
            canonicalize_usage(&json!({
                "prompt_tokens": 10,
                "completion_tokens": 4,
                "cache_read_input_tokens": 3,
                "cache_creation_input_tokens": 2,
            })),
            Some(json!({
                "prompt_tokens": 15,
                "completion_tokens": 4,
                "total_tokens": 19,
                "cached_tokens": 3,
                "cache_creation_input_tokens": 2,
            }))
        );
        // Already canonical → passthrough (idempotent).
        assert_eq!(
            canonicalize_usage(&json!({
                "prompt_tokens": 15, "completion_tokens": 4, "cached_tokens": 3,
                "cache_creation_input_tokens": 2, "cache_read_input_tokens": 3,
            }))
            .unwrap()["prompt_tokens"],
            json!(15)
        );
    }

    #[test]
    fn extract_reads_each_provider_shape() {
        assert_eq!(
            extract_usage(&json!({
                "type": "message_start",
                "message": {"usage": {"input_tokens": 7, "output_tokens": 1}},
            })),
            Some(json!({"prompt_tokens": 7, "completion_tokens": 1}))
        );
        assert_eq!(
            extract_usage(&json!({
                "usage": {"prompt_tokens": 9, "completion_tokens": 2,
                          "prompt_tokens_details": {"cached_tokens": 4}},
            })),
            Some(json!({
                "prompt_tokens": 9,
                "completion_tokens": 2,
                "cached_tokens": 4,
                "prompt_tokens_details": {"cached_tokens": 4},
            }))
        );
        assert_eq!(
            extract_usage(&json!({
                "done": true, "prompt_eval_count": 10, "eval_count": 5,
            })),
            Some(
                json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "cached_tokens": 0})
            )
        );
        assert_eq!(extract_usage(&json!({"type": "ping"})), None);
    }

    #[test]
    fn merge_prefers_delta_input_when_cache_appears() {
        let prev = json!({"prompt_tokens": 100, "completion_tokens": 1});
        let next = json!({"prompt_tokens": 40, "cache_read_input_tokens": 60});
        assert_eq!(
            merge_usage(Some(&prev), Some(&next)),
            Some(
                json!({"prompt_tokens": 40, "completion_tokens": 1, "cache_read_input_tokens": 60})
            )
        );
        // Without the cache asymmetry, numbers max-merge.
        assert_eq!(
            merge_usage(
                Some(&json!({"prompt_tokens": 5})),
                Some(&json!({"prompt_tokens": 9}))
            ),
            Some(json!({"prompt_tokens": 9}))
        );
        assert_eq!(
            merge_usage(None, Some(&json!({"a": 1}))),
            Some(json!({"a": 1}))
        );
    }

    #[test]
    fn estimates_use_js_string_length() {
        assert_eq!(estimate_input_tokens(&json!(null)), 0.0);
        // `JSON.stringify({s:"😀"})` is 10 UTF-16 units → ceil(10/4) = 3
        // (`node -e 'u.estimateInputTokens({s:"😀"})'` prints 3).
        assert_eq!(estimate_input_tokens(&json!({"s": "😀"})), 3.0);
        assert_eq!(estimate_output_tokens(0.0), 0.0);
        assert_eq!(estimate_output_tokens(100.0), 25.0);
        assert_eq!(
            format_usage(10.0, 5.0, formats_core::OPENAI),
            json!({"prompt_tokens": 2010, "completion_tokens": 5, "total_tokens": 2015, "estimated": true})
        );
    }
}
