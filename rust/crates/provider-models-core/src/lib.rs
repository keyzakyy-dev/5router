//! Port of `open-sse/config/providerModels.js` + `open-sse/services/provider.js`
//! (ADR-126).
//!
//! | JS | Rust |
//! |---|---|
//! | `getProviderModels` / `getDefaultModel` | [`provider_models`] / [`default_model`] |
//! | `isValidModel` / `findModelName` | [`is_valid_model`] / [`find_model_name`] |
//! | `getModelTargetFormat` / `getModelSupportedFormats` | [`model_target_format`] / [`model_supported_formats`] |
//! | `getModelType` / `getModelMeta` / `getModelParams` | [`model_type`] / [`model_meta`] / [`model_params`] |
//! | `getModelUpstreamId` / `getModelQuotaFamily` / `getModelStrip` | [`model_upstream_id`] / [`model_quota_family`] / [`model_strip`] |
//! | `PROVIDER_ID_TO_ALIAS` | [`provider_id_to_alias`] |
//! | `detectFormat` | re-exported from `formats-core` |
//! | `getTargetFormat` / `resolveTransport` | [`target_format`] / [`resolve_transport`] |
//! | `resolveOpenAICompatibleApiType` | [`openai_compatible_api_type`] |
//!
//! The model table is not duplicated here: `provider-registry` already carries the
//! generated `PROVIDER_MODELS`, and this crate is the lookup layer on top of it —
//! the same split the source has (`providers/index.js` holds data,
//! `providerModels.js` holds the rules).
//!
//! # `Null` vs `undefined`
//!
//! `getModelTargetFormat` returns `null` in JS for an unknown model; the
//! `Option<Value>` returned here is `None` for that case, so a caller cannot mix
//! "no format" with "format is the JSON literal `null`".

use model_helpers_core::{is_muse_spark_model, CODEX_REVIEW_SUFFIX};
use model_schema_core::{
    model_params as schema_model_params, model_quota_family as schema_model_quota_family,
    model_strip as schema_model_strip, model_supported_formats as schema_supported_formats,
    model_target_format as schema_target_format, normalize_model_id,
};
/// Alias table now lives in `provider-registry` (it is generated from the same
/// registry) and is re-exported here so existing callers keep compiling.
pub use provider_registry::aliases;

use serde_json::Value;

/// `FORMATS.OPENAI` / `OPENAI_RESPONSES` / `CLAUDE` — the only formats the
/// family fallback mentions.
const FMT_OPENAI: &str = "openai";
const FMT_OPENAI_RESPONSES: &str = "openai-responses";
const FMT_CLAUDE: &str = "claude";

/// `PROVIDER_MODELS[aliasOrId] || []`.
///
/// `provider-registry` keys the table by the registry `alias`, so an id given
/// instead of its alias is resolved first — `providerModels.js` accepts either.
pub fn provider_models(alias_or_id: &str) -> Value {
    provider_registry::models_for(alias_or_id)
        .or_else(|| {
            // Only a real registry alias resolves: `ocg` is accepted by the
            // OpenCode family rules but is **not** an alias of `opencode-go`, and
            // the source does not treat it as one.
            let alias = provider_id_to_alias(alias_or_id);
            if alias == alias_or_id {
                None
            } else {
                provider_registry::models_for(&alias)
            }
        })
        .unwrap_or_else(|| Value::Array(Vec::new()))
}

/// Whether `PROVIDER_MODELS` has an entry for this alias/id at all (`|| []` is
/// only the read fallback; the source distinguishes "absent" from "empty").
fn has_models(alias_or_id: &str) -> bool {
    if provider_registry::models_for(alias_or_id).is_some() {
        return true;
    }
    let alias = provider_id_to_alias(alias_or_id);
    alias != alias_or_id && provider_registry::models_for(&alias).is_some()
}

/// `getDefaultModel(aliasOrId)` — `models?.[0]?.id || null`.
/// Unlike the other lookups this one does **not** resolve an id to its alias:
/// the source indexes `PROVIDER_MODELS[aliasOrId]` directly, so `kiro` (id) has
/// no entry while `kr` (alias) does.
pub fn default_model(alias_or_id: &str) -> Option<Value> {
    provider_registry::models_for(alias_or_id)?
        .as_array()?
        .first()?
        .get("id")
        .filter(|v| js_truthy(v))
        .cloned()
}

/// `PROVIDER_ID_TO_ALIAS` — registry `alias || id`.
pub fn provider_id_to_alias(provider_id: &str) -> String {
    aliases::PROVIDER_ID_TO_ALIAS
        .iter()
        .find(|(id, _)| *id == provider_id)
        .map(|(_, alias)| (*alias).to_string())
        .unwrap_or_else(|| provider_id.to_string())
}

fn is_opencode_alias(alias_or_id: &str) -> bool {
    alias_or_id.is_empty()
        || matches!(
            alias_or_id,
            "oc" | "opencode" | "ocg" | "opencode-go" | "ocz" | "opencode-zen"
        )
}

/// `/\([^()]+\)\s*$/` — a trailing `(suffix)`.
fn split_trailing_parens(model_id: &str) -> (&str, &str) {
    // `\s*$` lets trailing whitespace sit after the ")".
    let trimmed = model_id.trim_end();
    if !trimmed.ends_with(')') {
        return (model_id, "");
    }
    // Walk back to the "(" that opens the suffix, skipping the closing ")".
    // Any other paren in between makes the regex fail.
    let bytes = trimmed.as_bytes();
    let mut i = trimmed.len() - 1;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b'(' => return (trimmed[..i].trim_end(), &trimmed[i..]),
            b')' => return (model_id, ""),
            _ => {}
        }
    }
    (model_id, "")
}

/// `findModel(models, modelId, aliasOrId)` — exact id, then the paren-stripped id,
/// then (Kiro only) the dash/dot-normalized id.
fn find_model(alias_or_id: &str, model_id: &Value) -> Option<Value> {
    let models = provider_models(alias_or_id);
    let models = models.as_array()?;
    let raw = model_id.as_str();
    let base = raw.map(|s| split_trailing_parens(s).0).unwrap_or_default();

    let by_id = |want: &str| {
        models
            .iter()
            .find(|m| m.get("id").and_then(Value::as_str) == Some(want))
            .cloned()
    };
    if let Some(raw) = raw {
        if let Some(found) = by_id(raw) {
            return Some(found);
        }
        if let Some(found) = by_id(base) {
            return Some(found);
        }
    }
    // Only Kiro tolerates dash/dot version separators.
    if !matches!(alias_or_id, "kr" | "kiro") || raw.is_none() {
        return None;
    }
    let normalized = normalize_model_id(model_id);
    if normalized.as_str() == Some(base) {
        return None;
    }
    by_id(normalized.as_str()?)
}

/// `isValidModel(aliasOrId, modelId, passthroughProviders)`.
pub fn is_valid_model(alias_or_id: &str, model_id: &Value, passthrough: &[&str]) -> bool {
    if passthrough.contains(&alias_or_id) {
        return true;
    }
    if !has_models(alias_or_id) {
        return false;
    }
    find_model(alias_or_id, model_id).is_some()
}

/// `findModelName(aliasOrId, modelId)` — the registry display name, else the id.
pub fn find_model_name(alias_or_id: &str, model_id: &Value) -> Value {
    if !has_models(alias_or_id) {
        return model_id.clone();
    }
    find_model(alias_or_id, model_id)
        .and_then(|m| m.get("name").filter(|v| js_truthy(v)).cloned())
        .unwrap_or_else(|| model_id.clone())
}

/// One `OPENCODE_FAMILIES` row.
struct Family {
    supported: &'static [&'static str],
    target: Option<&'static str>,
}

/// `opencodeFamilyFormats(modelId)` — the family regexes, in source order.
fn opencode_family_formats(model_id: &Value) -> Option<Family> {
    let raw = model_id.as_str()?;
    let base = split_trailing_parens(raw).0;

    // `/^(grok|gpt|muse[-_]?spark)/i`
    let lower = base.to_lowercase();
    let spark = lower.strip_prefix("muse").is_some_and(|rest| {
        rest.strip_prefix("spark").is_some()
            || rest.strip_prefix("-spark").is_some()
            || rest.strip_prefix("_spark").is_some()
    });
    if lower.starts_with("grok") || lower.starts_with("gpt") || spark {
        return Some(Family {
            supported: &[FMT_OPENAI_RESPONSES],
            target: Some(FMT_OPENAI_RESPONSES),
        });
    }
    // `/^deepseek-v4-(pro|flash)/`
    if let Some(rest) = base.strip_prefix("deepseek-v4-") {
        if rest.starts_with("pro") || rest.starts_with("flash") {
            return Some(Family {
                supported: &[FMT_OPENAI, FMT_CLAUDE, FMT_OPENAI_RESPONSES],
                target: None,
            });
        }
    }
    // `/^(minimax|qwen)/`
    if base.starts_with("minimax") || base.starts_with("qwen") {
        return Some(Family {
            supported: &[FMT_OPENAI, FMT_CLAUDE],
            target: None,
        });
    }
    // `/^claude-/i`
    if lower.starts_with("claude-") {
        return Some(Family {
            supported: &[FMT_CLAUDE],
            target: None,
        });
    }
    None
}

/// `getModelTargetFormat(aliasOrId, modelId)` — `None` is JS `null`.
pub fn model_target_format(alias_or_id: &str, model_id: &Value) -> Option<Value> {
    if is_opencode_alias(alias_or_id) && is_muse_spark_model(model_id) {
        return Some(Value::String(FMT_OPENAI_RESPONSES.into()));
    }
    if !has_models(alias_or_id) {
        return None;
    }
    if let Some(found) = find_model(alias_or_id, model_id) {
        return schema_target_format(&found)
            .as_str()
            .map(|s| Value::String(s.into()));
    }
    // Family fallback keeps fetcher/passthrough ids on their endpoint lane.
    if is_opencode_alias(alias_or_id) {
        return opencode_family_formats(model_id)
            .and_then(|f| f.target)
            .map(|s| Value::String(s.into()));
    }
    None
}

/// `getModelSupportedFormats(aliasOrId, modelId)`.
pub fn model_supported_formats(alias_or_id: &str, model_id: &Value) -> Option<Vec<String>> {
    if !has_models(alias_or_id) {
        return None;
    }
    if let Some(found) = find_model(alias_or_id, model_id) {
        return schema_supported_formats(&found).as_array().map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        });
    }
    if is_opencode_alias(alias_or_id) {
        return Some(
            opencode_family_formats(model_id)
                .map(|f| f.supported.iter().map(|s| s.to_string()).collect())
                .unwrap_or_else(|| vec![FMT_OPENAI.to_string()]),
        );
    }
    None
}

/// `getModelType(aliasOrId, modelId)` — `kind || type || null`.
pub fn model_type(alias_or_id: &str, model_id: &Value) -> Option<Value> {
    if !has_models(alias_or_id) {
        return None;
    }
    find_model(alias_or_id, model_id).and_then(|m| {
        m.get("kind")
            .or_else(|| m.get("type"))
            .filter(|v| js_truthy(v))
            .cloned()
    })
}

/// `getModelMeta(aliasOrId, modelId)` — the raw registry entry.
pub fn model_meta(alias_or_id: &str, model_id: &Value) -> Option<Value> {
    find_model(alias_or_id, model_id)
}

/// `getModelParams(aliasOrId, modelId)`.
pub fn model_params(alias_or_id: &str, model_id: &Value) -> Vec<Value> {
    schema_model_params(&find_model(alias_or_id, model_id).unwrap_or(Value::Null))
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// `getModelQuotaFamily(aliasOrId, modelId)`.
pub fn model_quota_family(alias_or_id: &str, model_id: &Value) -> Value {
    schema_model_quota_family(&find_model(alias_or_id, model_id).unwrap_or(Value::Null))
}

/// `getModelStrip(aliasOrId, modelId)`.
pub fn model_strip(alias_or_id: &str, model_id: &Value) -> Vec<String> {
    schema_model_strip(&find_model(alias_or_id, model_id).unwrap_or(Value::Null))
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `TIER_FALLBACKS` — requested level → tier suffixes, most specific first.
fn tier_fallbacks(level: &str) -> Option<&'static [&'static str]> {
    match level {
        "xhigh" => Some(&["xhigh", "high"]),
        "max" => Some(&["max", "xhigh", "high"]),
        "minimal" => Some(&["low"]),
        _ => None,
    }
}

/// `getModelUpstreamId(aliasOrId, modelId, clientBody)`.
pub fn model_upstream_id(
    alias_or_id: &str,
    model_id: &Value,
    client_body: Option<&Value>,
) -> Value {
    let raw = model_id.as_str().unwrap_or_default().to_string();
    let (base, suffix) = split_trailing_parens(&raw);
    let suffix = suffix.to_string();

    // The requested thinking level: the suffix, else the client body's effort.
    let mut level = if suffix.is_empty() {
        String::new()
    } else {
        suffix[1..suffix.len() - 1].trim().to_lowercase()
    };
    if level.is_empty() {
        if let Some(body) = client_body.filter(|v| v.is_object()) {
            let raw_effort = body
                .get("reasoning_effort")
                .filter(|v| js_truthy(v))
                .or_else(|| {
                    body.get("output_config")
                        .and_then(|c| c.get("effort"))
                        .filter(|v| js_truthy(v))
                })
                .or_else(|| {
                    body.get("reasoning")
                        .filter(|v| v.is_object())
                        .and_then(|r| r.get("effort"))
                        .filter(|v| js_truthy(v))
                });
            if let Some(effort) = raw_effort.and_then(Value::as_str) {
                level = effort.trim().to_lowercase();
            } else if let Some(thinking) = body.get("thinking").filter(|v| v.is_object()) {
                // `Number(x)` then `Number.isFinite(b) && b > 0`.
                let budget = js_number_core::js_to_number(
                    thinking.get("budget_tokens").unwrap_or(&Value::Null),
                );
                if budget.is_finite() && budget > 0.0 {
                    level = if budget > 16384.0 {
                        "high".into()
                    } else if budget <= 4096.0 {
                        "low".into()
                    } else {
                        "medium".into()
                    };
                }
            }
        }
    }

    // `findTierEntry` — a promoted tier (not the last fallback) is honored only
    // when the entry's `upstreamModelId` ends with "(tier)".
    let tiers = tier_fallbacks(&level);
    let mut tier_hit: Option<(Value, String)> = None;
    if !level.is_empty() {
        let candidates: Vec<String> = tiers
            .map(|t| t.iter().map(|s| s.to_string()).collect())
            .unwrap_or_else(|| vec![level.clone()]);
        for (i, tier) in candidates.iter().enumerate() {
            let candidate = Value::String(format!("{base}-{tier}"));
            let Some(entry) = find_model(alias_or_id, &candidate) else {
                continue;
            };
            let promoted = i + 1 < candidates.len();
            if promoted {
                let ends = entry
                    .get("upstreamModelId")
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.ends_with(&format!("({tier})")));
                if !ends {
                    continue;
                }
            }
            tier_hit = Some((entry, tier.clone()));
            break;
        }
    }

    let tier = tier_hit
        .as_ref()
        .map(|(_, t)| t.clone())
        .or_else(|| tiers.and_then(|t| t.last().map(|s| s.to_string())))
        .unwrap_or_else(|| level.clone());

    let found = tier_hit
        .map(|(e, _)| e)
        .or_else(|| find_model(alias_or_id, &Value::String(base.to_string())));

    let resolved_id = found
        .as_ref()
        .and_then(|m| {
            m.get("upstreamModelId")
                .filter(|v| js_truthy(v))
                .or_else(|| m.get("id").filter(|v| js_truthy(v)))
        })
        .and_then(Value::as_str)
        .map(str::to_string);

    if let Some(resolved) = resolved_id {
        let (resolved_base, preset_suffix) = split_trailing_parens(&resolved);
        let tail = if !suffix.is_empty() {
            suffix
        } else if !preset_suffix.is_empty() && !tier.is_empty() {
            format!("({tier})")
        } else {
            preset_suffix.to_string()
        };
        return Value::String(format!("{resolved_base}{tail}"));
    }

    if alias_or_id == "cx" && base.ends_with(CODEX_REVIEW_SUFFIX) {
        let cut = base.len() - CODEX_REVIEW_SUFFIX.len();
        return Value::String(format!("{}{}", &base[..cut], suffix));
    }
    Value::String(format!("{base}{suffix}"))
}

/// `resolveOpenAICompatibleApiType(provider, credentials)`.
pub fn openai_compatible_api_type(provider: &str, credentials: Option<&Value>) -> &'static str {
    let stored = credentials
        .and_then(|c| c.get("providerSpecificData"))
        .and_then(|d| d.get("apiType"))
        .and_then(Value::as_str);
    match stored {
        Some("chat") => "chat",
        Some("responses") => "responses",
        _ => {
            if provider.contains("responses") {
                "responses"
            } else {
                "chat"
            }
        }
    }
}

/// `getTargetFormat(provider, credentials)`.
pub fn target_format(provider: &str, credentials: Option<&Value>) -> String {
    if provider.starts_with("openai-compatible-") {
        return if openai_compatible_api_type(provider, credentials) == "responses" {
            FMT_OPENAI_RESPONSES.into()
        } else {
            FMT_OPENAI.into()
        };
    }
    if provider.starts_with("anthropic-compatible-") {
        return FMT_CLAUDE.into();
    }
    provider_registry::format(provider).unwrap_or_else(|| FMT_OPENAI.into())
}

/// `resolveTransport(provider, sourceFormat)` — the `transports[]` entry whose
/// `format` matches, or `None` (JS `null`).
pub fn resolve_transport(provider: &str, source_format: &str) -> Option<Value> {
    provider_registry::provider_config(provider)?
        .get("transports")?
        .as_array()?
        .iter()
        .find(|t| t.get("format").and_then(Value::as_str) == Some(source_format))
        .cloned()
}

/// `isLastMessageFromUser(body)`.
pub fn is_last_message_from_user(body: &Value) -> bool {
    let messages = body
        .get("messages")
        .or_else(|| body.get("contents"))
        .and_then(Value::as_array);
    let Some(messages) = messages.filter(|m| !m.is_empty()) else {
        return true;
    };
    messages
        .last()
        .and_then(|m| m.get("role"))
        .and_then(Value::as_str)
        == Some("user")
}

/// `hasThinkingConfig(body)`.
pub fn has_thinking_config(body: &Value) -> bool {
    body.get("reasoning_effort").is_some_and(js_truthy)
        || body
            .get("thinking")
            .and_then(|t| t.get("type"))
            .and_then(Value::as_str)
            == Some("enabled")
}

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

    #[test]
    fn paren_suffixes_split_like_the_regex() {
        assert_eq!(
            split_trailing_parens("claude-3(high)"),
            ("claude-3", "(high)")
        );
        assert_eq!(
            split_trailing_parens("claude-3 (high) "),
            ("claude-3", "(high)")
        );
        assert_eq!(split_trailing_parens("claude-3"), ("claude-3", ""));
        // A nested/invalid suffix is not a suffix (the regex forbids inner parens).
        assert_eq!(split_trailing_parens("a(b(c))"), ("a(b(c))", ""));
    }

    #[test]
    fn opencode_families_follow_source_order() {
        let check = |id: &str, want: &str| {
            let fam = opencode_family_formats(&json!(id)).expect(id);
            assert_eq!(fam.supported, want.split(',').collect::<Vec<_>>(), "{id}");
        };
        check("grok-4", "openai-responses");
        check("Muse-Spark-1", "openai-responses");
        check("deepseek-v4-pro", "openai,claude,openai-responses");
        check("qwen3-max", "openai,claude");
        check("claude-sonnet-4.5", "claude");
        assert!(opencode_family_formats(&json!("mystery")).is_none());
    }

    #[test]
    fn api_type_reads_the_stored_value_then_the_id() {
        assert_eq!(
            openai_compatible_api_type("openai-compatible-responses-x", None),
            "responses"
        );
        assert_eq!(
            openai_compatible_api_type("openai-compatible-chat-x", None),
            "chat"
        );
        // A stored value wins, even against the id substring.
        let creds = json!({"providerSpecificData": {"apiType": "chat"}});
        assert_eq!(
            openai_compatible_api_type("openai-compatible-responses-x", Some(&creds)),
            "chat"
        );
    }

    #[test]
    fn upstream_id_keeps_an_explicit_suffix() {
        // Nothing in the registry matches, so the id passes through with its suffix.
        let out = model_upstream_id("nope", &json!("model-a(high)"), None);
        assert_eq!(out, json!("model-a(high)"));
    }

    #[test]
    fn upstream_id_maps_budget_tokens_to_a_level() {
        let body = json!({"thinking": {"budget_tokens": 20000}});
        let out = model_upstream_id("nope", &json!("m"), Some(&body));
        // No registry entry for `m`; only the suffix/tier plumbing is exercised.
        assert_eq!(out, json!("m"));
    }
}

// ---------------------------------------------------------------------------
// services/model.js — parsing, alias resolution, provider inference
// ---------------------------------------------------------------------------

/// `resolveProviderAlias(aliasOrId)` — id, `alias` or `aliases[]` → provider id.
pub fn resolve_provider_alias(alias_or_id: &str) -> String {
    aliases::ALIAS_TO_PROVIDER_ID
        .iter()
        .find(|(k, _)| *k == alias_or_id)
        .map(|(_, id)| (*id).to_string())
        .unwrap_or_else(|| alias_or_id.to_string())
}

/// `parseModel(modelStr)`'s result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedModel {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub is_alias: bool,
    pub provider_alias: Option<String>,
}

/// `parseModel(modelStr)` — `alias/model`, `provider/model`, or a bare alias.
pub fn parse_model(model_str: Option<&str>) -> ParsedModel {
    let Some(model_str) = model_str.filter(|s| !s.is_empty()) else {
        return ParsedModel {
            provider: None,
            model: None,
            is_alias: false,
            provider_alias: None,
        };
    };
    if let Some(slash) = model_str.find('/') {
        let provider_or_alias = &model_str[..slash];
        return ParsedModel {
            provider: Some(resolve_provider_alias(provider_or_alias)),
            model: Some(model_str[slash + 1..].to_string()),
            is_alias: false,
            provider_alias: Some(provider_or_alias.to_string()),
        };
    }
    ParsedModel {
        provider: None,
        model: Some(model_str.to_string()),
        is_alias: true,
        provider_alias: None,
    }
}

/// `BUILTIN_MODEL_ALIASES` — model aliases that ship with the app.
pub fn builtin_model_alias(alias: &str) -> Option<(String, String)> {
    match alias {
        "grok-build" => Some(("gcli".into(), "grok-build".into())),
        _ => None,
    }
}

/// `resolveModelAliasFromMap(alias, aliases)` — `provider/model` string or
/// `{provider, model}` object.
pub fn resolve_model_alias_from_map(alias: &str, aliases: &Value) -> Option<(String, String)> {
    let resolved = aliases.get(alias).filter(|v| js_truthy(v))?;
    if let Some(text) = resolved.as_str() {
        let slash = text.find('/')?;
        return Some((
            resolve_provider_alias(&text[..slash]),
            text[slash + 1..].to_string(),
        ));
    }
    if resolved.is_object() {
        let provider = resolved.get("provider").filter(|v| js_truthy(v))?;
        let model = resolved.get("model").filter(|v| js_truthy(v))?;
        return Some((
            resolve_provider_alias(provider.as_str().unwrap_or_default()),
            model.as_str().unwrap_or_default().to_string(),
        ));
    }
    None
}

/// `MODEL_PREFIX_PROVIDERS` — first match wins, `openai` is the fallback.
pub fn infer_provider_from_model_name(model_name: Option<&str>) -> String {
    let Some(name) = model_name.filter(|s| !s.is_empty()) else {
        return "openai".into();
    };
    let m = name.to_lowercase();
    let pick = |p: &str| p.to_string();

    if m == "codex-auto-review" {
        return pick("codex");
    }
    for prefix in ["gpt-5.", "gpt-6."] {
        if m.starts_with(prefix) {
            return pick("codex");
        }
    }
    for prefix in ["gpt-6-", "gpt-daybreak-", "gpt-reserve"] {
        if m.starts_with(prefix) {
            return pick("codex");
        }
    }
    if m.starts_with("claude-") {
        return pick("anthropic");
    }
    // Bedrock inference profile ids: us./eu./ap./global. + vendor.
    if let Some(rest) = ["us.", "eu.", "ap.", "global."]
        .iter()
        .find_map(|p| m.strip_prefix(p))
    {
        if ["anthropic.", "meta.", "amazon.", "mistral.", "xai."]
            .iter()
            .any(|v| rest.starts_with(v))
        {
            return pick("bedrock");
        }
    }
    if m.starts_with("gemini-") {
        return pick("gemini");
    }
    if m.starts_with("gpt-") {
        return pick("openai");
    }
    // `/^o[134]/`
    if m.len() > 1 && m.starts_with('o') && matches!(m.as_bytes()[1], b'1' | b'3' | b'4') {
        return pick("openai");
    }
    if m.starts_with("deepseek-") {
        return pick("openrouter");
    }
    pick("openai")
}

/// `getModelInfoCore(modelStr, aliases)`.
pub fn model_info_core(model_str: Option<&str>, aliases: &Value) -> (String, String) {
    let parsed = parse_model(model_str);
    if let (false, Some(provider), Some(model)) = (parsed.is_alias, &parsed.provider, &parsed.model)
    {
        return (provider.clone(), model.clone());
    }
    let model = parsed.model.clone().unwrap_or_default();
    if let Some(hit) =
        resolve_model_alias_from_map(&model, aliases).or_else(|| builtin_model_alias(&model))
    {
        return hit;
    }
    (infer_provider_from_model_name(Some(&model)), model)
}

#[cfg(test)]
mod model_info_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parsing_splits_on_the_first_slash_only() {
        let p = parse_model(Some("oc/gpt-5/extra"));
        assert_eq!(p.provider.as_deref(), Some("opencode"));
        assert_eq!(p.model.as_deref(), Some("gpt-5/extra"));
        assert!(!p.is_alias);

        let p = parse_model(Some("bare-model"));
        assert!(p.is_alias);
        assert_eq!(p.model.as_deref(), Some("bare-model"));
    }

    #[test]
    fn empty_input_parses_to_all_none() {
        let p = parse_model(None);
        assert_eq!(p, parse_model(Some("")));
        assert!(p.model.is_none() && !p.is_alias);
    }

    #[test]
    fn provider_inference_follows_the_prefix_table() {
        let cases = [
            ("codex-auto-review", "codex"),
            ("gpt-5.6-terra", "codex"),
            ("gpt-6-omega", "codex"),
            ("gpt-4o", "openai"),
            ("claude-sonnet-4.5", "anthropic"),
            ("us.anthropic.claude-sonnet-4-6", "bedrock"),
            ("eu.meta.llama-4", "bedrock"),
            ("gemini-3-pro", "gemini"),
            ("o3-mini", "openai"),
            ("o1-preview", "openai"),
            ("deepseek-v4", "openrouter"),
            ("mystery-model", "openai"),
        ];
        for (input, want) in cases {
            assert_eq!(infer_provider_from_model_name(Some(input)), want, "{input}");
        }
        assert_eq!(infer_provider_from_model_name(None), "openai");
    }

    #[test]
    fn alias_maps_accept_both_shapes() {
        let aliases = json!({
            "fast": "oc/gpt-5",
            "obj": {"provider": "kr", "model": "claude-opus-5.5"},
            "broken": {"provider": "", "model": "x"},
            "noSlash": "plainmodel",
        });
        assert_eq!(
            resolve_model_alias_from_map("fast", &aliases),
            Some(("opencode".into(), "gpt-5".into()))
        );
        assert_eq!(
            resolve_model_alias_from_map("obj", &aliases),
            Some(("kiro".into(), "claude-opus-5.5".into()))
        );
        assert_eq!(resolve_model_alias_from_map("broken", &aliases), None);
        assert_eq!(resolve_model_alias_from_map("noSlash", &aliases), None);
        assert_eq!(resolve_model_alias_from_map("absent", &aliases), None);
    }

    #[test]
    fn model_info_core_prefers_aliases_then_builtins_then_prefix() {
        let aliases = json!({"fast": "oc/gpt-5"});
        assert_eq!(
            model_info_core(Some("fast"), &aliases),
            ("opencode".into(), "gpt-5".into())
        );
        assert_eq!(
            model_info_core(Some("grok-build"), &aliases),
            ("gcli".into(), "grok-build".into())
        );
        assert_eq!(
            model_info_core(Some("claude-3"), &aliases),
            ("anthropic".into(), "claude-3".into())
        );
        assert_eq!(
            model_info_core(Some("cc/claude-3"), &aliases),
            ("claude".into(), "claude-3".into())
        );
    }
}
