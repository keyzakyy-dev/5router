//! Port of `open-sse/translator/concerns/paramSupport.js` (ADR-059).
//!
//! `stripUnsupportedParams(provider, model, body)` deletes/renames request
//! params a provider rejects, and clamps `max_*` to a model's ceiling. It runs
//! **before** translation, on the raw client body.
//!
//! Two properties that must survive:
//!
//! - a key is touched only when it is present (`!== undefined`), so a `null`
//!   value is still renamed or deleted — `undefined` cannot occur in parsed JSON;
//! - rules are applied in source order and each only when its `provider` (when it
//!   has one) equals the caller's and its `match` accepts the model, so an earlier
//!   delete makes a later rule's `!== undefined` test fail.

use config_core::capabilities::resolve_capabilities;
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

/// A model matcher: either a case-insensitive regex or a `github:claude` style
/// predicate. Both are live in the source (`typeof rule.match === "function"`).
enum Match {
    Regex(LazyLock<Regex>),
    ClaudeExceptOpusSonnet46,
}

/// One `STRIP_RULES` entry.
struct Rule {
    provider: Option<&'static str>,
    /// `None` means "every model".
    when: Option<Match>,
    drop: &'static [&'static str],
    rename: &'static [(&'static str, &'static str)],
    drop_message_fields: &'static [&'static str],
    rename_message_fields: &'static [(&'static str, &'static str)],
    flatten_content: bool,
    clamp_to_model_max_output: bool,
    max_output_cap: Option<i64>,
}

impl Rule {
    const fn simple(
        provider: Option<&'static str>,
        when: Option<Match>,
        drop: &'static [&'static str],
    ) -> Rule {
        Rule {
            provider,
            when,
            drop,
            rename: &[],
            drop_message_fields: &[],
            rename_message_fields: &[],
            flatten_content: false,
            clamp_to_model_max_output: false,
            max_output_cap: None,
        }
    }
}

/// `STRIP_RULES`, in source order.
fn rules() -> &'static [Rule] {
    static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
        vec![
            Rule::simple(
                None,
                Some(Match::Regex(LazyLock::new(|| {
                    Regex::new("(?i)claude").expect("static regex")
                }))),
                &["temperature"],
            ),
            Rule::simple(
                Some("github"),
                Some(Match::Regex(LazyLock::new(|| {
                    Regex::new(r"(?i)gpt-5\.4").expect("static regex")
                }))),
                &["temperature"],
            ),
            Rule::simple(
                Some("github"),
                Some(Match::ClaudeExceptOpusSonnet46),
                &["thinking", "reasoning_effort"],
            ),
            Rule {
                flatten_content: true,
                ..Rule::simple(Some("cloudflare-ai"), None, &[])
            },
            Rule {
                clamp_to_model_max_output: true,
                ..Rule::simple(
                    Some("volcengine-ark"),
                    Some(Match::Regex(LazyLock::new(|| {
                        Regex::new("(?i)glm-5").expect("static regex")
                    }))),
                    &[],
                )
            },
            Rule {
                clamp_to_model_max_output: true,
                max_output_cap: Some(32768),
                ..Rule::simple(
                    Some("volcengine-ark"),
                    Some(Match::Regex(LazyLock::new(|| {
                        Regex::new("(?i)kimi").expect("static regex")
                    }))),
                    &[],
                )
            },
            Rule {
                drop_message_fields: &["reasoning_content", "reasoning", "reasoning_details"],
                ..Rule::simple(Some("groq"), None, &[])
            },
            Rule {
                drop_message_fields: &["reasoning_content", "reasoning", "reasoning_details"],
                ..Rule::simple(Some("mistral"), None, &[])
            },
            Rule {
                drop_message_fields: &["reasoning_content", "reasoning", "reasoning_details"],
                ..Rule::simple(Some("cerebras"), None, &[])
            },
            Rule {
                drop: &[
                    "client_metadata",
                    "prompt_cache_key",
                    "service_tier",
                    "anthropic_beta",
                    "thinking_budget",
                    "user_id",
                    "custom_field",
                ],
                rename_message_fields: &[("reasoning", "reasoning_content")],
                ..Rule::simple(Some("nvidia"), None, &[])
            },
            Rule::simple(
                Some("opencode-go"),
                Some(Match::Regex(LazyLock::new(|| {
                    Regex::new("(?i)^deepseek").expect("static regex")
                }))),
                &["response_format"],
            ),
            Rule {
                rename: &[("max_tokens", "max_completion_tokens")],
                ..Rule::simple(Some("openai"), None, &[])
            },
        ]
    });
    &RULES
}

/// `rule.match.test(model)` / `rule.match(model)`.
fn matches(rule: &Rule, model: &str) -> bool {
    match &rule.when {
        None => true,
        Some(Match::Regex(re)) => re.is_match(model),
        Some(Match::ClaudeExceptOpusSonnet46) => {
            let claude = Regex::new("(?i)claude").expect("static regex");
            let excluded = Regex::new(r"(?i)claude.*(opus|sonnet).*4\.6").expect("static regex");
            claude.is_match(model) && !excluded.is_match(model)
        }
    }
}

/// `delete obj[key]` — **shifting** removal.
///
/// `serde_json::Map::remove` is `swap_remove` under `preserve_order`: it moves
/// the *last* entry into the hole, so deleting a middle key reorders the object.
/// JS `delete` shifts the rest down, keeping their relative order. Object key
/// order is observable (it is the HTTP body byte order), so every delete in this
/// module goes through here.
fn js_delete(map: &mut Map<String, Value>, key: &str) {
    map.shift_remove(key);
}

/// `clampNumber(body, key, ceiling)` — clamps only a finite number above the
/// ceiling; anything else (string, absent, `null`) is left alone.
fn clamp_number(body: &mut Map<String, Value>, key: &str, ceiling: i64) {
    if let Some(Value::Number(n)) = body.get(key) {
        if let Some(f) = n.as_f64() {
            if f.is_finite() && f > ceiling as f64 {
                body.insert(key.into(), Value::from(ceiling));
            }
        }
    }
}

/// `stripUnsupportedParams(provider, model, body)` — mutates `body` in place.
///
/// Returns early, untouched, for a falsy `model` or a non-object `body`.
pub fn strip_unsupported_params(provider: &str, model: &str, body: &mut Value) {
    if model.is_empty() {
        return;
    }
    let Some(body) = body.as_object_mut() else {
        return;
    };

    for rule in rules() {
        if let Some(p) = rule.provider {
            if p != provider {
                continue;
            }
        }
        if !matches(rule, model) {
            continue;
        }

        // Rename first: `body[to]` may already hold a client value and is kept.
        for (from, to) in rule.rename {
            if !body.contains_key(*from) {
                continue;
            }
            if !body.contains_key(*to) {
                let value = body.get(*from).cloned().unwrap_or(Value::Null);
                body.insert((*to).into(), value);
            }
            js_delete(body, from);
        }

        for key in rule.drop {
            js_delete(body, key);
        }

        let touches_messages =
            !rule.rename_message_fields.is_empty() || !rule.drop_message_fields.is_empty();
        if touches_messages {
            if let Some(Value::Array(messages)) = body.get_mut("messages") {
                for msg in messages.iter_mut() {
                    let Some(msg) = msg.as_object_mut() else {
                        continue;
                    };
                    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
                        continue;
                    }
                    for (from, to) in rule.rename_message_fields {
                        if !msg.contains_key(*from) {
                            continue;
                        }
                        let existing = msg.get(*to);
                        let should_write = match existing {
                            None => true,
                            Some(Value::Null) => true,
                            Some(Value::String(s)) => s.trim().is_empty(),
                            Some(_) => false,
                        };
                        if should_write {
                            let value = msg.get(*from).cloned().unwrap_or(Value::Null);
                            msg.insert((*to).into(), value);
                        }
                        js_delete(msg, from);
                    }
                    for key in rule.drop_message_fields {
                        js_delete(msg, key);
                    }
                }
            }
        }

        if rule.flatten_content {
            if let Some(Value::Array(messages)) = body.get_mut("messages") {
                for msg in messages.iter_mut() {
                    let Some(msg) = msg.as_object_mut() else {
                        continue;
                    };
                    let Some(Value::Array(blocks)) = msg.get("content") else {
                        continue;
                    };
                    let joined: String = blocks
                        .iter()
                        .map(|block| match block {
                            Value::Object(b)
                                if b.get("type").and_then(Value::as_str) == Some("text") =>
                            {
                                match b.get("text") {
                                    Some(Value::String(s)) => s.clone(),
                                    _ => String::new(),
                                }
                            }
                            _ => String::new(),
                        })
                        .collect();
                    msg.insert("content".into(), Value::String(joined));
                }
            }
        }

        if rule.clamp_to_model_max_output || rule.max_output_cap.is_some() {
            let caps = resolve_capabilities(Some(provider), Some(model), None);
            let raw_ceiling = caps
                .max_output_raw
                .as_ref()
                .and_then(Value::as_f64)
                .unwrap_or(caps.max_output as f64);
            let mut candidates: Vec<f64> = Vec::new();
            if rule.clamp_to_model_max_output && raw_ceiling.is_finite() && raw_ceiling > 0.0 {
                candidates.push(raw_ceiling);
            }
            if let Some(cap) = rule.max_output_cap {
                candidates.push(cap as f64);
            }
            if let Some(min) = candidates.iter().copied().reduce(f64::min) {
                // The source's `clampNumber` takes the ceiling as an arbitrary
                // number; the caps in use are integers.
                if min.fract() == 0.0 {
                    let ceiling = min as i64;
                    for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
                        clamp_number(body, key, ceiling);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(provider: &str, model: &str, mut body: Value) -> Value {
        strip_unsupported_params(provider, model, &mut body);
        body
    }

    #[test]
    fn claude_temperature_is_dropped_for_every_provider() {
        assert_eq!(
            run(
                "anthropic",
                "claude-sonnet-4.6",
                json!({"temperature": 0.5, "x": 1})
            ),
            json!({"x": 1})
        );
    }

    #[test]
    fn github_rules_are_provider_scoped_and_predicated() {
        // gpt-5.4 loses temperature; gpt-5.3 keeps it.
        assert_eq!(
            run("github", "gpt-5.4", json!({"temperature": 1})),
            json!({})
        );
        assert_eq!(
            run("github", "gpt-5.3", json!({"temperature": 1})),
            json!({"temperature": 1})
        );
        // Claude except opus/sonnet 4.6.
        assert_eq!(
            run(
                "github",
                "claude-3.5-sonnet",
                json!({"thinking": 1, "reasoning_effort": "x"})
            ),
            json!({})
        );
        assert_eq!(
            run(
                "github",
                "claude-opus-4.6",
                json!({"thinking": 1, "reasoning_effort": "x"})
            ),
            json!({"thinking": 1, "reasoning_effort": "x"})
        );
    }

    #[test]
    fn nvidia_renames_reasoning_on_assistant_messages_only() {
        let body = json!({
            "messages": [
                {"role": "assistant", "reasoning": "r", "keep": 1},
                {"role": "user", "reasoning": "kept"},
            ],
            "client_metadata": 1,
        });
        assert_eq!(
            run("nvidia", "any", body),
            json!({
                "messages": [
                    {"role": "assistant", "reasoning_content": "r", "keep": 1},
                    {"role": "user", "reasoning": "kept"},
                ],
            })
        );
        // An existing non-empty target wins.
        assert_eq!(
            run(
                "nvidia",
                "any",
                json!({"messages": [{"role": "assistant", "reasoning": "a", "reasoning_content": "b"}]})
            ),
            json!({"messages": [{"role": "assistant", "reasoning_content": "b"}]})
        );
    }

    #[test]
    fn openai_renames_max_tokens_only_when_absent() {
        assert_eq!(
            run("openai", "gpt-5.5", json!({"max_tokens": 10})),
            json!({"max_completion_tokens": 10})
        );
        assert_eq!(
            run(
                "openai",
                "gpt-5.5",
                json!({"max_tokens": 10, "max_completion_tokens": 5})
            ),
            json!({"max_completion_tokens": 5})
        );
    }

    #[test]
    fn cloudflare_flattens_text_parts() {
        assert_eq!(
            run(
                "cloudflare-ai",
                "@cf/meta/llama",
                json!({"messages": [
                    {"role": "user", "content": [
                        {"type": "text", "text": "a"},
                        {"type": "image_url", "image_url": {"url": "u"}},
                        {"type": "text", "text": "b"},
                    ]},
                    {"role": "system", "content": "plain"},
                ]})
            ),
            json!({"messages": [
                {"role": "user", "content": "ab"},
                {"role": "system", "content": "plain"},
            ]})
        );
    }

    #[test]
    fn volcengine_clamps_to_the_lower_ceiling() {
        // The Kimi cap (32768) wins over the model's advertised 262144.
        let out = run(
            "volcengine-ark",
            "kimi-k2.7-code",
            json!({"max_tokens": 999_999, "max_completion_tokens": 1}),
        );
        assert_eq!(out["max_tokens"], json!(32768));
        assert_eq!(out["max_completion_tokens"], json!(1));
    }

    #[test]
    fn falsy_model_and_non_object_body_are_untouched() {
        assert_eq!(
            run("openai", "", json!({"max_tokens": 1})),
            json!({"max_tokens": 1})
        );
        let mut body = json!("str");
        strip_unsupported_params("openai", "gpt", &mut body);
        assert_eq!(body, json!("str"));
    }
}
