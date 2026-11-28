//! Emits pricing-core results as JSON for `tests/compat/pricing-crosscheck.mjs`.
//! Every table row, the resolve chain over a fixed provider×model grid, the glob
//! matcher, cost math, and `formatCost`.

use pricing_core::{
    calculate_cost_from_tokens, default_pricing_json, format_cost, get_pricing_for_model,
    get_pricing_json, match_pattern,
};
use serde_json::{json, Map, Value};

const MODELS: &[&str] = &[
    "claude-opus-4-6",
    "claude-sonnet-4-5-20250929",
    "claude-haiku-4.5",
    "claude-3-5-sonnet-20241022",
    "deepseek/deepseek-chat",
    "deepseek-chat",
    "deepseek-r1",
    "deepseek-v3.2",
    "cline-free/deepseek-v4.1-flash",
    "CLINE-FREE/x",
    "gpt-4o",
    "gpt-4o-mini",
    "o3",
    "o4-mini",
    "qwen3-coder-max",
    "qwen2.5-max",
    "kimi-k2-thinking",
    "kimi-k3",
    "glm-5.2",
    "glm-4-plus",
    "MiniMax-M2.5",
    "minimax-m2.5",
    "grok-code-fast",
    "grok-4",
    "gemini-2.5-pro",
    "totally-unknown-xyz",
    "",
    "claude",
    "claude-",
];

const PROVIDERS: &[Option<&str>] = &[
    None,
    Some("anthropic"),
    Some("tokenrouter"),
    Some("gh"),
    Some("openai"),
    Some("nope"),
];

fn pricing_json(provider: Option<&str>, model: &str) -> Value {
    get_pricing_json(provider, Some(model)).unwrap_or(Value::Null)
}

fn main() {
    let mut out = Map::new();

    out.insert("defaultPricing".into(), default_pricing_json());

    let mut by_key = Map::new();
    for provider in PROVIDERS {
        for model in MODELS {
            by_key.insert(
                format!("{}|{}", provider.unwrap_or(""), model),
                pricing_json(*provider, model),
            );
        }
    }
    out.insert("pricingByKey".into(), Value::Object(by_key));
    out.insert(
        "pricingNull".into(),
        get_pricing_json(None, None).unwrap_or(Value::Null),
    );
    out.insert(
        "pricingNoArg".into(),
        get_pricing_json(None, None).unwrap_or(Value::Null),
    );

    let pattern_cases = [
        ("claude-*", "claude-opus-4-6"),
        ("claude-*", "gemini-pro"),
        ("claude-haiku-4.5", "claude-haiku-4.5"),
        ("claude-haiku-4.5", "claude-haiku-4x5"),
        ("deepseek-*reasoner*", "DeepSeek-R1-Reasoner"),
        ("qwen*-coder-*", "qwen3-coder-max"),
        ("glm-5*", "glm-4"),
        ("*.5", "claude-4.5"),
        ("[a]", "[a]"),
        ("(x)", "(x)"),
        ("gpt-4o", "GPT-4O"),
    ];
    let mut mp = Map::new();
    for (pattern, model) in pattern_cases {
        mp.insert(
            format!("{pattern}|{model}"),
            json!(match_pattern(pattern, model)),
        );
    }
    out.insert("matchPattern".into(), Value::Object(mp));

    let tokens: Vec<Value> = vec![
        json!({"prompt_tokens": 1000000, "completion_tokens": 200000}),
        json!({"prompt_tokens": 1000000, "cached_tokens": 400000, "cache_creation_input_tokens": 100000, "completion_tokens": 200000}),
        json!({"input_tokens": 500, "output_tokens": 900, "reasoning_tokens": 100}),
        json!({"prompt_tokens": 0, "completion_tokens": 0}),
        json!({"cached_tokens": 1000}),
        json!({"prompt_tokens": 1000, "cached_tokens": 2000}),
        Value::Null,
    ];
    let pricings: Vec<Option<pricing_core::Pricing>> = vec![
        get_pricing_for_model(None, Some("claude-sonnet-4-5-20250929")),
        get_pricing_for_model(None, Some("deepseek-chat")),
        get_pricing_for_model(Some("tokenrouter"), Some("anthropic/claude-opus-4.7-fast")),
        Some(pricing_core::Pricing {
            input: Some(1.0),
            output: Some(2.0),
            cached: None,
            reasoning: None,
            cache_creation: None,
        }),
        None,
    ];
    let mut costs = Map::new();
    for (ti, t) in tokens.iter().enumerate() {
        for (pi, p) in pricings.iter().enumerate() {
            let tokens_arg = if t.is_null() { None } else { Some(t) };
            let v = calculate_cost_from_tokens(tokens_arg, *p);
            costs.insert(format!("{ti}|{pi}"), json!(v));
        }
    }
    out.insert("costs".into(), Value::Object(costs));

    let mut fc = Map::new();
    fc.insert("null".into(), json!(format_cost(None)));
    fc.insert("undefined".into(), json!(format_cost(None)));
    fc.insert("0".into(), json!(format_cost(Some(0.0))));
    fc.insert("1.234".into(), json!(format_cost(Some(1.234))));
    fc.insert("12".into(), json!(format_cost(Some(12.0))));
    fc.insert("0.005".into(), json!(format_cost(Some(0.005))));
    fc.insert("NaN".into(), json!(format_cost(Some(f64::NAN))));
    fc.insert("x".into(), json!(format_cost(Some(f64::NAN))));
    out.insert("formatCost".into(), Value::Object(fc));

    println!("{}", serde_json::to_string(&Value::Object(out)).unwrap());
}
