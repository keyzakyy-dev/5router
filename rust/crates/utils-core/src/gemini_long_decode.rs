//! Port of the pure half of `open-sse/utils/geminiLongDecode.js` (ADR-061).
//!
//! Gemini caps one `generateContent` hop at 64K output tokens; when the caller
//! asked for more, the candidate ends with `finishReason: "CONTINUATION"` and a
//! continuation token, and the same request is re-sent with that token.
//!
//! | JS | Rust |
//! |---|---|
//! | `GEMINI_HOP_OUTPUT_TOKENS` / `GEMINI_LONG_DECODE_MAX_OUTPUT` | same constants |
//! | `supportsGeminiLongDecode(provider, model)` | [`supports_gemini_long_decode`] |
//! | `wantsGeminiLongDecode(provider, model, cfg)` | [`wants_gemini_long_decode`] |
//! | `addGeminiUsage(total, usage)` | [`add_gemini_usage`] |
//!
//! **Not ported:** `continueGeminiJson` / `continueGeminiStream` / `withGeminiLongDecode`.
//! They drive `fetch` + `Response` + `ReadableStream`, i.e. the transport the
//! migration plan defers to Fase 4. The hop loop's *policy* (`MAX_HOPS`, stopping
//! on a failed hop, rewriting `CONTINUATION` to `MAX_TOKENS`) is documented here
//! so the ported transport keeps it, but the loop itself has no testable pure
//! form: every step is a network call.

use config_core::capabilities::resolve_capabilities;
use serde_json::{Map, Value};

/// One hop's output ceiling.
pub const GEMINI_HOP_OUTPUT_TOKENS: f64 = 65_536.0;
/// The largest budget long decode serves (16 hops).
pub const GEMINI_LONG_DECODE_MAX_OUTPUT: f64 = 1_048_576.0;
/// `GEMINI_FINISH_CONTINUATION` — the `finishReason` that asks for another hop.
pub const GEMINI_FINISH_CONTINUATION: &str = "CONTINUATION";
/// The reason the source reports when the hop budget runs out.
pub const GEMINI_FINISH_MAX_TOKENS: &str = "MAX_TOKENS";
/// `1M / 64K = 16` hops; the cap only guards against a runaway upstream.
pub const MAX_HOPS: usize = 20;

/// `supportsGeminiLongDecode(provider, model)` — `capabilities.longDecode === true`.
///
/// The strict comparison matters: `longDecode` is absent for most models, and
/// the capability resolver keeps absent as `None` rather than `false`.
pub fn supports_gemini_long_decode(provider: Option<&str>, model: Option<&str>) -> bool {
    resolve_capabilities(provider, model, None).long_decode == Some(true)
}

/// `wantsGeminiLongDecode(provider, model, generationConfig)`.
///
/// `Number(generationConfig?.maxOutputTokens) > 65536` — the guard coerces,
/// so `"70000"` (a string) qualifies and `"abc"` (→ `NaN`) does not.
pub fn wants_gemini_long_decode(
    provider: Option<&str>,
    model: Option<&str>,
    generation_config: Option<&Value>,
) -> bool {
    let requested = generation_config
        .and_then(|cfg| cfg.get("maxOutputTokens"))
        .map(crate::session_manager::js_to_number)
        .unwrap_or(f64::NAN);
    requested > GEMINI_HOP_OUTPUT_TOKENS && supports_gemini_long_decode(provider, model)
}

/// `addGeminiUsage(total, usage)` — sums numeric fields across hops; a
/// non-numeric value replaces the running one.
///
/// A missing or non-object `usage` returns `total` **unchanged** (the source
/// returns the same reference, and callers reassign it).
///
/// The sum starts from `0` when the accumulator has no number there yet, so the
/// first hop's `null` field becomes a number when a later hop reports one.
pub fn add_gemini_usage(total: &Value, usage: Option<&Value>) -> Value {
    let Some(Value::Object(usage)) = usage else {
        return total.clone();
    };
    let mut out = match total {
        Value::Object(map) => map.clone(),
        // `{ ...total }` on a non-object spreads its keys; every caller passes
        // an object or `{}`.
        _ => Map::new(),
    };

    for (key, value) in usage {
        match value {
            Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => {
                let running = out.get(key).and_then(Value::as_f64).unwrap_or(0.0);
                let sum = running + n.as_f64().unwrap_or(0.0);
                out.insert(key.clone(), js_number_core_number(sum));
            }
            // `typeof value === "number"` includes NaN/Infinity; both are
            // unreachable through `JSON.parse`, and the source would write them.
            _ => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}

/// A finite `f64` as a JSON number, integral when it has no fraction.
fn js_number_core_number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::Number(serde_json::Number::from(n as i64))
    } else {
        serde_json::Number::from_f64(n)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn usage_sums_numbers_and_replaces_the_rest() {
        // `node -e 'addGeminiUsage({promptTokenCount: 5}, {promptTokenCount: 2, candidatesTokenCount: 3, model: "m"})'`
        assert_eq!(
            add_gemini_usage(
                &json!({"promptTokenCount": 5}),
                Some(&json!({"promptTokenCount": 2, "candidatesTokenCount": 3, "model": "m"}))
            ),
            json!({"promptTokenCount": 7, "candidatesTokenCount": 3, "model": "m"})
        );
        // A non-number in the accumulator restarts the sum from 0.
        assert_eq!(
            add_gemini_usage(
                &json!({"promptTokenCount": null}),
                Some(&json!({"promptTokenCount": 2}))
            ),
            json!({"promptTokenCount": 2})
        );
        // A non-number in the update replaces the accumulator.
        assert_eq!(
            add_gemini_usage(
                &json!({"promptTokenCount": 5}),
                Some(&json!({"promptTokenCount": "x"}))
            ),
            json!({"promptTokenCount": "x"})
        );
        // A missing / non-object usage leaves the total alone.
        assert_eq!(add_gemini_usage(&json!({"a": 1}), None), json!({"a": 1}));
        assert_eq!(
            add_gemini_usage(&json!({"a": 1}), Some(&json!(5))),
            json!({"a": 1})
        );
    }

    #[test]
    fn wants_long_decode_coerces_the_budget() {
        // `Number("70000") > 65536` is true; `Number("abc")` is NaN.
        assert!(crate::session_manager::js_to_number(&json!("70000")) > GEMINI_HOP_OUTPUT_TOKENS);
        // `NaN > n` is false — spelled without `!(...)`, which clippy rejects on
        // a partially ordered type.
        let nan_exceeds =
            crate::session_manager::js_to_number(&json!("abc")) > GEMINI_HOP_OUTPUT_TOKENS;
        assert!(!nan_exceeds, "NaN compares false");
        // A budget at or below one hop never qualifies, whatever the model.
        assert!(!wants_gemini_long_decode(
            None,
            Some("gemini-3-pro"),
            Some(&json!({"maxOutputTokens": 65536}))
        ));
        // No generation config → undefined → NaN → false.
        assert!(!wants_gemini_long_decode(None, Some("gemini-3-pro"), None));
    }

    #[test]
    fn long_decode_support_comes_from_the_capability_table() {
        // Absent means None, and `None == Some(true)` is false.
        assert!(!supports_gemini_long_decode(
            Some("openai"),
            Some("gpt-5.5")
        ));
        assert_eq!(GEMINI_FINISH_CONTINUATION, "CONTINUATION");
        assert_eq!(MAX_HOPS, 20);
        assert_eq!(
            GEMINI_LONG_DECODE_MAX_OUTPUT / GEMINI_HOP_OUTPUT_TOKENS,
            16.0
        );
    }
}
