//! Port of `open-sse/translator/formats/maxTokens.js` (ADR-053).
//!
//! One function, four sequential adjustments. Order is the contract: the
//! tool floor is applied **before** the thinking budget, and the ceiling is
//! applied last, so a `budget_tokens` above the ceiling is clamped back down.

use config_core::defaults::{DEFAULT_MAX_TOKENS, DEFAULT_MIN_TOKENS};
use serde_json::Value;

/// `adjustMaxTokens(body, ceiling = DEFAULT_MAX_TOKENS)`.
///
/// Reads `body.max_tokens`, `body.tools` and `body.thinking.budget_tokens` with
/// JS truthiness throughout:
///
/// * `body.max_tokens || DEFAULT_MAX_TOKENS` — `0`, `""`, `null` and an absent
///   key all take the default;
/// * `body.tools && Array.isArray(...) && length > 0` — a tool floor only when
///   a non-empty array is present;
/// * `body.thinking?.budget_tokens &&` — a falsy budget skips the bump;
/// * the final `if (maxTokens > ceiling) maxTokens = ceiling` runs last, so it
///   can undo the budget bump.
pub fn adjust_max_tokens(body: &Value, ceiling: i64) -> Value {
    // `body.max_tokens || DEFAULT_MAX_TOKENS` keeps whatever truthy value it
    // finds — including a string — and JS only coerces at a comparison. With a
    // string that never compares (no tools, no budget, and `"5000" > 64000` is
    // false), the function returns the **string** unchanged. Measured:
    // `adjustMaxTokens({max_tokens:"5000"})` → `"5000"`.
    let mut max_tokens = body
        .get("max_tokens")
        .filter(|v| js_truthy(v))
        .cloned()
        .unwrap_or_else(|| Value::from(DEFAULT_MAX_TOKENS));

    // Auto-increase for tool calling, so truncation cannot cut arguments.
    let has_tools = body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| !tools.is_empty());
    if has_tools && numeric(&max_tokens) < DEFAULT_MIN_TOKENS as f64 {
        max_tokens = Value::from(DEFAULT_MIN_TOKENS);
    }

    // Claude requires `max_tokens` strictly greater than `budget_tokens`; the
    // source adds a fixed buffer rather than using the ceiling.
    let budget = body
        .get("thinking")
        .and_then(|t| t.get("budget_tokens"))
        .filter(|v| js_truthy(v))
        .and_then(js_number);
    if let Some(budget) = budget {
        if numeric(&max_tokens) <= budget {
            max_tokens = Value::from(js_int(budget + 1024.0));
        }
    }

    if numeric(&max_tokens) > ceiling as f64 {
        max_tokens = Value::from(ceiling);
    }
    max_tokens
}

/// `adjustMaxTokens(body)` with the module's default ceiling.
pub fn adjust_max_tokens_default(body: &Value) -> Value {
    adjust_max_tokens(body, DEFAULT_MAX_TOKENS)
}

/// JS numeric comparison operand: `Number(v)` for the values that can appear.
/// A non-numeric string becomes `NaN`, and every comparison against `NaN` is
/// `false` — which is what leaves a string `max_tokens` untouched.
fn numeric(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::Null => 0.0,
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

/// An integral `f64` as a JSON integer, so `3024.0` serialises as `3024` —
/// JS numbers have no such distinction and the crosscheck compares JSON.
fn js_int(x: f64) -> i64 {
    x as i64
}

/// `Number(value)` for a `budget_tokens` operand.
fn js_number(v: &Value) -> Option<f64> {
    let n = numeric(v);
    if n.is_nan() {
        None
    } else {
        Some(n)
    }
}

/// JS truthiness (`if (x)`). Local copy, per ADR-008.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values measured from the live module (ADR-008 rule 3):
    //   node -e 'adjustMaxTokens({...})' for each case.
    #[test]
    fn an_absent_max_tokens_uses_the_default() {
        assert_eq!(
            adjust_max_tokens_default(&json!({})),
            json!(DEFAULT_MAX_TOKENS)
        );
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": 0 })),
            json!(DEFAULT_MAX_TOKENS)
        );
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": null })),
            json!(DEFAULT_MAX_TOKENS)
        );
    }

    #[test]
    fn tools_raise_a_small_max_tokens_to_the_floor() {
        let body = json!({ "max_tokens": 100, "tools": [{ "type": "function" }] });
        assert_eq!(adjust_max_tokens_default(&body), json!(DEFAULT_MIN_TOKENS));
    }

    #[test]
    fn an_empty_tools_array_does_not_raise_it() {
        let body = json!({ "max_tokens": 100, "tools": [] });
        assert_eq!(adjust_max_tokens_default(&body), json!(100));
    }

    #[test]
    fn a_non_array_tools_field_is_ignored() {
        let body = json!({ "max_tokens": 100, "tools": "str" });
        assert_eq!(adjust_max_tokens_default(&body), json!(100));
    }

    #[test]
    fn the_thinking_budget_adds_a_fixed_buffer() {
        let body = json!({ "max_tokens": 1000, "thinking": { "budget_tokens": 2000 } });
        assert_eq!(adjust_max_tokens_default(&body), json!(3024));
    }

    #[test]
    fn an_equal_budget_still_bumps() {
        // Claude requires strictly greater, so `<=` (not `<`).
        let body = json!({ "max_tokens": 2000, "thinking": { "budget_tokens": 2000 } });
        assert_eq!(adjust_max_tokens_default(&body), json!(3024));
    }

    #[test]
    fn a_falsy_budget_is_skipped() {
        for budget in [json!(0), json!(null), json!("")] {
            let body = json!({ "max_tokens": 5000, "thinking": { "budget_tokens": budget } });
            assert_eq!(adjust_max_tokens_default(&body), json!(5000), "{budget}");
        }
    }

    #[test]
    fn the_ceiling_wins_last() {
        // The budget bump pushes past the ceiling, which then clamps it.
        let body = json!({ "max_tokens": 1000, "thinking": { "budget_tokens": 70000 } });
        assert_eq!(adjust_max_tokens_default(&body), json!(DEFAULT_MAX_TOKENS));
        // An explicit ceiling is honoured over the default.
        let body = json!({ "max_tokens": 999999 });
        assert_eq!(adjust_max_tokens(&body, 128000), json!(128000));
    }

    #[test]
    fn a_numeric_string_is_returned_as_a_string() {
        // `"5000"` is truthy and no comparison coerces it, so it comes back
        // unchanged — measured against the live module.
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": "5000" })),
            json!("5000")
        );
        // With tools, `"5000" < 32000` is a numeric compare, so it is replaced
        // by the floor (a number).
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": "5000", "tools": [{}] })),
            json!(DEFAULT_MIN_TOKENS)
        );
    }

    #[test]
    fn a_non_numeric_string_never_bumps() {
        // `Number("abc")` is NaN, and `NaN < 32000` is false, so even with tools
        // the value is returned untouched (measured against the module).
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": "abc", "tools": [{}] })),
            json!("abc")
        );
        assert_eq!(
            adjust_max_tokens_default(&json!({ "max_tokens": "abc" })),
            json!("abc")
        );
    }

    #[test]
    fn the_tool_floor_cannot_exceed_the_ceiling() {
        let body = json!({ "max_tokens": 100, "tools": [{}] });
        assert_eq!(adjust_max_tokens(&body, 1000), json!(1000));
    }
}
