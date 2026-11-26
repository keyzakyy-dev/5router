//! Port of the pure half of `open-sse/services/kiroModels.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `stripSyntheticSuffixes(id)` | [`strip_synthetic_suffixes`] |
//! | `regionFromProfileArn(arn)` | [`region_from_profile_arn`] |
//! | `buildVariants(upstream, displayName)` | [`build_variants`] |
//! | `formatDisplayName(name, id, rate)` | [`format_display_name`] |
//! | `cacheKey(credentials)` | [`cache_key`] |
//! | `buildKiroFingerprintHeaders(credentials)` | [`build_kiro_fingerprint_headers`] |
//! | the `ListAvailableModels` URL | [`catalog_url`] |
//! | the expansion loop in `resolveKiroModels` | [`expand_catalog`] |
//!
//! **Not ported:** `resolveKiroModels` / `invalidateKiroModelCache` /
//! `clearKiroModelCache` / `fetchKiroCatalogRaw` — the fetch, the 401 refresh
//! and the cache are transport and state, which is Fase 4. `expand_catalog` is
//! the pure loop the caller runs *after* a successful fetch.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use config_core::kiro_client::{
    KIRO_AGENT_OS, KIRO_AGENT_OS_VERSION, KIRO_IDE_VERSION, KIRO_NODE_VERSION, KIRO_SDK_RUNTIME,
    KIRO_SDK_VERSION,
};

/// `DEFAULT_REGION`.
pub const DEFAULT_REGION: &str = "us-east-1";

/// `stripSyntheticSuffixes(id)` — remove a trailing `-agentic`, then a trailing
/// `-thinking`, in that order, each at most once.
pub fn strip_synthetic_suffixes(id: &str) -> String {
    let mut out = id;
    if let Some(rest) = out.strip_suffix("-agentic") {
        out = rest;
    }
    if let Some(rest) = out.strip_suffix("-thinking") {
        out = rest;
    }
    out.to_string()
}

/// `regionFromProfileArn(profileArn)`.
///
/// A non-string or empty ARN, or a segment list shorter than four, yields
/// [`DEFAULT_REGION`]. Segment 3 is returned when non-empty.
pub fn region_from_profile_arn(profile_arn: Option<&Value>) -> String {
    let Some(Value::String(arn)) = profile_arn else {
        return DEFAULT_REGION.to_string();
    };
    let parts: Vec<&str> = arn.split(':').collect();
    match parts.get(3) {
        Some(region) if parts.len() >= 4 && !region.is_empty() => (*region).to_string(),
        _ => DEFAULT_REGION.to_string(),
    }
}

/// One synthetic 9router variant.
fn variant(id: String, name: String, thinking: bool, agentic: bool) -> Value {
    let mut caps = Map::new();
    caps.insert("thinking".into(), json!(thinking));
    caps.insert("agentic".into(), json!(agentic));
    let mut out = Map::new();
    out.insert("id".into(), json!(id));
    out.insert("name".into(), json!(name));
    out.insert("capabilities".into(), Value::Object(caps));
    Value::Object(out)
}

/// `buildVariants(upstream, displayName)`.
///
/// The upstream id is stripped first, so `m-agentic` and `m` produce the same
/// set. `auto` gets only the base and `-thinking` variants: Kiro picks the
/// model server-side, so the chunked-write `-agentic` prompt is meaningless.
pub fn build_variants(upstream: &str, display_name: Option<&str>) -> Vec<Value> {
    let safe = strip_synthetic_suffixes(upstream);
    let display = match display_name {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => format!("Kiro {safe}"),
    };
    let is_auto = safe == "auto";

    let mut variants = vec![
        variant(safe.clone(), display.clone(), false, false),
        variant(
            format!("{safe}-thinking"),
            format!("{display} (Thinking)"),
            true,
            false,
        ),
    ];
    if !is_auto {
        variants.push(variant(
            format!("{safe}-agentic"),
            format!("{display} (Agentic)"),
            false,
            true,
        ));
        variants.push(variant(
            format!("{safe}-thinking-agentic"),
            format!("{display} (Thinking + Agentic)"),
            true,
            true,
        ));
    }
    variants
}

/// `formatDisplayName(modelName, modelId, rateMultiplier)`.
///
/// `base` falls through name, id, the literal `"Kiro"` and is trimmed. The
/// multiplier is dropped when `Number(rate)` is non-finite, within `1e-9` of
/// `1.0`, or `<= 0`; otherwise it is `toFixed(1)` with any `,` replaced by `.`
/// (the source's locale guard).
pub fn format_display_name(
    model_name: Option<&Value>,
    model_id: Option<&Value>,
    rate: Option<&Value>,
) -> String {
    let base = js_or_string(model_name)
        .or_else(|| js_or_string(model_id))
        .unwrap_or_else(|| "Kiro".to_string());
    let base = base.trim();

    // `Number(undefined)` is NaN, so a missing value never adds a multiplier.
    let rate = rate.map(js_number_core::js_to_number).unwrap_or(f64::NAN);
    if !rate.is_finite() || (rate - 1.0).abs() < 1e-9 || rate <= 0.0 {
        return format!("Kiro {base}");
    }
    let rate_str = js_number_core::js_to_fixed(rate, 1).replace(',', ".");
    format!("Kiro {base} ({rate_str}x credit)")
}

/// `value` as a JS string when it is truthy, else `None` — the `a || b` chain.
fn js_or_string(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if !js_truthy(value) {
        return None;
    }
    Some(match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::Bool(b) => b.to_string(),
        _ => return None,
    })
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The credential fields the helpers read.
#[derive(Default)]
pub struct KiroCredentials<'a> {
    pub access_token: Option<&'a Value>,
    pub refresh_token: Option<&'a Value>,
    pub profile_arn: Option<&'a Value>,
    pub client_id: Option<&'a Value>,
}

impl<'a> KiroCredentials<'a> {
    /// Read the fields from a credential object (`credentials.providerSpecificData`).
    pub fn from_value(credentials: &'a Value) -> Self {
        let psd = credentials.get("providerSpecificData");
        Self {
            access_token: credentials.get("accessToken"),
            refresh_token: credentials.get("refreshToken"),
            profile_arn: psd.and_then(|p| p.get("profileArn")),
            client_id: psd.and_then(|p| p.get("clientId")),
        }
    }
}

/// `cacheKey(credentials)` — sha256 of `kiro:<seed>`, hex.
///
/// The seed is `profileArn || clientId || refreshToken || accessToken ||
/// "anonymous"`, i.e. the first **truthy** one. A truthy non-string is
/// `String(seed)`-ed by `update(\`kiro:${seed}\`)`.
pub fn cache_key(credentials: &KiroCredentials<'_>) -> String {
    let seed = [
        credentials.profile_arn,
        credentials.client_id,
        credentials.refresh_token,
        credentials.access_token,
    ]
    .into_iter()
    .flatten()
    .find(|value| js_truthy(value))
    .map(|value| match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::Bool(b) => b.to_string(),
        Value::Array(_) | Value::Object(_) => "[object Object]".to_string(),
        Value::Null => "null".to_string(),
    })
    .unwrap_or_else(|| "anonymous".to_string());
    let mut hasher = Sha256::new();
    hasher.update(format!("kiro:{seed}").as_bytes());
    hex::encode(hasher.finalize())
}

/// `buildKiroFingerprintHeaders(credentials)`.
///
/// `invocation_id` is the source's `uuidv4()`, passed in so the output is
/// deterministic. Header order is the source's insertion order.
pub fn build_kiro_fingerprint_headers(
    credentials: &KiroCredentials<'_>,
    invocation_id: &str,
) -> Vec<(&'static str, String)> {
    let (user_agent, amz_user_agent) = identity_headers(credentials);
    vec![
        ("User-Agent", user_agent),
        ("x-amz-user-agent", amz_user_agent),
        ("x-amzn-kiro-agent-mode", "vibe".to_string()),
        ("x-amzn-codewhisperer-optout", "true".to_string()),
        ("amz-sdk-request", "attempt=1; max=1".to_string()),
        ("amz-sdk-invocation-id", invocation_id.to_string()),
        ("Accept", "application/json".to_string()),
    ]
}

/// `buildKiroIdentityHeaders(credentials, "runtime")` from
/// `open-sse/shared/kiroIdentity.js`.
///
/// The seed is `clientId || refreshToken || profileArn || apiKey ||
/// accessToken || "kiro-anonymous"`; the machine id is its sha256 hex, so the
/// rotated access token never reaches the header.
fn identity_headers(credentials: &KiroCredentials<'_>) -> (String, String) {
    let seed = [
        credentials.client_id,
        credentials.refresh_token,
        credentials.profile_arn,
        credentials.access_token,
    ]
    .into_iter()
    .flatten()
    .find(|value| js_truthy(value))
    .map(|value| match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::Bool(b) => b.to_string(),
        _ => "[object Object]".to_string(),
    })
    .unwrap_or_else(|| "kiro-anonymous".to_string());
    let machine_id = hex::encode(Sha256::digest(seed.as_bytes()));
    let identity = format!("KiroIDE-{KIRO_IDE_VERSION}-{machine_id}");
    let client = &KIRO_SDK_RUNTIME;
    let user_agent = format!(
        "aws-sdk-js/{KIRO_SDK_VERSION} ua/2.1 os/{KIRO_AGENT_OS}#{KIRO_AGENT_OS_VERSION} \
         lang/js md/nodejs#{KIRO_NODE_VERSION} api/{}#{KIRO_SDK_VERSION} m/{} {identity}",
        client.api, client.metrics
    );
    (
        user_agent,
        format!("aws-sdk-js/{KIRO_SDK_VERSION} {identity}"),
    )
}

/// The `ListAvailableModels` URL for a profile ARN.
///
/// `new URLSearchParams()` serialises with `application/x-www-form-urlencoded`:
/// only letters, digits and `*-._` survive, everything else is `%XX` with a
/// space as `+`. The ARN is only added when truthy.
pub fn catalog_url(profile_arn: Option<&Value>) -> String {
    let region = region_from_profile_arn(profile_arn);
    let mut query = String::from("origin=AI_EDITOR");
    if let Some(Value::String(arn)) = profile_arn {
        if !arn.is_empty() {
            query.push_str("&profileArn=");
            query.push_str(&url_search_params_encode(arn));
        }
    } else if let Some(value) = profile_arn.filter(|v| js_truthy(v)) {
        let text = match value {
            Value::Number(n) => js_number_core::js_number_to_string(n),
            Value::Bool(b) => b.to_string(),
            _ => String::new(),
        };
        query.push_str("&profileArn=");
        query.push_str(&url_search_params_encode(&text));
    }
    format!("https://q.{region}.amazonaws.com/ListAvailableModels?{query}")
}

/// `URLSearchParams.prototype.toString` escaping for one value.
fn url_search_params_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(*byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The expansion loop in `resolveKiroModels`.
///
/// Every entry that is an object with a truthy `modelId` (or `id`) becomes up to
/// four 9router variants carrying `contextLength` (`Number(tokenLimits
/// .maxInputTokens) || 200000`), `rateMultiplier` (`Number(rate)` when finite,
/// else `1.0`), `upstreamModelId` and `description` (string or `""`).
pub fn expand_catalog(raw: &Value) -> Vec<Value> {
    let mut expanded = Vec::new();
    // `fetchKiroCatalogRaw` only ever hands over an array; anything else is
    // treated as an empty catalog (`Array.isArray(data?.models) ? … : []`).
    let Some(entries) = raw.as_array() else {
        return expanded;
    };
    for entry in entries {
        let Value::Object(map) = entry else { continue };
        let upstream = map
            .get("modelId")
            .filter(|v| js_truthy(v))
            .or_else(|| map.get("id").filter(|v| js_truthy(v)));
        let Some(upstream) = upstream else { continue };
        let upstream_id = match upstream {
            Value::String(s) => s.clone(),
            Value::Number(n) => js_number_core::js_number_to_string(n),
            other => js_number_core::js_string(other),
        };

        let display = format_display_name(
            map.get("modelName"),
            Some(upstream),
            map.get("rateMultiplier"),
        );
        // `Number(x) || 200000`: 0 and NaN fall back, everything else is kept.
        let ctx = map
            .get("tokenLimits")
            .and_then(|limits| limits.get("maxInputTokens"))
            .map(js_number_core::js_to_number)
            .filter(|value| !value.is_nan() && *value != 0.0);
        let ctx = match ctx {
            Some(value) => js_number_to_json(value),
            None => json!(200_000),
        };
        let rate = map
            .get("rateMultiplier")
            .map(js_number_core::js_to_number)
            .filter(|v| v.is_finite())
            .unwrap_or(1.0);
        let description = map
            .get("description")
            .filter(|v| js_truthy(v))
            .cloned()
            .unwrap_or_else(|| json!(""));

        for variant in build_variants(&upstream_id, Some(&display)) {
            let Value::Object(mut fields) = variant else {
                continue;
            };
            fields.insert("contextLength".into(), ctx.clone());
            fields.insert("rateMultiplier".into(), js_number_to_json(rate));
            fields.insert("upstreamModelId".into(), json!(upstream_id));
            fields.insert("description".into(), description.clone());
            expanded.push(Value::Object(fields));
        }
    }
    expanded
}

/// An f64 as a JSON number, keeping an integral value as an integer so the
/// emitted JSON matches `JSON.stringify`.
fn js_number_to_json(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        json!(value as i64)
    } else if let Some(number) = serde_json::Number::from_f64(value) {
        Value::Number(number)
    } else {
        Value::Null
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Value {
        json!(s)
    }

    #[test]
    fn strips_suffixes_in_the_source_order() {
        assert_eq!(strip_synthetic_suffixes("auto"), "auto");
        assert_eq!(strip_synthetic_suffixes("x-agentic"), "x");
        assert_eq!(strip_synthetic_suffixes("x-thinking"), "x");
        assert_eq!(strip_synthetic_suffixes("x-thinking-agentic"), "x");
        // Only `-agentic` is stripped first, so the leftover `-thinking` stays.
        assert_eq!(strip_synthetic_suffixes("x-agentic-thinking"), "x-agentic");
        assert_eq!(strip_synthetic_suffixes("-agentic"), "");
        assert_eq!(strip_synthetic_suffixes("-thinking"), "");
        assert_eq!(strip_synthetic_suffixes(""), "");
        assert_eq!(strip_synthetic_suffixes("-agentic-thinking"), "-agentic");
    }

    #[test]
    fn region_comes_from_the_fourth_segment() {
        assert_eq!(region_from_profile_arn(None), "us-east-1");
        assert_eq!(region_from_profile_arn(Some(&json!(5))), "us-east-1");
        assert_eq!(region_from_profile_arn(Some(&json!(""))), "us-east-1");
        assert_eq!(
            region_from_profile_arn(Some(&json!("not-an-arn"))),
            "us-east-1"
        );
        assert_eq!(
            region_from_profile_arn(Some(&v("arn:aws:codewhisperer:us-east-1:123:profile/A"))),
            "us-east-1"
        );
        assert_eq!(region_from_profile_arn(Some(&json!("a:b:c:d"))), "d");
        assert_eq!(region_from_profile_arn(Some(&json!("a:b:c:"))), "us-east-1");
        assert_eq!(
            region_from_profile_arn(Some(&v("arn:aws:codewhisperer:eu-central-1:1:profile/x"))),
            "eu-central-1"
        );
    }

    #[test]
    fn auto_skips_the_agentic_variants() {
        let variants = build_variants("auto", Some("Auto"));
        assert_eq!(variants.len(), 2);
        assert_eq!(variants[0]["id"], json!("auto"));
        assert_eq!(variants[1]["id"], json!("auto-thinking"));
        assert_eq!(variants[1]["name"], json!("Auto (Thinking)"));
    }

    #[test]
    fn a_regular_model_gets_four_variants() {
        let variants = build_variants("claude-4.5", Some("Claude 4.5"));
        assert_eq!(variants.len(), 4);
        assert_eq!(variants[3]["id"], json!("claude-4.5-thinking-agentic"));
        assert_eq!(
            variants[3]["name"],
            json!("Claude 4.5 (Thinking + Agentic)")
        );
        assert_eq!(variants[3]["capabilities"]["agentic"], json!(true));
    }

    #[test]
    fn a_missing_display_name_falls_back_to_the_id() {
        let variants = build_variants("claude-4.5", None);
        assert_eq!(variants[0]["name"], json!("Kiro claude-4.5"));
    }

    #[test]
    fn display_name_appends_a_credit_multiplier() {
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!(2.0))),
            "Kiro m (2.0x credit)"
        );
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!(1.0))),
            "Kiro m"
        );
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!(0))),
            "Kiro m"
        );
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!(-1))),
            "Kiro m"
        );
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!("abc"))),
            "Kiro m"
        );
        assert_eq!(
            format_display_name(None, Some(&v("m")), Some(&json!([2]))),
            "Kiro m (2.0x credit)"
        );
        assert_eq!(
            format_display_name(Some(&json!("  Padded  ")), Some(&v("m")), Some(&json!(1))),
            "Kiro Padded"
        );
    }

    #[test]
    fn display_name_falls_back_to_the_literal_kiro() {
        assert_eq!(format_display_name(None, None, None), "Kiro Kiro");
        assert_eq!(
            format_display_name(Some(&json!("")), Some(&v("m1")), None),
            "Kiro m1"
        );
    }

    #[test]
    fn cache_key_prefers_the_most_stable_identifier() {
        let key = |json_value: Value| cache_key(&KiroCredentials::from_value(&json_value));
        assert_eq!(
            key(json!({"providerSpecificData": {"profileArn": "arn"}})),
            "0e503be546a001daa7338ec48e75ec78f0689e4b6f0f086bdf249b9fec4f1ba4"
        );
        // An empty profile ARN is falsy, so the access token is used.
        assert_eq!(
            key(json!({"providerSpecificData": {"profileArn": ""}, "accessToken": "at"})),
            "cc5810a451c51ef820b1fc1eb9b4ab67cdeea24cf7750823fd02690329adf678"
        );
        assert_eq!(
            key(json!({})),
            "179663a07fe6360626d02daa5393a770b54dda1d76802614f91a366eb226e982"
        );
    }

    #[test]
    fn fingerprint_headers_use_the_runtime_identity() {
        let headers = build_kiro_fingerprint_headers(
            &KiroCredentials::from_value(&json!({
                "accessToken": "at",
                "providerSpecificData": {"clientId": "cid"}
            })),
            "uuid-fixed",
        );
        let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "User-Agent",
                "x-amz-user-agent",
                "x-amzn-kiro-agent-mode",
                "x-amzn-codewhisperer-optout",
                "amz-sdk-request",
                "amz-sdk-invocation-id",
                "Accept",
            ]
        );
        assert_eq!(headers[0].1, "aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererruntime#1.0.0 m/N,E KiroIDE-1.4.154-5424626b932a2ff9d191f0982447a979fddd8b4be251e924370cb66900df018e");
        assert_eq!(headers[5].1, "uuid-fixed");
        // No credential appears in the headers.
        assert!(!headers.iter().any(|(_, value)| value.contains("cid")));
    }

    #[test]
    fn catalog_url_percent_encodes_the_arn() {
        assert_eq!(
            catalog_url(None),
            "https://q.us-east-1.amazonaws.com/ListAvailableModels?origin=AI_EDITOR"
        );
        assert_eq!(
            catalog_url(Some(&v("arn:aws:codewhisperer:us-east-1:123456789012:profile/ABC"))),
            "https://q.us-east-1.amazonaws.com/ListAvailableModels?origin=AI_EDITOR&profileArn=arn%3Aaws%3Acodewhisperer%3Aus-east-1%3A123456789012%3Aprofile%2FABC"
        );
        assert_eq!(
            catalog_url(Some(&json!(5))),
            "https://q.us-east-1.amazonaws.com/ListAvailableModels?origin=AI_EDITOR&profileArn=5"
        );
    }

    #[test]
    fn expansion_skips_non_objects_and_id_less_entries() {
        assert!(expand_catalog(&json!([])).is_empty());
        assert!(expand_catalog(&json!([null, 5, "x"])).is_empty());
    }

    #[test]
    fn expansion_carries_context_and_metadata() {
        let expanded = expand_catalog(&json!([
            {"modelId": "m2", "modelName": null, "rateMultiplier": 2,
             "tokenLimits": {"maxInputTokens": 1000}}
        ]));
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded[0]["name"], json!("Kiro m2 (2.0x credit)"));
        assert_eq!(expanded[0]["contextLength"], json!(1000));
        assert_eq!(expanded[0]["rateMultiplier"], json!(2));
        assert_eq!(expanded[0]["upstreamModelId"], json!("m2"));
        assert_eq!(expanded[0]["description"], json!(""));
    }

    #[test]
    fn expansion_falls_back_to_the_id_and_defaults() {
        let expanded = expand_catalog(&json!([
            {"modelId": "", "id": "fallback-id"},
            {"modelId": 0, "id": "id-from-zero"},
        ]));
        assert_eq!(expanded.len(), 8);
        assert_eq!(expanded[0]["upstreamModelId"], json!("fallback-id"));
        assert_eq!(expanded[0]["contextLength"], json!(200_000));
        assert_eq!(expanded[4]["upstreamModelId"], json!("id-from-zero"));
    }
}
