//! `DefaultExecutor.buildUrl` (`open-sse/executors/default.js:174-206`) plus the
//! `getBaseUrls`/`getFallbackCount` helpers of `base.js`.
//!
//! `None` stands for the JS `undefined` return (a provider entry with no
//! `baseUrl`); the `{accountId}` branch returns `Err` with the source's message
//! text.

use crate::{
    field, js_truthy, token_of, ExecutorConfig, ANTHROPIC_COMPAT_BASE, OPENAI_COMPAT_BASE,
};
use serde_json::Value;

/// `resolveOpenAICompatibleApiType(provider, credentials)`.
fn resolve_openai_compatible_api_type(provider: &str, credentials: &Value) -> &'static str {
    let stored = credentials
        .get("providerSpecificData")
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

/// `baseUrl.replace(/\/$/, "")` — exactly one trailing slash.
fn strip_one_trailing_slash(s: &str) -> &str {
    s.strip_suffix('/').unwrap_or(s)
}

/// Strip a trailing `(level)` thinking suffix (`/\([^()]+\)\s*$/`) and trim.
pub fn opencode_base_model(model: &str) -> &str {
    let trimmed = model.trim_end();
    if let Some(without_close) = trimmed.strip_suffix(')') {
        if let Some(open) = without_close.rfind('(') {
            if open + 1 < without_close.len() && !without_close[open + 1..].contains('(') {
                return without_close[..open].trim();
            }
        }
    }
    model.trim()
}

pub fn is_opencode_responses_model(model: &str) -> bool {
    let base = opencode_base_model(model);
    matches!(
        base,
        "muse-spark-1.2-contributor-free" | "muse-spark-1.3-contributor-free"
    ) || model_helpers_core::is_muse_spark_model(&Value::String(base.to_string()))
}

pub fn is_opencode_messages_model(model: &str) -> bool {
    opencode_base_model(model) == "union-alpha"
}

/// `this.config.baseUrls || (this.config.baseUrl ? [this.config.baseUrl] : [])`.
pub fn get_base_urls(exec: &ExecutorConfig) -> Vec<String> {
    if let Some(Value::Array(items)) = exec.config().get("baseUrls") {
        if js_truthy(exec.config().get("baseUrls").unwrap_or(&Value::Null)) {
            return items
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
        }
    }
    match exec.config().get("baseUrl").and_then(Value::as_str) {
        Some(url) if !url.is_empty() => vec![url.to_string()],
        _ => Vec::new(),
    }
}

/// `this.getBaseUrls().length || 1`.
pub fn get_fallback_count(exec: &ExecutorConfig) -> usize {
    let len = get_base_urls(exec).len();
    if len == 0 {
        1
    } else {
        len
    }
}

/// The pieces of `new URL(text)` this crate reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    /// Scheme including the colon, as Node reports it (`"https:"`).
    pub protocol: String,
    /// Lower-cased host without userinfo or port.
    pub hostname: String,
    /// Path starting at `/` (Node reports `"/"` when the URL has none),
    /// without query or fragment.
    pub pathname: String,
}

/// A small `new URL(...)` for absolute URLs — no dependency on a URL crate.
///
/// `None` is the JS `throw` (a relative or malformed URL). Node lower-cases the
/// host; the path is kept percent-encoded, which is what `pathname` yields.
pub fn parse_absolute_url(raw: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = raw.split_once("://")?;
    if scheme.is_empty() {
        return None;
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    // userinfo
    let host_port = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    // port (Node drops it from `hostname`)
    let host = match host_port.rfind(':') {
        Some(colon) if !host_port[colon + 1..].is_empty() => &host_port[..colon],
        Some(colon) => &host_port[..colon],
        None => host_port,
    };
    if host.is_empty() {
        return None;
    }
    let tail = &rest[authority_end..];
    let path_end = tail.find(['?', '#']).unwrap_or(tail.len());
    let path = &tail[..path_end];
    let pathname = if path.is_empty() { "/" } else { path };
    Some(ParsedUrl {
        protocol: format!("{scheme}:"),
        hostname: host.to_ascii_lowercase(),
        pathname: pathname.to_string(),
    })
}

/// `buildUrl(model, stream, urlIndex, credentials)`.
///
/// `urlIndex` is unused by the source's override (fallback URLs are `base.js`'s
/// concern); it is kept for call-site parity.
pub fn build_url(
    exec: &ExecutorConfig,
    model: &str,
    stream: bool,
    url_index: usize,
    credentials: &Value,
) -> Result<Option<String>, String> {
    let _ = url_index;
    let provider = exec.provider();

    // `executors/opencode.js` overrides `buildUrl` outright: every lane lives
    // under `/inference/v1/*` (the free tier moved off `/zen/v1`, which now
    // answers 403 FreeTierError), and the endpoint follows the model family.
    // Checked first because the override replaces the whole default method.
    if provider == "opencode" || provider == "oc" {
        let base = exec
            .config()
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("https://opencode.ai");
        let endpoint = if is_opencode_responses_model(model) {
            "/inference/v1/responses"
        } else if is_opencode_messages_model(model) {
            "/inference/v1/messages"
        } else {
            "/inference/v1/chat/completions"
        };
        return Ok(Some(format!(
            "{}{endpoint}",
            strip_one_trailing_slash(base)
        )));
    }

    // Xiaomi MiMo account route (`executors/xiaomi-mimo.js`): account-route
    // models resolve the account-service URL before the default path.
    if provider == "xiaomi-mimo" {
        let bare = match model.find('/') {
            Some(i) => &model[i + 1..],
            None => model,
        };
        if matches!(
            bare,
            "mimo-v2.6-pro" | "mimo-v2.6-flash" | "mimo-v2.6-pro-ultraspeed"
        ) && (credentials
            .get("__mimoAccountCookie")
            .is_some_and(|v| !v.is_null())
            || credentials
                .pointer("/providerSpecificData/mimoPassToken")
                .is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty())))
        {
            let base = credentials
                .pointer("/providerSpecificData/region")
                .and_then(Value::as_str)
                .map(|r| match r {
                    "cn" => "https://mimo-server-cn.xiaomimimo.com",
                    "ams" => "https://mimo-server-ams.xiaomimimo.com",
                    "ru" => "https://mimo-server-ru.xiaomimimo.com",
                    "in" => "https://mimo-server-in.xiaomimimo.com",
                    _ => "https://mimo-server-sgp.xiaomimimo.com",
                })
                .unwrap_or("https://mimo-server-sgp.xiaomimimo.com");
            return Ok(Some(format!("{base}/api/route/chat/completions")));
        }
    }

    // Runtime transport (multi-endpoint providers).
    let rt = field(credentials, "runtimeTransport");
    if js_truthy(rt) {
        if let Some(base) = rt
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Ok(Some(match rt.get("urlSuffix").and_then(Value::as_str) {
                Some(suffix) if !suffix.is_empty() => format!("{base}{suffix}"),
                _ => base.to_string(),
            }));
        }
    }

    let provider_data_base = credentials
        .get("providerSpecificData")
        .and_then(|d| d.get("baseUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    if provider.starts_with("openai-compatible-") {
        let base = provider_data_base.unwrap_or(OPENAI_COMPAT_BASE);
        let normalized = strip_one_trailing_slash(base);
        let path = if resolve_openai_compatible_api_type(provider, credentials) == "responses" {
            "/responses"
        } else {
            "/chat/completions"
        };
        return Ok(Some(format!("{normalized}{path}")));
    }

    if provider.starts_with("anthropic-compatible-") {
        let base = provider_data_base.unwrap_or(ANTHROPIC_COMPAT_BASE);
        let normalized = strip_one_trailing_slash(base);
        return Ok(Some(format!("{normalized}/messages")));
    }

    let format = exec.config().get("format").and_then(Value::as_str);
    let base_url = exec.config().get("baseUrl").and_then(Value::as_str);

    if format == Some("gemini") {
        let base = base_url.unwrap_or("");
        let suffix = if stream {
            "streamGenerateContent?alt=sse"
        } else {
            "generateContent"
        };
        return Ok(Some(format!("{base}/{model}:{suffix}")));
    }

    if let Some(suffix) = exec.config().get("urlSuffix").and_then(Value::as_str) {
        if !suffix.is_empty() {
            return Ok(Some(format!("{}{suffix}", base_url.unwrap_or(""))));
        }
    }

    let url = match base_url {
        Some(u) => u,
        None => return Ok(None),
    };
    if url.contains("{accountId}") {
        let account_id = credentials
            .get("providerSpecificData")
            .and_then(|d| d.get("accountId"));
        let Some(account_id) = account_id.filter(|v| js_truthy(v)) else {
            return Err(format!(
                "{provider} requires accountId in providerSpecificData"
            ));
        };
        let token = token_of(account_id).unwrap_or_default();
        return Ok(Some(url.replacen("{accountId}", &token, 1)));
    }
    Ok(Some(url.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutorConfig;
    use serde_json::json;

    fn url_of(provider: &str, model: &str, stream: bool, credentials: &Value) -> String {
        build_url(
            &ExecutorConfig::new(provider),
            model,
            stream,
            0,
            credentials,
        )
        .expect("no accountId error")
        .expect("baseUrl present")
    }

    #[test]
    fn plain_openai_provider_uses_its_base_url() {
        assert_eq!(
            url_of("openai", "gpt-5", true, &json!({})),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn claude_appends_its_registry_url_suffix() {
        assert_eq!(
            url_of("claude", "claude-sonnet-4", true, &json!({})),
            "https://api.anthropic.com/v1/messages?beta=true"
        );
    }

    #[test]
    fn gemini_path_depends_on_stream() {
        assert_eq!(
            url_of("gemini", "gemini-2.5-pro", true, &json!({})),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            url_of("gemini", "gemini-2.5-pro", false, &json!({})),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:generateContent"
        );
    }

    #[test]
    fn openai_compatible_uses_credential_base_url_and_strips_one_slash() {
        let creds = json!({"providerSpecificData": {"baseUrl": "https://mine.example/v1/"}});
        assert_eq!(
            url_of("openai-compatible-x", "m", true, &creds),
            "https://mine.example/v1/chat/completions"
        );
        // No baseUrl → the shared default.
        assert_eq!(
            url_of("openai-compatible-x", "m", true, &json!({})),
            "https://api.openai.com/v1/chat/completions"
        );
        // apiType responses, from the node id and from providerSpecificData.
        assert_eq!(
            url_of("openai-compatible-responses-abc", "m", true, &json!({})),
            "https://api.openai.com/v1/responses"
        );
        assert_eq!(
            url_of(
                "openai-compatible-x",
                "m",
                true,
                &json!({"providerSpecificData": {"apiType": "responses"}})
            ),
            "https://api.openai.com/v1/responses"
        );
    }

    #[test]
    fn anthropic_compatible_ends_in_messages() {
        assert_eq!(
            url_of("anthropic-compatible-y", "m", true, &json!({})),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            url_of(
                "anthropic-compatible-y",
                "m",
                true,
                &json!({"providerSpecificData": {"baseUrl": "https://gw.example/v1/"}})
            ),
            "https://gw.example/v1/messages"
        );
    }

    #[test]
    fn runtime_transport_wins_over_everything() {
        let creds = json!({
            "runtimeTransport": {"baseUrl": "https://rt.example/x", "urlSuffix": "?sse"},
            "providerSpecificData": {"baseUrl": "https://ignored.example"}
        });
        assert_eq!(
            url_of("openai-compatible-x", "m", true, &creds),
            "https://rt.example/x?sse"
        );
        let creds = json!({"runtimeTransport": {"baseUrl": "https://rt.example/x"}});
        assert_eq!(url_of("claude", "m", true, &creds), "https://rt.example/x");
    }

    #[test]
    fn account_id_is_substituted_and_its_absence_throws() {
        let exec = ExecutorConfig::new("cloudflare-ai");
        let creds = json!({"providerSpecificData": {"accountId": "abc123"}});
        assert_eq!(
            build_url(&exec, "m", true, 0, &creds).unwrap().unwrap(),
            "https://api.cloudflare.com/client/v4/accounts/abc123/ai/v1/chat/completions"
        );
        assert_eq!(
            build_url(&exec, "m", true, 0, &json!({})),
            Err("cloudflare-ai requires accountId in providerSpecificData".to_string())
        );
    }

    #[test]
    fn base_urls_and_fallback_count_follow_base_js() {
        let kiro = ExecutorConfig::new("kiro");
        assert_eq!(get_base_urls(&kiro).len(), 3);
        assert_eq!(get_fallback_count(&kiro), 3);
        let openai = ExecutorConfig::new("openai");
        assert_eq!(get_fallback_count(&openai), 1);
        let bare = ExecutorConfig::from_config("bare", json!({"format": "openai"}));
        assert!(get_base_urls(&bare).is_empty());
        assert_eq!(get_fallback_count(&bare), 1);
    }

    #[test]
    fn url_parser_matches_the_pieces_we_read() {
        let u = parse_absolute_url("https://inference-api.nousresearch.com/v1/chat/completions")
            .unwrap();
        assert_eq!(u.protocol, "https:");
        assert_eq!(u.hostname, "inference-api.nousresearch.com");
        assert_eq!(u.pathname, "/v1/chat/completions");

        let u = parse_absolute_url("HTTPS://User:pw@API.Example.COM:8443?x=1").unwrap();
        assert_eq!(u.protocol, "HTTPS:");
        assert_eq!(u.hostname, "api.example.com");
        assert_eq!(u.pathname, "/");

        assert!(parse_absolute_url("not a url").is_none());
    }

    /// `executors/opencode.js#buildUrl` — the endpoint follows the model family
    /// and never falls back to the bare `baseUrl`.
    #[test]
    fn opencode_routes_each_model_family_to_its_inference_endpoint() {
        let base = "https://opencode.ai";
        assert_eq!(
            url_of("opencode", "big-pickle", true, &json!({})),
            format!("{base}/inference/v1/chat/completions")
        );
        assert_eq!(
            url_of("opencode", "jev-1.13-free", true, &json!({})),
            format!("{base}/inference/v1/chat/completions")
        );
        // Responses lane: the declared pair plus every muse-spark id.
        assert_eq!(
            url_of(
                "opencode",
                "muse-spark-1.2-contributor-free",
                true,
                &json!({})
            ),
            format!("{base}/inference/v1/responses")
        );
        assert_eq!(
            url_of(
                "opencode",
                "muse-spark-1.3-contributor(high)",
                true,
                &json!({})
            ),
            format!("{base}/inference/v1/responses")
        );
        // Messages lane.
        assert_eq!(
            url_of("opencode", "union-alpha", true, &json!({})),
            format!("{base}/inference/v1/messages")
        );
    }

    #[test]
    fn opencode_base_model_strips_one_trailing_paren_suffix() {
        assert_eq!(opencode_base_model("claude-3(high)"), "claude-3");
        assert_eq!(opencode_base_model("m(a)(b)"), "m(a)");
        assert_eq!(opencode_base_model("  plain  "), "plain");
        assert_eq!(opencode_base_model("bare()"), "bare()");
        assert!(is_opencode_messages_model("union-alpha (max)"));
        assert!(!is_opencode_responses_model("union-alpha"));
    }
}
