//! Port of the **extraction half** of `open-sse/translator/concerns/thinkingUnified.js`:
//! `stripThinkingSuffix`, `parseSuffix`, `extractThinking`, `captureThinking`.
//!
//! `applyThinking` and its ten private helpers are **not** here. They need
//! `providers/capabilities.js`, `providers/thinkingLevels.js` and the provider
//! registry, all of which the plan puts in Phase 4 (ADR-009); porting them now
//! would mean porting that trio first. The split follows
//! `MIGRATION_PLAN.md` §8's "leaf first" rule, not LOC (ADR-031).
//!
//! # Non-string models stay non-string
//!
//! `stripThinkingSuffix(5)` returns `5` and `parseSuffix(null)` returns
//! `{cleanModel: null, override: null}` — both measured. So `clean_model` is a
//! `Value`, not a `String`, and a non-`Value::String` input short-circuits before
//! any regex work.
//!
//! # The suffix regex is left-greedy and trims only its result
//!
//! `/^(.*)\(([^()]+)\)\s*$/` — `.*` is greedy, so `"a(b)(c)"` yields
//! `cleanModel: "a(b)"`; `[^()]+` requires a non-empty body, so `"x()"` does not
//! match; and `.trim()` applies to `m[1]` and `m[2]`, never to the input.
//!
//! # Priorities inside `extractThinking`
//!
//! Order is the contract: `output_config.effort` → `reasoning_effort ??
//! reasoning.effort` → `thinking` → Gemini `thinkingConfig` (top level, then
//! `generationConfig`, then `request.generationConfig`) → Qwen `enable_thinking`.
//! The `??` in the second step is deliberate: `reasoning_effort: ""` is *not*
//! nullish, so it wins over `reasoning.effort` and then fails the
//! `typeof effort === "string" && effort` guard, leaving the whole call to return
//! `null`. Measured.
//!
//! # Recorded deviation: prototype names (ADR-030)
//!
//! `LEVEL_TO_BUDGET[raw] !== undefined` walks the prototype chain, so
//! `parseSuffix("m(constructor)")` yields `{mode: "level", level: "constructor"}`
//! in JS. Rust returns `override: None`. `toString`/`valueOf` are inherited but
//! resolve to `undefined`, so they already agree. The crosscheck asserts the
//! difference instead of masking it.

use serde_json::{Map, Number, Value};

use super::thinking::LEVEL_TO_BUDGET;

/// `{ cleanModel, override }` as `parseSuffix` returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSuffix {
    /// `cleanModel`: the model id with any `(suffix)` removed. A non-string
    /// input is passed through untouched.
    pub clean_model: Value,
    /// `override`: `None` is JS `null`.
    pub override_: Option<ThinkingOverride>,
}

/// One of the four `override` shapes.
#[derive(Debug, Clone, PartialEq)]
pub enum ThinkingOverride {
    None,
    Auto,
    /// `level` is kept verbatim, including `"ultra"`.
    Level(String),
    Budget(f64),
}

/// `{ mode, budget?, level?, display? }` — the unified thinking config.
///
/// Field order matches the JSON the JS produces: `mode`, then `budget` or
/// `level`, then `display`.
#[derive(Debug, Clone, PartialEq)]
pub struct ThinkingConfig {
    pub mode: ThinkingMode,
    pub budget: Option<f64>,
    pub level: Option<String>,
    pub display: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingMode {
    None,
    Auto,
    Budget,
    Level,
}

impl ThinkingMode {
    fn as_str(self) -> &'static str {
        match self {
            ThinkingMode::None => "none",
            ThinkingMode::Auto => "auto",
            ThinkingMode::Budget => "budget",
            ThinkingMode::Level => "level",
        }
    }
}

impl ThinkingConfig {
    fn none() -> Self {
        ThinkingConfig {
            mode: ThinkingMode::None,
            budget: None,
            level: None,
            display: None,
        }
    }

    fn auto() -> Self {
        ThinkingConfig {
            mode: ThinkingMode::Auto,
            budget: None,
            level: None,
            display: None,
        }
    }

    fn level(level: String) -> Self {
        ThinkingConfig {
            mode: ThinkingMode::Level,
            budget: None,
            level: Some(level),
            display: None,
        }
    }

    fn budget(budget: f64) -> Self {
        ThinkingConfig {
            mode: ThinkingMode::Budget,
            budget: Some(budget),
            level: None,
            display: None,
        }
    }

    /// `{...cfg, display}` — key order `mode`, `budget`/`level`, `display`.
    ///
    /// A budget that is a whole number is emitted as a JSON integer, because
    /// `JSON.stringify(8192)` is `8192` while `Number::from_f64(8192.0)`
    /// serialises as `8192.0`. Anything else (0.5, 1e21, negatives) goes through
    /// `from_f64`, which matches JS for those.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("mode".into(), Value::String(self.mode.as_str().into()));
        if let Some(b) = self.budget {
            m.insert("budget".into(), Value::Number(js_f64_to_number(b)));
        }
        if let Some(l) = &self.level {
            m.insert("level".into(), Value::String(l.clone()));
        }
        if let Some(d) = &self.display {
            m.insert("display".into(), Value::String(d.clone()));
        }
        Value::Object(m)
    }
}

/// `JSON.parse(JSON.stringify(n))`-shaped number: an integral value inside the
/// safe integer range becomes a JSON integer, everything else stays a float.
fn js_f64_to_number(x: f64) -> Number {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 {
        if let Some(i) = Number::from_i128(x as i128) {
            return i;
        }
    }
    Number::from_f64(x).unwrap_or_else(|| Number::from(0))
}

/// `stripThinkingSuffix(model)`.
///
/// A non-string is returned unchanged (`&Value` in, `&Value` out).
pub fn strip_thinking_suffix(model: &Value) -> Value {
    match split_suffix(model) {
        Some((clean, _)) => Value::String(clean),
        None => model.clone(),
    }
}

/// `parseSuffix(model)`.
pub fn parse_suffix(model: &Value) -> ParsedSuffix {
    let Some((clean, raw)) = split_suffix(model) else {
        return ParsedSuffix {
            clean_model: model.clone(),
            override_: None,
        };
    };
    let raw = raw.trim().to_lowercase();
    let override_ = if raw == "none" || raw == "off" {
        Some(ThinkingOverride::None)
    } else if raw == "auto" {
        Some(ThinkingOverride::Auto)
    } else if raw == "ultra" {
        Some(ThinkingOverride::Level(raw))
    } else if is_all_digits(&raw) {
        // `/^\d+$/` then `Number(raw)`. Not `parseFloat`: `1e3` is not all
        // digits, so it never reaches this branch.
        Some(ThinkingOverride::Budget(number_from_digits(&raw)))
    } else if LEVEL_TO_BUDGET.iter().any(|(k, _)| *k == raw.as_str()) {
        // Own keys only. `constructor`/`__proto__` are the recorded deviation.
        Some(ThinkingOverride::Level(raw))
    } else {
        None
    };
    ParsedSuffix {
        clean_model: Value::String(clean),
        override_,
    }
}

/// `extractThinking(body)` — `None` is JS `null`.
pub fn extract_thinking(body: &Value) -> Option<ThinkingConfig> {
    let body = body.as_object()?;

    // Claude output_config.effort (explicit) — priority over adaptive thinking.
    if let Some(oc) = get_path(body, &["output_config", "effort"]) {
        if let Some(s) = oc.as_str() {
            if !s.is_empty() {
                let e = s.to_lowercase();
                if e == "none" || e == "off" {
                    return Some(ThinkingConfig::none());
                }
                if e == "auto" {
                    return Some(ThinkingConfig::auto());
                }
                return Some(ThinkingConfig::level(e));
            }
        }
    }

    // OpenAI chat / Responses shape: `reasoning_effort ?? reasoning?.effort`.
    // `??` only falls through on null/undefined, so `""` wins over
    // `reasoning.effort` and then fails the guard below.
    let effort = match body.get("reasoning_effort") {
        Some(v) if !v.is_null() => Some(v),
        _ => match body.get("reasoning") {
            Some(Value::Object(r)) => r.get("effort"),
            _ => None,
        },
    };
    if let Some(Value::String(s)) = effort {
        if !s.is_empty() {
            let e = s.to_lowercase();
            if e == "none" || e == "off" {
                return Some(ThinkingConfig::none());
            }
            if e == "auto" {
                return Some(ThinkingConfig::auto());
            }
            return Some(ThinkingConfig::level(e));
        }
    }

    // Claude shape.
    if let Some(Value::Object(t)) = body.get("thinking") {
        match t.get("type").and_then(Value::as_str) {
            Some("disabled") => return Some(ThinkingConfig::none()),
            Some("adaptive") | Some("enabled") => {
                // Absent key is `Number(undefined)` = NaN -> falls to auto.
                // An explicit `null` is `Number(null)` = 0 -> also auto (< 0 false,
                // > 0 false). Both land on auto either way, but the NaN path must
                // not be turned into 0.
                let budget = number_or_nan(t.get("budget_tokens"));
                if budget.is_finite() && budget > 0.0 {
                    return Some(ThinkingConfig::budget(budget));
                }
                return Some(ThinkingConfig::auto());
            }
            _ => {}
        }
    }

    // Gemini shape: top-level, then generationConfig, then request.generationConfig.
    let tc = gemini_thinking_config(body)
        .or_else(|| {
            body.get("generationConfig")
                .and_then(|g| g.get("thinkingConfig"))
        })
        .or_else(|| {
            body.get("request")
                .and_then(|r| r.get("generationConfig"))
                .and_then(|g| g.get("thinkingConfig"))
        });
    if let Some(Value::Object(tc)) = tc {
        if let Some(Value::String(level)) = tc.get("thinkingLevel") {
            return Some(ThinkingConfig::level(level.to_lowercase()));
        }
        // `Number(tc.thinkingBudget)` with the key **absent** is `Number(undefined)`
        // = NaN, which is not finite and falls through. Substituting `Value::Null`
        // would give 0 and wrongly report `mode: "none"`.
        let tb = match tc.get("thinkingBudget") {
            Some(v) => super::thinking::js_to_number(v),
            None => f64::NAN,
        };
        if tb.is_finite() {
            if tb == 0.0 {
                return Some(ThinkingConfig::none());
            }
            if tb < 0.0 {
                return Some(ThinkingConfig::auto());
            }
            return Some(ThinkingConfig::budget(tb));
        }
    }

    // Qwen shape.
    match body.get("enable_thinking") {
        Some(Value::Bool(false)) => return Some(ThinkingConfig::none()),
        Some(Value::Bool(true)) => {
            let tb = number_or_nan(body.get("thinking_budget"));
            if tb.is_finite() && tb > 0.0 {
                return Some(ThinkingConfig::budget(tb));
            }
            return Some(ThinkingConfig::auto());
        }
        _ => {}
    }

    None
}

/// `captureThinking(body)` — `extractThinking` plus the OpenAI client's request
/// for thinking *text*.
///
/// A `"none"` config is returned without a `display` key: the source's
/// `if (!cfg || cfg.mode === "none") return cfg;` runs before the display probe.
pub fn capture_thinking(body: &Value) -> Option<ThinkingConfig> {
    let cfg = extract_thinking(body)?;
    if cfg.mode == ThinkingMode::None {
        return Some(cfg);
    }
    match openai_thinking_display(body) {
        Some(display) => Some(ThinkingConfig {
            display: Some(display),
            ..cfg
        }),
        None => Some(cfg),
    }
}

/// `openAIThinkingDisplay(body)`.
fn openai_thinking_display(body: &Value) -> Option<String> {
    let body = body.as_object()?;
    if let Some(Value::Object(r)) = body.get("reasoning") {
        // `typeof summary === "string" && summary && summary !== "none"`
        return match r.get("summary") {
            Some(Value::String(s)) if !s.is_empty() && s != "none" => {
                Some("summarized".to_string())
            }
            _ => None,
        };
    }
    // Chat Completions: a client setting `reasoning_effort` wants the text.
    if body.get("reasoning_effort").is_some_and(|v| v.is_string()) {
        return Some("summarized".to_string());
    }
    None
}

/// `body.thinkingConfig`, as the first Gemini probe.
fn gemini_thinking_config(body: &Map<String, Value>) -> Option<&Value> {
    body.get("thinkingConfig")
}

/// `Number(value)`, with a missing key treated as `undefined` (NaN) rather than
/// as JSON `null` (which is 0).
fn number_or_nan(v: Option<&Value>) -> f64 {
    match v {
        Some(v) => super::thinking::js_to_number(v),
        None => f64::NAN,
    }
}

fn get_path<'a>(body: &'a Map<String, Value>, path: &[&str]) -> Option<&'a Value> {
    let mut cur: &Value = &Value::Null;
    for (i, key) in path.iter().enumerate() {
        let next = if i == 0 {
            body.get(*key)
        } else {
            cur.get(*key)
        }?;
        cur = next;
    }
    Some(cur)
}

/// `model.match(/^(.*)\(([^()]+)\)\s*$/)`, reduced to what the two callers read:
/// the trimmed `m[1]` and the trimmed `m[2]`.
///
/// Greedy-left `.*`, so the **last** `(...)` wins: `"a(b)(c)"` → `("a(b)", "c")`.
/// `[^()]+` cannot be empty, so `"x()"` is no match. `\s*` may only trail.
fn split_suffix(model: &Value) -> Option<(String, String)> {
    let s = model.as_str()?;
    // `.*` may stretch, but the closing `)` must be the last non-space char.
    let trimmed_end = s.trim_end_matches(js_whitespace);
    let close = trimmed_end.len();
    if trimmed_end.as_bytes().last() != Some(&b')') {
        return None;
    }
    let open_rel = trimmed_end[..close - 1].rfind('(')?;
    let inner = &trimmed_end[open_rel + 1..close - 1];
    if inner.is_empty() || inner.contains(['(', ')']) {
        return None;
    }
    // Greedy `.*` also consumes as much as possible *before* the `(` — with the
    // `[^()]+` constraint this is the LAST '(' followed by a ')'.
    Some((
        trimmed_end[..open_rel]
            .trim()
            .trim_matches(js_whitespace)
            .to_string(),
        inner.to_string(),
    ))
}

fn is_all_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn number_from_digits(s: &str) -> f64 {
    s.parse::<f64>().unwrap_or(f64::NAN)
}

/// `String.prototype.trim`'s whitespace set (ECMAScript `WhiteSpace` +
/// `LineTerminator`).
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

#[cfg(test)]
#[allow(clippy::useless_vec)]
mod tests {
    use super::*;
    use serde_json::json;

    // Expected values measured from the live module.

    #[test]
    fn strip_non_string_passes_through() {
        assert_eq!(strip_thinking_suffix(&json!(null)), json!(null));
        assert_eq!(strip_thinking_suffix(&json!(5)), json!(5));
        assert_eq!(strip_thinking_suffix(&json!("claude")), json!("claude"));
        assert_eq!(strip_thinking_suffix(&json!("")), json!(""));
    }

    #[test]
    fn strip_matches_greedy_left_and_requires_body() {
        assert_eq!(
            strip_thinking_suffix(&json!("claude(high)")),
            json!("claude")
        );
        assert_eq!(
            strip_thinking_suffix(&json!("claude(high)  ")),
            json!("claude")
        );
        assert_eq!(
            strip_thinking_suffix(&json!(" claude(high) ")),
            json!("claude")
        );
        assert_eq!(strip_thinking_suffix(&json!("a(b)(c)")), json!("a(b)"));
        assert_eq!(strip_thinking_suffix(&json!("x()")), json!("x()"));
        assert_eq!(strip_thinking_suffix(&json!("x(a)b")), json!("x(a)b"));
        assert_eq!(strip_thinking_suffix(&json!("(high)")), json!(""));
    }

    #[test]
    fn parse_suffix_shapes() {
        assert_eq!(
            parse_suffix(&json!("m(high)")),
            ParsedSuffix {
                clean_model: json!("m"),
                override_: Some(ThinkingOverride::Level("high".into())),
            }
        );
        assert_eq!(
            parse_suffix(&json!("m(HIGH)")).override_,
            Some(ThinkingOverride::Level("high".into()))
        );
        assert_eq!(
            parse_suffix(&json!("m( none )")).override_,
            Some(ThinkingOverride::None)
        );
        assert_eq!(
            parse_suffix(&json!("m(off)")).override_,
            Some(ThinkingOverride::None)
        );
        assert_eq!(
            parse_suffix(&json!("m(auto)")).override_,
            Some(ThinkingOverride::Auto)
        );
        assert_eq!(
            parse_suffix(&json!("m(ultra)")).override_,
            Some(ThinkingOverride::Level("ultra".into()))
        );
        assert_eq!(
            parse_suffix(&json!("m(8192)")).override_,
            Some(ThinkingOverride::Budget(8192.0))
        );
        assert_eq!(
            parse_suffix(&json!("m(007)")).override_,
            Some(ThinkingOverride::Budget(7.0))
        );
        // Not all digits, so no override.
        assert_eq!(parse_suffix(&json!("m(1e3)")).override_, None);
        assert_eq!(parse_suffix(&json!("m(bogus)")).override_, None);
        assert_eq!(parse_suffix(&json!("m()")).override_, None);
        assert_eq!(parse_suffix(&json!("m")).override_, None);
        assert_eq!(parse_suffix(&json!("a(b)(c)")).clean_model, json!("a(b)"));
    }

    #[test]
    fn parse_suffix_non_string_and_prototype_deviation() {
        assert_eq!(
            parse_suffix(&json!(null)),
            ParsedSuffix {
                clean_model: json!(null),
                override_: None,
            }
        );
        // JS: {mode:"level", level:"constructor"} / "__proto__". Rust: none.
        for name in ["constructor", "__proto__"] {
            assert_eq!(
                parse_suffix(&json!(format!("m({name})"))).override_,
                None,
                "{name}"
            );
        }
        // These resolve to `undefined` in JS, so both agree.
        for name in ["toString", "valueOf"] {
            assert_eq!(
                parse_suffix(&json!(format!("m({name})"))).override_,
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn extract_priority_order() {
        assert_eq!(
            extract_thinking(
                &json!({"output_config": {"effort": "high"}, "reasoning_effort": "low"})
            ),
            Some(ThinkingConfig::level("high".into()))
        );
        // Empty string is falsy at the guard, so it falls through to the next source.
        assert_eq!(
            extract_thinking(&json!({"output_config": {"effort": ""}, "reasoning_effort": "low"})),
            Some(ThinkingConfig::level("low".into()))
        );
        // `??` keeps "" and then fails the guard: the whole call returns null.
        assert_eq!(
            extract_thinking(&json!({"reasoning_effort": "", "reasoning": {"effort": "low"}})),
            None
        );
        assert_eq!(
            extract_thinking(&json!({"reasoning_effort": null, "reasoning": {"effort": "low"}})),
            Some(ThinkingConfig::level("low".into()))
        );
    }

    #[test]
    fn extract_claude_shape() {
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "disabled"}})),
            Some(ThinkingConfig::none())
        );
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "enabled", "budget_tokens": 5000}})),
            Some(ThinkingConfig::budget(5000.0))
        );
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "enabled", "budget_tokens": "5000"}})),
            Some(ThinkingConfig::budget(5000.0))
        );
        // 0 and negatives are not `> 0`, so they land on auto.
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "enabled", "budget_tokens": 0}})),
            Some(ThinkingConfig::auto())
        );
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "enabled", "budget_tokens": -5}})),
            Some(ThinkingConfig::auto())
        );
        assert_eq!(
            extract_thinking(&json!({"thinking": {"type": "ENABLED", "budget_tokens": 5000}})),
            None
        );
        assert_eq!(extract_thinking(&json!({"thinking": null})), None);
    }

    #[test]
    fn extract_gemini_shape() {
        assert_eq!(
            extract_thinking(&json!({"thinkingConfig": {"thinkingLevel": "HIGH"}})),
            Some(ThinkingConfig::level("high".into()))
        );
        assert_eq!(
            extract_thinking(&json!({"thinkingConfig": {"thinkingBudget": 0}})),
            Some(ThinkingConfig::none())
        );
        assert_eq!(
            extract_thinking(&json!({"thinkingConfig": {"thinkingBudget": -1}})),
            Some(ThinkingConfig::auto())
        );
        assert_eq!(
            extract_thinking(&json!({"thinkingConfig": {"thinkingBudget": "4096"}})),
            Some(ThinkingConfig::budget(4096.0))
        );
        assert_eq!(
            extract_thinking(&json!({"thinkingConfig": {"thinkingBudget": "abc"}})),
            None
        );
        // thinkingLevel wins over thinkingBudget when both are present.
        assert_eq!(
            extract_thinking(
                &json!({"thinkingConfig": {"thinkingLevel": "HIGH", "thinkingBudget": 4096}})
            ),
            Some(ThinkingConfig::level("high".into()))
        );
        assert_eq!(
            extract_thinking(
                &json!({"generationConfig": {"thinkingConfig": {"thinkingBudget": 2048}}})
            ),
            Some(ThinkingConfig::budget(2048.0))
        );
        assert_eq!(
            extract_thinking(
                &json!({"request": {"generationConfig": {"thinkingConfig": {"thinkingBudget": 2048}}}})
            ),
            Some(ThinkingConfig::budget(2048.0))
        );
    }

    #[test]
    fn extract_qwen_and_non_object() {
        assert_eq!(
            extract_thinking(&json!({"enable_thinking": false})),
            Some(ThinkingConfig::none())
        );
        assert_eq!(
            extract_thinking(&json!({"enable_thinking": true})),
            Some(ThinkingConfig::auto())
        );
        assert_eq!(
            extract_thinking(&json!({"enable_thinking": true, "thinking_budget": 3000})),
            Some(ThinkingConfig::budget(3000.0))
        );
        // `=== false` / `=== true`, not truthiness.
        assert_eq!(extract_thinking(&json!({"enable_thinking": 0})), None);
        assert_eq!(extract_thinking(&json!({"enable_thinking": 1})), None);
        for v in [json!(null), json!("x"), json!([]), json!({})] {
            assert_eq!(extract_thinking(&v), None, "{v}");
        }
    }

    #[test]
    fn capture_display_and_key_order() {
        let level = capture_thinking(
            &json!({"output_config": {"effort": "high"}, "reasoning_effort": "high"}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&level.to_json()).unwrap(),
            r#"{"mode":"level","level":"high","display":"summarized"}"#
        );

        let budget = capture_thinking(
            &json!({"thinking": {"type": "enabled", "budget_tokens": 5000}, "reasoning": {"summary": "auto"}}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&budget.to_json()).unwrap(),
            r#"{"mode":"budget","budget":5000,"display":"summarized"}"#
        );

        let auto = capture_thinking(
            &json!({"output_config": {"effort": "auto"}, "reasoning_effort": "high"}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&auto.to_json()).unwrap(),
            r#"{"mode":"auto","display":"summarized"}"#
        );

        // mode "none" returns before the display probe: no key at all.
        let none = capture_thinking(
            &json!({"output_config": {"effort": "none"}, "reasoning_effort": "high"}),
        )
        .unwrap();
        assert_eq!(none.display, None);
        assert_eq!(
            serde_json::to_string(&none.to_json()).unwrap(),
            r#"{"mode":"none"}"#
        );
    }

    #[test]
    fn capture_display_edge_values() {
        for (summary, want) in [
            (json!("auto"), Some("summarized")),
            (json!("none"), None),
            (json!(""), None),
            (json!(5), None),
        ] {
            let body = json!({"reasoning": {"effort": "high", "summary": summary}});
            assert_eq!(
                capture_thinking(&body).unwrap().display.as_deref(),
                want,
                "{summary}"
            );
        }
        // A `reasoning` array is not the Responses shape; falls through to the
        // `reasoning_effort` probe, which is absent here.
        assert_eq!(
            capture_thinking(&json!({"reasoning": [{"summary": "auto"}]})),
            None
        );
    }

    #[test]
    fn budget_serialises_as_json_integer_when_whole() {
        assert_eq!(
            ThinkingConfig::budget(8192.0).to_json()["budget"],
            json!(8192)
        );
        assert_eq!(ThinkingConfig::budget(0.5).to_json()["budget"], json!(0.5));
    }
}
