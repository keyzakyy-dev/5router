//! Pure subset of `open-sse/providers/models/schema.js` (ADR-021).
//!
//! Ported: `normalizeModelId`, `MODEL_DEFAULTS`, `modelKind`, `modelParams`,
//! `modelQuotaFamily`, `modelStrip`, `modelTargetFormat`, `modelSupportedFormats`.
//!
//! **Not ported: `normalizeModel`.** It is not a value transform — when the
//! entry already has `name !== undefined` it returns the *same object* it was
//! given, which is the identity the registry relies on (`PROVIDER_MODELS` keeps
//! those references and hands them back through `getModelMeta`). It also moves
//! `name` to the end of the key order. Both are contract, not implementation
//! detail, so porting it needs a decision this crate does not make.
//!
//! # `||` semantics
//!
//! `modelKind`, `modelQuotaFamily`, `modelStrip` and `modelTargetFormat` use
//! `model?.x || <default>`, so **any falsy value** falls through: `""`, `0`,
//! `false`, `null`, missing. `modelSupportedFormats` uses `|| null`, which keeps
//! a provided `[]` as `[]` — only falsy values become `null`.
//!
//! `modelParams` is different: it tests `Array.isArray`, so `"a"`, `{}` and
//! `false` all yield `[]` while any array (including `[]`) is returned as-is.
//!
//! # Reference identity
//!
//! The JS getters return the caller's own array (`modelParams`, `modelStrip`,
//! `modelSupportedFormats`) or the shared `MODEL_DEFAULTS.strip`/`MODEL_DEFAULTS`
//! values. Rust returns fresh values. The audited callers only read the result
//! (`.length`, `.includes`) — see ADR-021 for the evidence — so this is a
//! deviation, not a behavioural change, and only for those callers.

use serde_json::{Map, Value};

/// `MODEL_DEFAULTS`. Key order matches the source literal.
pub fn model_defaults() -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), Value::String("llm".into()));
    m.insert("quotaFamily".into(), Value::String("normal".into()));
    m.insert("strip".into(), Value::Array(Vec::new()));
    m.insert("targetFormat".into(), Value::Null);
    Value::Object(m)
}

/// JS truthiness — what `||` tests.
fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// `model?.<key]`, or `None` for a missing field / non-object model.
fn field<'a>(model: &'a Value, key: &str) -> Option<&'a Value> {
    model.as_object().and_then(|o| o.get(key))
}

/// `model?.x || default`.
fn or_default(model: &Value, key: &str, default: Value) -> Value {
    match field(model, key) {
        Some(v) if js_truthy(v) => v.clone(),
        _ => default,
    }
}

/// `normalizeModelId(modelId)` — `/(\d)-(\d)/g` with `"$1.$2"`.
///
/// ASCII digits only, non-overlapping left-to-right: `"1-2-3"` → `"1.2-3"`
/// because the hyphen consumed for the first match cannot start the second.
/// A non-string `modelId` is returned unchanged, matching the source's typeof
/// guard.
pub fn normalize_model_id(model_id: &Value) -> Value {
    let Value::String(s) = model_id else {
        return model_id.clone();
    };
    // One pass over characters: `\d` is ASCII and so is `-`, so a non-ASCII
    // character can never take part in a match and is copied untouched.
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit()
            && i + 2 < chars.len()
            && chars[i + 1] == '-'
            && chars[i + 2].is_ascii_digit()
        {
            // `(\d)-(\d)` -> `$1.$2`: the match consumes three characters and
            // the replacement emits three, so scanning resumes after the second
            // digit. "1-2-3" -> "1.2-3"; "12-34-56" -> "12.34.56".
            out.push(chars[i]);
            out.push('.');
            out.push(chars[i + 2]);
            i += 3;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    Value::String(out)
}

/// `modelKind(model)` — `model?.kind || model?.type || "llm"`.
pub fn model_kind(model: &Value) -> Value {
    if let Some(kind) = field(model, "kind") {
        if js_truthy(kind) {
            return kind.clone();
        }
    }
    or_default(model, "type", Value::String("llm".into()))
}

/// `modelParams(model)` — `Array.isArray(model?.params) ? params : []`.
pub fn model_params(model: &Value) -> Value {
    match field(model, "params") {
        Some(v @ Value::Array(_)) => v.clone(),
        _ => Value::Array(Vec::new()),
    }
}

/// `modelQuotaFamily(model)` — `model?.quotaFamily || "normal"`.
pub fn model_quota_family(model: &Value) -> Value {
    or_default(model, "quotaFamily", Value::String("normal".into()))
}

/// `modelStrip(model)` — `model?.strip || []`.
///
/// The source's own `[]` literal, not `MODEL_DEFAULTS.strip` (verified by
/// reference).
pub fn model_strip(model: &Value) -> Value {
    or_default(model, "strip", Value::Array(Vec::new()))
}

/// `modelTargetFormat(model)` — `model?.targetFormat || null`.
pub fn model_target_format(model: &Value) -> Value {
    or_default(model, "targetFormat", Value::Null)
}

/// `modelSupportedFormats(model)` — `model?.supportedFormats || null`.
///
/// `[]` is truthy in JS, so a provided empty array stays `[]`; only a falsy
/// value becomes `null`.
pub fn model_supported_formats(model: &Value) -> Value {
    or_default(model, "supportedFormats", Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_defaults_shape_and_order() {
        assert_eq!(
            serde_json::to_string(&model_defaults()).unwrap(),
            r#"{"kind":"llm","quotaFamily":"normal","strip":[],"targetFormat":null}"#
        );
    }

    #[test]
    fn normalize_model_id_is_ascii_and_non_overlapping() {
        assert_eq!(
            normalize_model_id(&json!("claude-sonnet-4-5")),
            json!("claude-sonnet-4.5")
        );
        assert_eq!(normalize_model_id(&json!("1-2-3")), json!("1.2-3"));
        assert_eq!(normalize_model_id(&json!("12-34-56")), json!("12.34.56"));
        assert_eq!(
            normalize_model_id(&json!("a\u{663}-\u{664}b")),
            json!("a\u{663}-\u{664}b")
        );
        assert_eq!(normalize_model_id(&json!("")), json!(""));
        for v in [json!(5), Value::Null, json!(["1-2"])] {
            assert_eq!(normalize_model_id(&v), v);
        }
    }

    #[test]
    fn getters_fall_through_on_falsy() {
        assert_eq!(model_kind(&json!({"kind": ""})), json!("llm"));
        assert_eq!(
            model_kind(&json!({"kind": null, "type": "tts"})),
            json!("tts")
        );
        assert_eq!(model_kind(&Value::Null), json!("llm"));
        assert_eq!(
            model_quota_family(&json!({"quotaFamily": ""})),
            json!("normal")
        );
        assert_eq!(
            model_target_format(&json!({"targetFormat": ""})),
            Value::Null
        );
        assert_eq!(model_strip(&json!({"strip": false})), json!([]));
    }

    #[test]
    fn supported_formats_keeps_empty_array() {
        assert_eq!(
            model_supported_formats(&json!({"supportedFormats": []})),
            json!([])
        );
        assert_eq!(model_supported_formats(&json!({})), Value::Null);
    }

    #[test]
    fn params_requires_an_array() {
        assert_eq!(model_params(&json!({"params": "a"})), json!([]));
        assert_eq!(model_params(&json!({"params": ["a"]})), json!(["a"]));
        assert_eq!(model_params(&Value::Null), json!([]));
    }

    #[test]
    fn exported_surface_is_the_eight_audited_items() {
        // The crate's surface is exactly the eight audited exports; the
        // registry normalizer is deliberately absent.
        let _ = model_defaults();
        let _ = normalize_model_id(&json!("1-2"));
        let _ = model_kind(&json!({}));
        let _ = model_params(&json!({}));
        let _ = model_quota_family(&json!({}));
        let _ = model_strip(&json!({}));
        let _ = model_target_format(&json!({}));
        let _ = model_supported_formats(&json!({}));
    }
}
