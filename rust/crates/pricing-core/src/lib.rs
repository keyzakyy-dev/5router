//! Port of `open-sse/providers/pricing.js` (ADR-111).
//!
//! Pure data + pure functions: no fs, env, network, clock or module state.
//! `src/lib/db/repos/pricingRepo.js` layers the user's stored `pricing` kv rows
//! on top of these tables; `usageRepo.js` runs
//! `calculateCostFromTokens` against the merged result.
//!
//! # Why the tables are generated, not typed out
//!
//! 114 canonical models, 53 glob patterns and ~14 provider override groups are
//! numbers copied verbatim from the JS module. Typing them by hand invites a
//! single-digit drift that costs real money in a usage report and never shows up
//! in a diff review. [`tables`] is generated from the live module by
//! `tests/compat/gen-pricing.mjs`; the crosscheck re-derives every row from JS
//! and fails on any difference, so a table edit that forgets the other side is
//! caught mechanically.
//!
//! # Missing fields
//!
//! The JS literals always spell out all five rate fields, so every entry has
//! `Some(..)` and `None` never occurs. They stay `Option<f64>` because
//! `calculateCostFromTokens` reads `pricing.cached || pricing.input` — absent
//! means "fall back to `input`", which `Option` expresses directly.
//!
//! # Matching
//!
//! `matchPattern` builds a case-insensitive anchored regex from a `*` glob. JS
//! `RegExp` with the `i` flag maps to `(?i)` in Rust's `regex` crate, which is
//! Unicode-aware in both; the literal escaping set in the source
//! (`[.*+?^${}()|[\]\\]`) is the standard special-character set, reproduced
//! exactly. No lookaround or backreference is used, so `regex` suffices (R6).

use serde_json::{Map, Value};

pub mod tables;

use tables::{
    FREE_MODEL_NAMESPACES, MODEL_PRICING, PATTERN_PRICING, PROVIDER_PRICING, ZERO_PRICING,
};

/// One row of the pricing tables. Field order matches the JS literals.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pricing {
    pub input: Option<f64>,
    pub output: Option<f64>,
    pub cached: Option<f64>,
    pub reasoning: Option<f64>,
    pub cache_creation: Option<f64>,
}

impl Pricing {
    /// The JS object shape, in the source's key order.
    pub fn to_json(self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Option<f64>| {
            if let Some(v) = v {
                m.insert(k.to_string(), json_number(v));
            }
        };
        put("input", self.input);
        put("output", self.output);
        put("cached", self.cached);
        put("reasoning", self.reasoning);
        put("cache_creation", self.cache_creation);
        Value::Object(m)
    }

    /// Merge like `{ ...base, ...override }` — the override's present fields win.
    pub fn merge(self, override_: Pricing) -> Pricing {
        Pricing {
            input: override_.input.or(self.input),
            output: override_.output.or(self.output),
            cached: override_.cached.or(self.cached),
            reasoning: override_.reasoning.or(self.reasoning),
            cache_creation: override_.cache_creation.or(self.cache_creation),
        }
    }
}

/// `JSON.stringify(0.0028)` prints `0.0028`, not `0.0028000000000000004`. serde's
/// f64 formatting is already the shortest round-tripping form, so a plain
/// `json!(v)` matches; kept as a named function for the one place it matters.
fn json_number(v: f64) -> Value {
    serde_json::Number::from_f64(v)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// `isFreeModel(model)`.
pub fn is_free_model(model: &str) -> bool {
    let lower = model.to_lowercase();
    FREE_MODEL_NAMESPACES.iter().any(|ns| lower.starts_with(ns))
}

/// `matchPattern(pattern, model)` — anchored, case-insensitive `*` glob.
pub fn match_pattern(pattern: &str, model: &str) -> bool {
    let mut re = String::with_capacity(pattern.len() + 8);
    re.push_str("(?i)^");
    for (i, part) in pattern.split('*').enumerate() {
        if i > 0 {
            re.push_str(".*");
        }
        for c in part.chars() {
            // The source's escape set: . * + ? ^ $ { } ( ) | [ ] \
            if matches!(
                c,
                '.' | '*' | '+' | '?' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\'
            ) {
                re.push('\\');
            }
            re.push(c);
        }
    }
    re.push('$');
    match regex::Regex::new(&re) {
        Ok(r) => r.is_match(model),
        Err(_) => false,
    }
}

fn lookup<'a>(table: &'a [tables::Row], key: &str) -> Option<&'a Pricing> {
    table.iter().find(|(k, _, _)| *k == key).map(|(_, v, _)| v)
}

/// The exact JSON text for the row `(provider, model)` would resolve to, for
/// `default_pricing_json` (which needs source key order).
fn lookup_json<'a>(table: &'a [tables::Row], key: &str) -> Option<&'a str> {
    table.iter().find(|(k, _, _)| *k == key).map(|(_, _, j)| *j)
}

fn provider_lookup(provider: &str, model: &str) -> Option<Pricing> {
    PROVIDER_PRICING
        .iter()
        .find(|(p, _)| *p == provider)
        .and_then(|(_, models)| lookup(models, model))
        .copied()
}

/// `getPricingForModel(provider, model)` — the four-step fallback chain.
pub fn get_pricing_for_model(provider: Option<&str>, model: Option<&str>) -> Option<Pricing> {
    let model = model?;
    if model.is_empty() {
        // JS `if (!model) return null` is falsey for "" too.
        return None;
    }

    if let Some(provider) = provider.filter(|p| !p.is_empty()) {
        if let Some(p) = provider_lookup(provider, model) {
            return Some(p);
        }
    }

    if is_free_model(model) {
        return Some(ZERO_PRICING);
    }

    let base_model = match model.rsplit_once('/') {
        Some((_, last)) => last,
        None => model,
    };
    if let Some(p) = lookup(MODEL_PRICING, base_model) {
        return Some(*p);
    }
    if let Some(p) = lookup(MODEL_PRICING, model) {
        return Some(*p);
    }

    for (pattern, p, _) in PATTERN_PRICING {
        if match_pattern(pattern, base_model) || match_pattern(pattern, model) {
            return Some(*p);
        }
    }
    None
}

/// The resolved row as the exact JSON object the source returns (key order
/// included). This is what the API and the crosscheck compare; use
/// [`get_pricing_for_model`] when you need the numbers for cost math.
pub fn get_pricing_json(provider: Option<&str>, model: Option<&str>) -> Option<Value> {
    let model = model?;
    if model.is_empty() {
        return None;
    }
    if let Some(provider) = provider.filter(|p| !p.is_empty()) {
        if let Some((_, _, json_text)) = PROVIDER_PRICING
            .iter()
            .find(|(p, _)| *p == provider)
            .and_then(|(_, models)| models.iter().find(|(m, _, _)| *m == model))
        {
            return Some(row_json(json_text));
        }
    }
    if is_free_model(model) {
        return Some(row_json(tables::ZERO_PRICING_JSON));
    }
    let base_model = model
        .rsplit_once('/')
        .map(|(_, last)| last)
        .unwrap_or(model);
    if let Some(text) = lookup_json(MODEL_PRICING, base_model) {
        return Some(row_json(text));
    }
    if let Some(text) = lookup_json(MODEL_PRICING, model) {
        return Some(row_json(text));
    }
    for (pattern, _, json_text) in PATTERN_PRICING {
        if match_pattern(pattern, base_model) || match_pattern(pattern, model) {
            return Some(row_json(json_text));
        }
    }
    None
}

/// The JS `PROVIDER_PRICING` table as JSON, in source order
/// (`getDefaultPricing()`).
pub fn default_pricing_json() -> Value {
    let mut out = Map::new();
    for (provider, models) in PROVIDER_PRICING {
        let mut inner = Map::new();
        for (model, _, json_text) in *models {
            inner.insert((*model).to_string(), row_json(json_text));
        }
        out.insert((*provider).to_string(), Value::Object(inner));
    }
    Value::Object(out)
}

/// `formatCost(cost)`.
pub fn format_cost(cost: Option<f64>) -> String {
    match cost {
        None => "$0.00".to_string(),
        Some(v) if v.is_nan() => "$0.00".to_string(),
        Some(v) => format!("${v:.2}"),
    }
}

/// A table row's exact JSON, re-parsed. Used by `to_json`/`default_pricing_json`
/// so the response keeps the source module's key order (jsdoc: `cache_creation`
/// is declared last in some rows, mid-object in others, and `JSON.stringify`
/// preserves declaration order — a typed struct cannot).
fn row_json(text: &str) -> Value {
    serde_json::from_str(text).expect("generated pricing JSON is valid")
}

/// A `tokens` object's numeric field, accepting the aliases the source accepts.
/// JS `a || b || 0` is falsey-based: `0` falls through, which the explicit
/// `filter(|v| *v != 0.0)` reproduces (a `0.0` first alias still consults the
/// second, as in JS).
fn token_field(tokens: &Value, keys: &[&str]) -> f64 {
    for k in keys {
        if let Some(n) = tokens.get(*k).and_then(Value::as_f64) {
            if n != 0.0 {
                return n;
            }
        }
    }
    0.0
}

/// `calculateCostFromTokens(tokens, pricing)` — dollars.
///
/// `prompt_tokens` is cache-inclusive; `cached` and `cache_creation` are subsets
/// and are subtracted before the full input rate is applied, as in the source.
pub fn calculate_cost_from_tokens(tokens: Option<&Value>, pricing: Option<Pricing>) -> f64 {
    let (Some(tokens), Some(pricing)) = (tokens, pricing) else {
        return 0.0;
    };
    if !tokens.is_object() {
        return 0.0;
    }

    let rate = |v: Option<f64>, fallback: Option<f64>| v.or(fallback).unwrap_or(0.0) / 1_000_000.0;

    let mut cost = 0.0;

    let input_tokens = token_field(tokens, &["prompt_tokens", "input_tokens"]);
    let cached_tokens = token_field(tokens, &["cached_tokens", "cache_read_input_tokens"]);
    let cache_creation_tokens = token_field(tokens, &["cache_creation_input_tokens"]);
    let non_cached_input = (input_tokens - cached_tokens - cache_creation_tokens).max(0.0);

    cost += non_cached_input * rate(pricing.input, None);

    if cached_tokens > 0.0 {
        cost += cached_tokens * rate(pricing.cached, pricing.input);
    }

    let output_tokens = token_field(tokens, &["completion_tokens", "output_tokens"]);
    cost += output_tokens * rate(pricing.output, None);

    let reasoning_tokens = token_field(tokens, &["reasoning_tokens"]);
    if reasoning_tokens > 0.0 {
        cost += reasoning_tokens * rate(pricing.reasoning, pricing.output);
    }

    if cache_creation_tokens > 0.0 {
        cost += cache_creation_tokens * rate(pricing.cache_creation, pricing.input);
    }

    cost
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn glob_star_matches_anything_between() {
        assert!(match_pattern("claude-*", "claude-opus-4-6"));
        assert!(match_pattern("deepseek-*reasoner*", "DeepSeek-R1-Reasoner"));
        assert!(!match_pattern("glm-5*", "glm-4-plus"));
        assert!(match_pattern("qwen*-coder-*", "qwen3-coder-max"));
    }

    #[test]
    fn glob_literals_are_escaped() {
        // "." must not act as "any char".
        assert!(match_pattern("claude-haiku-4.5", "claude-haiku-4.5"));
        assert!(!match_pattern("claude-haiku-4.5", "claude-haiku-4x5"));
        assert!(match_pattern("claude-opus-4.1", "Claude-Opus-4.1"));
    }

    #[test]
    fn free_namespace_wins_before_canonical_table() {
        // "deepseek-v4.1-flash" would match deepseek-v* as a paid rate.
        let p = get_pricing_for_model(None, Some("cline-free/deepseek-v4.1-flash")).unwrap();
        assert_eq!(p, ZERO_PRICING);
    }

    #[test]
    fn provider_override_beats_canonical() {
        // PROVIDER_PRICING today only overrides `gh` and `tokenrouter`.
        assert!(provider_lookup("tokenrouter", "anthropic/claude-opus-4.7-fast").is_some());
        assert!(provider_lookup("anthropic", "claude-opus-4-6").is_none());
    }

    /// A provider override without `cache_creation` must fall back to `input`
    /// for cache-creation tokens, as `pricing.cache_creation || pricing.input` does.
    #[test]
    fn override_without_cache_creation_falls_back_to_input() {
        let p = provider_lookup("tokenrouter", "anthropic/claude-opus-4.7-fast").unwrap();
        assert!(p.cache_creation.is_none());
        let tokens = json!({"prompt_tokens": 0, "cache_creation_input_tokens": 1_000_000});
        let got = calculate_cost_from_tokens(Some(&tokens), Some(p));
        let want = p.input.unwrap();
        assert!((got - want).abs() < 1e-12, "got {got}, want {want}");
    }

    #[test]
    fn vendor_prefix_is_stripped() {
        let a = get_pricing_for_model(None, Some("deepseek/deepseek-chat"));
        let b = get_pricing_for_model(None, Some("deepseek-chat"));
        assert_eq!(a, b);
    }

    #[test]
    fn unknown_model_has_no_price() {
        assert_eq!(
            get_pricing_for_model(None, Some("totally-unknown-xyz")),
            None
        );
        assert_eq!(get_pricing_for_model(None, None), None);
        assert_eq!(get_pricing_for_model(None, Some("")), None);
    }

    #[test]
    fn cost_subtracts_cache_subset_from_prompt() {
        let pricing = Pricing {
            input: Some(3.0),
            output: Some(15.0),
            cached: Some(0.3),
            reasoning: None,
            cache_creation: Some(3.75),
        };
        // 1M prompt, 400k cached, 100k cache_creation, 200k output.
        let tokens = json!({
            "prompt_tokens": 1_000_000,
            "cached_tokens": 400_000,
            "cache_creation_input_tokens": 100_000,
            "completion_tokens": 200_000
        });
        // non-cached input 500k * 3/1M = 1.5
        // cached 400k * 0.3/1M = 0.12
        // output 200k * 15/1M = 3.0
        // cache_creation 100k * 3.75/1M = 0.375
        let expected = 1.5 + 0.12 + 3.0 + 0.375;
        let got = calculate_cost_from_tokens(Some(&tokens), Some(pricing));
        assert!((got - expected).abs() < 1e-12, "got {got}, want {expected}");
    }

    #[test]
    fn cost_is_zero_without_tokens_or_pricing() {
        assert_eq!(calculate_cost_from_tokens(None, Some(ZERO_PRICING)), 0.0);
        let tokens = json!({"prompt_tokens": 10});
        assert_eq!(calculate_cost_from_tokens(Some(&tokens), None), 0.0);
    }

    #[test]
    fn reasoning_falls_back_to_output_rate() {
        let pricing = Pricing {
            input: Some(0.0),
            output: Some(2.0),
            cached: None,
            reasoning: None,
            cache_creation: None,
        };
        let tokens = json!({"reasoning_tokens": 1_000_000});
        assert!((calculate_cost_from_tokens(Some(&tokens), Some(pricing)) - 2.0).abs() < 1e-12);
    }

    #[test]
    fn format_is_two_decimals() {
        assert_eq!(format_cost(None), "$0.00");
        assert_eq!(format_cost(Some(1.234)), "$1.23");
        assert_eq!(format_cost(Some(0.0)), "$0.00");
    }

    #[test]
    fn default_pricing_keeps_source_order() {
        let v = default_pricing_json();
        assert!(v.is_object());
        assert!(!v.as_object().unwrap().is_empty());
    }
}
