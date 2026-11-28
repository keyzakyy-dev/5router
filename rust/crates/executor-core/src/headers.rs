//! `DefaultExecutor.buildHeaders`, `resolveAuthDescriptor`, `applyAuth`,
//! `setAuth` and the pure `HEADER_HOOKS` (`open-sse/executors/default.js:24-75,
//! 208-289`).
//!
//! Header names keep their exact JS casing: the map is a `serde_json::Map`
//! (insertion-ordered), not a `HeaderMap` (which lowercases).
//!
//! # Injected dependencies
//!
//! See the crate docs. [`RequestIds`] carries the three values the source
//! generates per request; [`HeaderEnv`] carries the process values
//! `buildKimiHeaders` / `buildClineHeaders` read.

use crate::url::parse_absolute_url;
use crate::{field, js_truthy, ExecutorConfig, ANTHROPIC_API_VERSION};
use serde_json::{Map, Value};
use std::sync::OnceLock;

/// Values the JS generates at request time.
#[derive(Debug, Clone)]
pub struct RequestIds {
    /// `randomUUID()` reused by `X-Request-ID`, `X-Conversation-Request-ID` and
    /// `X-Conversation-Message-ID`.
    pub request_id: String,
    /// The second `randomUUID()`, used for `X-Conversation-ID`.
    pub conversation_id: String,
    /// `new Date().getTimezoneOffset()` (JS convention: UTC minus local; UTC+7
    /// is `-420`).
    pub timezone_offset_seconds: i64,
    /// A pre-existing `X-Mavis-Session-Id`; generated when `None`.
    pub session_id: Option<String>,
}

/// Process-level values the header hooks interpolate.
#[derive(Debug, Clone)]
pub struct HeaderEnv {
    /// `require("../../package.json").version` — `X-Msh-Version`,
    /// `User-Agent: 5Router/<v>` and the Cline client versions.
    pub app_version: String,
    /// `process.platform` (`"linux"`, `"darwin"`, …).
    pub platform: String,
    /// `os.arch()` (`"x64"`, `"arm64"`, …).
    pub arch: String,
    /// `os.hostname()`.
    pub hostname: String,
    /// `process.version`.
    pub node_version: String,
    /// `Date.now()` — only read when a Kimi device id must be minted.
    pub now_ms: i64,
}

type Headers = Map<String, Value>;

fn as_object(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

fn set(headers: &mut Headers, key: &str, value: impl Into<Value>) {
    // `Map::insert` keeps an existing key's position, like JS assignment.
    headers.insert(key.to_string(), value.into());
}

fn get_str(headers: &Headers, key: &str) -> Option<String> {
    headers.get(key).and_then(Value::as_str).map(String::from)
}

/// `applyAuth(headers, desc, credentials)`.
pub(crate) fn apply_auth(headers: &mut Headers, desc: &Map<String, Value>, credentials: &Value) {
    let api_key = field(credentials, "apiKey");
    let access_token = field(credentials, "accessToken");

    if desc.get("combined").is_some_and(js_truthy) {
        // combined providers always set the header (legacy behavior, incl.
        // noAuth → "Bearer undefined"). A hook (`clineHeaders`) may already have
        // written `Authorization` from the same credential — the source's
        // `applyAuth` overwrites it, and so does this.
        let token = if js_truthy(api_key) {
            api_key
        } else {
            access_token
        };
        set_auth(headers, desc, token);
        if desc.get("anthropicVersion").is_some_and(js_truthy)
            && get_str(headers, "anthropic-version").is_none()
        {
            set(headers, "anthropic-version", ANTHROPIC_API_VERSION);
        }
        return;
    }

    // split apiKey/oauth: set only the matching branch (`else if` — an apiKey
    // present suppresses the oauth header, as the source does).
    if js_truthy(api_key) {
        if let Some(spec) = desc.get("apiKey").and_then(as_object) {
            set_auth(headers, spec, api_key);
        }
    } else if js_truthy(access_token) {
        if let Some(spec) = desc.get("oauth").and_then(as_object) {
            set_auth(headers, spec, access_token);
        }
    }
    if desc.get("anthropicVersion").is_some_and(js_truthy)
        && get_str(headers, "anthropic-version").is_none()
    {
        set(headers, "anthropic-version", ANTHROPIC_API_VERSION);
    }
}

/// `setAuth(headers, spec, token)` — `bearer` prefixes, every other scheme
/// writes the token verbatim. A falsy token still writes (`"Bearer undefined"`,
/// `"undefined"` raw) because JS does.
fn set_auth(headers: &mut Headers, spec: &Map<String, Value>, token: &Value) {
    let Some(header) = spec.get("header").and_then(Value::as_str) else {
        return;
    };
    let is_bearer = spec.get("scheme").and_then(Value::as_str) == Some("bearer");
    let has_token = js_truthy(token);
    if is_bearer {
        // In JS: `spec.scheme === "bearer" ? 'Bearer ' + token : token`.
        // `'Bearer ' + undefined` produces string `"Bearer undefined"`.
        let text = match token {
            Value::String(s) => s.clone(),
            other if has_token => js_number_core::js_string(other),
            _ => "undefined".to_string(),
        };
        set(headers, header, format!("Bearer {text}"));
    } else if has_token {
        // Raw scheme with undefined token sets property to `undefined`, which
        // `JSON.stringify` drops. Only set when token is truthy!
        let text = match token {
            Value::String(s) => s.clone(),
            other => js_number_core::js_string(other),
        };
        set(headers, header, text);
    }
}

/// `resolveAuthDescriptor()` — the fallback when neither the runtime transport
/// nor the registry supplies an `auth` block.
pub fn resolve_auth_descriptor(exec: &ExecutorConfig) -> Value {
    if exec.provider().starts_with("anthropic-compatible-") {
        return serde_json::json!({
            "apiKey": {"header": "x-api-key", "scheme": "raw"},
            "oauth": {"header": "Authorization", "scheme": "bearer"},
            "anthropicVersion": true,
        });
    }
    if exec.config().get("format").and_then(Value::as_str) == Some("claude") {
        return serde_json::json!({
            "combined": true,
            "header": "x-api-key",
            "scheme": "raw",
            "anthropicVersion": true,
        });
    }
    serde_json::json!({"combined": true, "header": "Authorization", "scheme": "bearer"})
}

/// `ANTHROPIC_BETA_BASE`.
const ANTHROPIC_BETA_BASE: [&str; 9] = [
    "claude-code-20250219",
    "oauth-2025-04-20",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "prompt-caching-scope-2026-01-05",
    "structured-outputs-2025-12-15",
    "fast-mode-2026-02-01",
    "redact-thinking-2026-02-12",
    "token-efficient-tools-2026-03-28",
];
const ANTHROPIC_BETA_HEAVY_AGENT: [&str; 2] = ["advanced-tool-use-2025-11-20", "effort-2025-11-24"];
const ANTHROPIC_BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";

/// `wantsThinkingSummaries(body)`.
fn wants_thinking_summaries(body: &Value) -> bool {
    body.get("thinking")
        .and_then(|t| t.get("display"))
        .and_then(Value::as_str)
        == Some("summarized")
}

/// `selectAnthropicBeta(model, body)`.
pub fn select_anthropic_beta(model: &str, body: &Value) -> String {
    static OPUS_OR_SONNET: OnceLock<regex::Regex> = OnceLock::new();
    let summarized = wants_thinking_summaries(body);
    let mut flags: Vec<&str> = ANTHROPIC_BETA_BASE
        .iter()
        .copied()
        .filter(|flag| *flag != ANTHROPIC_BETA_REDACT_THINKING || !summarized)
        .collect();
    let re =
        OPUS_OR_SONNET.get_or_init(|| regex::Regex::new("^claude-(opus|sonnet)").expect("static"));
    if re.is_match(model) {
        flags.extend(ANTHROPIC_BETA_HEAVY_AGENT);
    }
    flags.join(",")
}

/// `mergeAnthropicBeta(...values)` — split, trim, drop empties, dedupe in
/// first-seen order.
pub fn merge_anthropic_beta(values: &[Option<&Value>]) -> String {
    let mut flags: Vec<&str> = Vec::new();
    for value in values.iter().flatten() {
        let Some(text) = value.as_str() else {
            continue;
        };
        for flag in text.split(',') {
            let flag = flag.trim();
            if flag.is_empty() {
                continue;
            }
            if !flags.contains(&flag) {
                flags.push(flag);
            }
        }
    }
    flags.join(",")
}

/// `buildKimiHeaders(deviceId)`.
fn build_kimi_headers(device_id: Option<&str>, env: &HeaderEnv) -> Vec<(&'static str, String)> {
    let device_model = match env.platform.as_str() {
        "darwin" => format!("macOS {}", env.arch),
        "win32" => format!("Windows {}", env.arch),
        "linux" => format!("Linux {}", env.arch),
        _ => format!("{} {}", env.platform, env.arch),
    };
    let device_name = if env.hostname.is_empty() {
        "unknown".to_string()
    } else {
        env.hostname.clone()
    };
    let trimmed = device_id.map(utils_core::js_trim).unwrap_or("");
    let resolved_id = if trimmed.is_empty() {
        format!("kimi-{}", env.now_ms)
    } else {
        trimmed.to_string()
    };
    vec![
        ("X-Msh-Platform", "5router".to_string()),
        ("X-Msh-Version", env.app_version.clone()),
        ("X-Msh-Device-Name", device_name),
        ("X-Msh-Device-Model", device_model),
        ("X-Msh-Device-Id", resolved_id),
    ]
}

/// One `HEADER_HOOKS` entry. Unknown names are `?.(...)` no-ops in the source.
fn run_hook(
    name: &str,
    headers: &mut Headers,
    credentials: &Value,
    env: &HeaderEnv,
    ids: &RequestIds,
) {
    match name {
        "codebuddyHeaders" => {
            set(headers, "X-Request-ID", ids.request_id.clone());
            set(headers, "X-Conversation-ID", ids.conversation_id.clone());
            set(headers, "X-Conversation-Request-ID", ids.request_id.clone());
            set(headers, "X-Conversation-Message-ID", ids.request_id.clone());
        }
        "kimiHeaders" => {
            let device_id = credentials
                .get("providerSpecificData")
                .and_then(|d| d.get("deviceId"))
                .and_then(Value::as_str);
            for (key, value) in build_kimi_headers(device_id, env) {
                set(headers, key, value);
            }
        }
        "minimaxHeaders" => {
            set(headers, "x-api-key", "sk-xxx");
            set(
                headers,
                "X-Mavis-Timezone-Offset",
                (ids.timezone_offset_seconds * -60).to_string(),
            );
            if get_str(headers, "X-Mavis-Session-Id").is_none() {
                set(
                    headers,
                    "X-Mavis-Session-Id",
                    ids.session_id.clone().unwrap_or_default(),
                );
            }
        }
        "museHeaders" => {
            if js_truthy(field(credentials, "accessToken"))
                && !js_truthy(field(credentials, "apiKey"))
            {
                set(headers, "x-api-version", "1.0.0");
            }
        }
        "clineHeaders" => {
            let token = if js_truthy(field(credentials, "apiKey")) {
                field(credentials, "apiKey")
            } else {
                field(credentials, "accessToken")
            };
            let token = token.as_str();
            let cline_env = utils_core::ClineEnv {
                app_version: &env.app_version,
                platform: &env.platform,
                node_version: &env.node_version,
            };
            for (key, value) in utils_core::build_cline_headers(token, &[], cline_env) {
                set(headers, &key, value);
            }
        }
        "kilocodeOrg" => {
            if let Some(org) = credentials
                .get("providerSpecificData")
                .and_then(|d| d.get("orgId"))
                .filter(|v| js_truthy(v))
            {
                set(headers, "X-Kilocode-OrganizationID", org.clone());
            }
        }
        _ => {}
    }
}

/// `buildHeaders(credentials, stream, url, model, body)`.
///
/// The source's `url` parameter is never read.
pub fn build_headers(
    exec: &ExecutorConfig,
    credentials: &Value,
    stream: bool,
    model: Option<&str>,
    body: &Value,
    env: &HeaderEnv,
    ids: &RequestIds,
) -> Headers {
    let provider = exec.provider();
    let rt = field(credentials, "runtimeTransport");

    let mut headers: Headers = Map::new();
    set(&mut headers, "Content-Type", "application/json");
    let spread = if js_truthy(rt) {
        rt.get("headers")
    } else {
        exec.config().get("headers")
    };
    if let Some(map) = spread.and_then(as_object) {
        for (key, value) in map {
            set(&mut headers, key, value.clone());
        }
    }

    let desc = if js_truthy(rt) && js_truthy(rt.get("auth").unwrap_or(&Value::Null)) {
        rt.get("auth").cloned().unwrap_or(Value::Null)
    } else {
        provider_registry::provider_config(provider)
            .and_then(|c| c.get("auth").cloned())
            .filter(js_truthy)
            .unwrap_or_else(|| resolve_auth_descriptor(exec))
    };
    let desc = desc.as_object().cloned().unwrap_or_default();

    // Hooks run BEFORE auth so dynamic overlays can't clobber the token.
    if let Some(Value::Array(hooks)) = desc.get("hooks") {
        for hook in hooks {
            if let Some(name) = hook.as_str() {
                run_hook(name, &mut headers, credentials, env, ids);
            }
        }
    }
    apply_auth(&mut headers, &desc, credentials);

    let model_str = model.unwrap_or("");
    let is_claude_model = model.is_some() && model_str.starts_with("claude-");
    let client_beta = credentials
        .get("rawHeaders")
        .and_then(|h| h.get("anthropic-beta"));
    if !model_str.is_empty()
        && (provider == "claude"
            || (provider.starts_with("anthropic-compatible-") && is_claude_model))
    {
        let merged = merge_anthropic_beta(&[
            Some(&Value::String(select_anthropic_beta(model_str, body))),
            client_beta,
        ]);
        set(&mut headers, "Anthropic-Beta", merged);
    } else if provider == "anthropic" && client_beta.is_some_and(js_truthy) {
        let merged = merge_anthropic_beta(&[headers.get("Anthropic-Beta"), client_beta]);
        set(&mut headers, "Anthropic-Beta", merged);
    }

    // Claude OAuth: align x-claude-code-session-id with metadata.user_id.session_id.
    if provider == "claude" && get_str(&headers, "x-claude-code-session-id").is_none() {
        let token = if js_truthy(field(credentials, "accessToken")) {
            field(credentials, "accessToken")
        } else if js_truthy(field(credentials, "apiKey")) {
            field(credentials, "apiKey")
        } else {
            &Value::String(String::new())
        };
        if token.as_str().is_some_and(|t| t.contains("sk-ant-oat")) {
            let user_id = body
                .get("metadata")
                .and_then(|m| m.get("user_id"))
                .and_then(Value::as_str);
            if let Some(sid) = claude_cloak_core::extract_claude_session_id_from_user_id(user_id) {
                set(&mut headers, "x-claude-code-session-id", sid);
            }
        }
    }

    // Strip first-party Claude Code identity headers for third-party gateways.
    if provider.starts_with("anthropic-compatible-") {
        let base_url = credentials
            .get("providerSpecificData")
            .and_then(|d| d.get("baseUrl"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_official_anthropic = base_url.is_empty() || base_url.contains("api.anthropic.com");
        if !is_official_anthropic {
            let api_key = field(credentials, "apiKey");
            if js_truthy(api_key) && headers.get("Authorization").is_none() {
                set(
                    &mut headers,
                    "Authorization",
                    format!("Bearer {}", js_number_core::js_string(api_key)),
                );
            }
            for key in [
                "anthropic-dangerous-direct-browser-access",
                "Anthropic-Dangerous-Direct-Browser-Access",
                "x-app",
                "X-App",
            ] {
                headers.shift_remove(key);
            }
            for beta_key in ["anthropic-beta", "Anthropic-Beta"] {
                if let Some(current) = get_str(&headers, beta_key) {
                    let filtered = current
                        .split(',')
                        .map(str::trim)
                        .filter(|f| !f.is_empty() && *f != "claude-code-20250219")
                        .collect::<Vec<_>>()
                        .join(",");
                    if filtered.is_empty() {
                        headers.shift_remove(beta_key);
                    } else {
                        set(&mut headers, beta_key, filtered);
                    }
                }
            }
        }
    }

    if stream {
        set(&mut headers, "Accept", "text/event-stream");
    }
    headers
}

/// Exposed so callers can test the `new URL` gate `applyNousAttribution` uses.
pub(crate) fn is_nous_url(url: &str) -> bool {
    let Some(parsed) = parse_absolute_url(url) else {
        return false;
    };
    parsed.protocol == "https:"
        && parsed.hostname == crate::NOUS_HOSTNAME
        && parsed.pathname == crate::NOUS_CHAT_COMPLETIONS_PATH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExecutorConfig;
    use serde_json::json;

    fn env() -> HeaderEnv {
        HeaderEnv {
            app_version: "9.9.9".into(),
            platform: "linux".into(),
            arch: "x64".into(),
            hostname: "host-a".into(),
            node_version: "v22.0.0".into(),
            now_ms: 1_700_000_000_000,
        }
    }

    fn ids() -> RequestIds {
        RequestIds {
            request_id: "req-1".into(),
            conversation_id: "conv-1".into(),
            timezone_offset_seconds: -420,
            session_id: Some("sess-1".into()),
        }
    }

    fn headers_for(
        provider: &str,
        credentials: Value,
        stream: bool,
        model: Option<&str>,
        body: Value,
    ) -> Value {
        let map = build_headers(
            &ExecutorConfig::new(provider),
            &credentials,
            stream,
            model,
            &body,
            &env(),
            &ids(),
        );
        Value::Object(map)
    }

    #[test]
    fn bearer_provider_sets_authorization() {
        let h = headers_for(
            "openai",
            json!({"apiKey": "k1"}),
            true,
            Some("gpt-5"),
            json!({}),
        );
        assert_eq!(h["Authorization"], json!("Bearer k1"));
        assert_eq!(h["Content-Type"], json!("application/json"));
        assert_eq!(h["Accept"], json!("text/event-stream"));
    }

    #[test]
    fn no_stream_has_no_accept() {
        let h = headers_for(
            "openai",
            json!({"apiKey": "k1"}),
            false,
            Some("gpt-5"),
            json!({}),
        );
        assert!(h.get("Accept").is_none());
    }

    #[test]
    fn x_api_key_provider_uses_its_header() {
        let h = headers_for(
            "kimi",
            json!({"apiKey": "k2"}),
            false,
            Some("kimi-k2"),
            json!({}),
        );
        assert_eq!(h["x-api-key"], json!("k2"));
        assert!(h.get("Authorization").is_none());
        // kimiHeaders hook.
        assert_eq!(h["X-Msh-Platform"], json!("5router"));
        assert_eq!(h["X-Msh-Version"], json!("9.9.9"));
        assert_eq!(h["X-Msh-Device-Name"], json!("host-a"));
        assert_eq!(h["X-Msh-Device-Model"], json!("Linux x64"));
        assert_eq!(h["X-Msh-Device-Id"], json!("kimi-1700000000000"));
    }

    #[test]
    fn kimi_device_id_wins_when_present() {
        let h = headers_for(
            "kimi",
            json!({"apiKey": "k2", "providerSpecificData": {"deviceId": " dev-1 "}}),
            false,
            Some("kimi-k2"),
            json!({}),
        );
        assert_eq!(h["X-Msh-Device-Id"], json!("dev-1"));
    }

    #[test]
    fn combined_descriptor_without_token_keeps_the_quirky_bearer_undefined() {
        let h = headers_for("openai", json!({}), false, Some("gpt-5"), json!({}));
        assert_eq!(h["Authorization"], json!("Bearer undefined"));
        // raw scheme writes the same sentinel without the prefix.
        // `gemini` carries a split descriptor (apiKey + oauth), so with neither a
        // token nor a key no auth header is written — measured on the JS build.
        let h = headers_for(
            "gemini",
            json!({}),
            false,
            Some("gemini-2.5-pro"),
            json!({}),
        );
        assert!(h.get("x-goog-api-key").is_none(), "{h}");
        assert!(h.get("Authorization").is_none(), "{h}");
    }

    #[test]
    fn claude_api_key_wins_x_api_key_and_the_oauth_token_goes_to_authorization() {
        let h = headers_for(
            "claude",
            json!({"accessToken": "sk-ant-oat-1", "apiKey": "k"}),
            true,
            Some("claude-sonnet-4.5"),
            json!({"metadata": {"user_id": "claude:sess-42"}}),
        );
        // Measured: with both present the API key lands in x-api-key and no
        // Authorization is written (the split descriptor's `else if`).
        assert_eq!(h["x-api-key"], json!("k"));
        assert!(h.get("Authorization").is_none(), "{h}");
        assert_eq!(h["x-claude-code-session-id"], json!("sess-42"));
        let beta = h["Anthropic-Beta"].as_str().unwrap();
        assert!(beta.contains("advanced-tool-use-2025-11-20"), "{beta}");
    }

    #[test]
    fn anthropic_beta_merges_the_client_value() {
        let h = headers_for(
            "claude",
            json!({"apiKey": "k", "rawHeaders": {"anthropic-beta": " client-flag , oauth-2025-04-20 "}}),
            false,
            Some("claude-haiku-4.5"),
            json!({}),
        );
        let beta = h["Anthropic-Beta"].as_str().unwrap();
        assert!(beta.starts_with("claude-code-20250219,"), "{beta}");
        assert!(beta.ends_with(",client-flag"), "{beta}");
        assert_eq!(beta.matches("oauth-2025-04-20").count(), 1);
    }

    #[test]
    fn thinking_summaries_drop_the_redact_flag() {
        let plain = select_anthropic_beta("claude-sonnet-4.5", &json!({}));
        assert!(plain.contains("redact-thinking-2026-02-12"));
        let summarized = select_anthropic_beta(
            "claude-sonnet-4.5",
            &json!({"thinking": {"display": "summarized"}}),
        );
        assert!(!summarized.contains("redact-thinking-2026-02-12"));
    }

    #[test]
    fn anthropic_compatible_official_keeps_identity_headers() {
        let h = headers_for(
            "anthropic-compatible-a",
            json!({"apiKey": "k"}),
            true,
            Some("claude-sonnet-4.5"),
            json!({}),
        );
        assert_eq!(h["x-api-key"], json!("k"));
        assert_eq!(h["anthropic-version"], json!(ANTHROPIC_API_VERSION));
        let beta = h["Anthropic-Beta"].as_str().unwrap();
        assert!(beta.contains("claude-code-20250219"), "{beta}");
        assert!(h.get("Authorization").is_none());
    }

    #[test]
    fn anthropic_compatible_third_party_strips_identity_headers() {
        let h = headers_for(
            "anthropic-compatible-a",
            json!({
                "apiKey": "k",
                "providerSpecificData": {"baseUrl": "https://gw.example"},
                "rawHeaders": {"anthropic-beta": "anthropic-beta-client"}
            }),
            true,
            Some("claude-sonnet-4.5"),
            json!({}),
        );
        assert_eq!(h["Authorization"], json!("Bearer k"));
        assert_eq!(h["x-api-key"], json!("k"));
        for key in [
            "anthropic-dangerous-direct-browser-access",
            "Anthropic-Dangerous-Direct-Browser-Access",
            "x-app",
            "X-App",
        ] {
            assert!(h.get(key).is_none(), "{key} should be stripped");
        }
        let beta = h["Anthropic-Beta"].as_str().unwrap();
        assert!(!beta.contains("claude-code-20250219"), "{beta}");
        assert!(beta.contains("anthropic-beta-client"), "{beta}");
    }

    #[test]
    fn anthropic_compatible_beta_is_dropped_entirely_when_only_the_identity_flag_exists() {
        let mut config = provider_registry::provider_config("anthropic").unwrap();
        config["headers"] = json!({"Anthropic-Beta": "claude-code-20250219"});
        let exec = ExecutorConfig::from_config("anthropic-compatible-b", config);
        let map = build_headers(
            &exec,
            &json!({"apiKey": "k", "providerSpecificData": {"baseUrl": "https://gw.example"}}),
            false,
            Some("glm-4.6"),
            &json!({}),
            &env(),
            &ids(),
        );
        assert!(map.get("Anthropic-Beta").is_none());
    }

    #[test]
    fn anthropic_provider_merges_client_beta_into_the_registry_value() {
        let h = headers_for(
            "anthropic",
            json!({"apiKey": "k", "rawHeaders": {"anthropic-beta": "extra-flag"}}),
            false,
            Some("claude-opus-4.5"),
            json!({}),
        );
        let beta = h["Anthropic-Beta"].as_str().unwrap();
        assert!(
            beta.starts_with("claude-code-20250219,interleaved-thinking-2025-05-14"),
            "{beta}"
        );
        assert!(beta.ends_with(",extra-flag"), "{beta}");
    }

    #[test]
    fn codebuddy_hook_writes_the_three_ids() {
        let h = headers_for(
            "codebuddy-cn",
            json!({"apiKey": "k"}),
            false,
            Some("x"),
            json!({}),
        );
        assert_eq!(h["X-Request-ID"], json!("req-1"));
        assert_eq!(h["X-Conversation-ID"], json!("conv-1"));
        assert_eq!(h["X-Conversation-Request-ID"], json!("req-1"));
        assert_eq!(h["X-Conversation-Message-ID"], json!("req-1"));
    }

    #[test]
    fn minimax_hook_writes_placeholder_key_and_negative_offset_seconds() {
        let h = headers_for(
            "minimax-code",
            json!({"accessToken": "t"}),
            true,
            Some("minimax-m2"),
            json!({}),
        );
        assert_eq!(h["x-api-key"], json!("sk-xxx"));
        // getTimezoneOffset() * -60
        assert_eq!(h["X-Mavis-Timezone-Offset"], json!("25200"));
        assert_eq!(h["X-Mavis-Session-Id"], json!("sess-1"));
        assert_eq!(h["Authorization"], json!("Bearer t"));
        assert_eq!(h["anthropic-version"], json!(ANTHROPIC_API_VERSION));
    }

    #[test]
    fn muse_and_kilocode_hooks_are_conditional() {
        let h = headers_for("muse", json!({"accessToken": "t"}), false, None, json!({}));
        assert_eq!(h["x-api-version"], json!("1.0.0"));
        let h = headers_for(
            "muse",
            json!({"accessToken": "t", "apiKey": "k"}),
            false,
            None,
            json!({}),
        );
        assert!(h.get("x-api-version").is_none());

        let h = headers_for(
            "kilocode",
            json!({"apiKey": "k", "providerSpecificData": {"orgId": "org-9"}}),
            false,
            None,
            json!({}),
        );
        assert_eq!(h["X-Kilocode-OrganizationID"], json!("org-9"));
    }

    #[test]
    fn cline_hook_adds_the_cline_headers() {
        let h = headers_for(
            "cline",
            json!({"apiKey": "eyJhbGciOi.x"}),
            false,
            None,
            json!({}),
        );
        assert_eq!(h["User-Agent"], json!("5Router/9.9.9"));
        assert_eq!(h["X-IS-MULTIROOT"], json!("false"));
        // The hook writes `Bearer workos:<jwt>`, then `applyAuth` (which runs
        // after hooks) overwrites it from the same credential — measured JS
        // output is the raw key with no `workos:` prefix.
        assert_eq!(h["Authorization"], json!("Bearer eyJhbGciOi.x"));
    }

    #[test]
    fn runtime_transport_replaces_headers_and_auth() {
        let credentials = json!({
            "runtimeTransport": {
                "headers": {"X-Only": "1"},
                "auth": {"combined": true, "header": "X-Token", "scheme": "raw"}
            },
            "apiKey": "k",
        });
        let h = headers_for("openai", credentials, false, None, json!({}));
        assert_eq!(h["Content-Type"], json!("application/json"));
        assert_eq!(h["X-Only"], json!("1"));
        assert_eq!(h["X-Token"], json!("k"));
        assert!(h.get("Authorization").is_none());
    }

    #[test]
    fn fallback_descriptor_for_an_unknown_claude_format_provider() {
        let exec = ExecutorConfig::from_config("my-claude", json!({"format": "claude"}));
        assert_eq!(
            resolve_auth_descriptor(&exec),
            json!({"combined": true, "header": "x-api-key", "scheme": "raw", "anthropicVersion": true})
        );
        assert_eq!(
            resolve_auth_descriptor(&ExecutorConfig::new("openai")),
            json!({"combined": true, "header": "Authorization", "scheme": "bearer"})
        );
    }

    fn apply(desc: Value, credentials: Value) -> Value {
        let mut headers = Map::new();
        apply_auth(&mut headers, desc.as_object().unwrap(), &credentials);
        Value::Object(headers)
    }

    #[test]
    fn apply_auth_combined_sets_even_without_a_token() {
        let bearer = json!({"combined": true, "header": "Authorization", "scheme": "bearer"});
        assert_eq!(
            apply(bearer.clone(), json!({"apiKey": "k"})),
            json!({"Authorization": "Bearer k"})
        );
        assert_eq!(
            apply(bearer.clone(), json!({"accessToken": "t"})),
            json!({"Authorization": "Bearer t"})
        );
        // apiKey wins over accessToken, and a missing pair still writes.
        assert_eq!(
            apply(bearer.clone(), json!({"apiKey": "k", "accessToken": "t"})),
            json!({"Authorization": "Bearer k"})
        );
        assert_eq!(
            apply(bearer, json!({})),
            json!({"Authorization": "Bearer undefined"})
        );

        // combined + anthropicVersion, without clobbering an existing version.
        let split = json!({"combined": true, "header": "x-api-key", "scheme": "raw", "anthropicVersion": true});
        assert_eq!(
            apply(split.clone(), json!({"apiKey": "k"})),
            json!({"x-api-key": "k", "anthropic-version": ANTHROPIC_API_VERSION})
        );
        let mut headers = Map::new();
        headers.insert("anthropic-version".into(), json!("custom"));
        apply_auth(
            &mut headers,
            split.as_object().unwrap(),
            &json!({"apiKey": "k"}),
        );
        assert_eq!(headers["anthropic-version"], json!("custom"));
    }

    #[test]
    fn apply_auth_split_sets_only_the_matching_branch() {
        let desc = json!({
            "apiKey": {"header": "x-api-key", "scheme": "raw"},
            "oauth": {"header": "Authorization", "scheme": "bearer"},
            "anthropicVersion": true,
        });
        assert_eq!(
            apply(desc.clone(), json!({"apiKey": "k", "accessToken": "t"})),
            json!({"x-api-key": "k", "anthropic-version": ANTHROPIC_API_VERSION})
        );
        assert_eq!(
            apply(desc.clone(), json!({"accessToken": "t"})),
            json!({"Authorization": "Bearer t", "anthropic-version": ANTHROPIC_API_VERSION})
        );
        // Both absent → neither header, but the version is still filled.
        assert_eq!(
            apply(desc, json!({})),
            json!({"anthropic-version": ANTHROPIC_API_VERSION})
        );
    }

    #[test]
    fn nous_url_gate() {
        assert!(is_nous_url(
            "https://inference-api.nousresearch.com/v1/chat/completions"
        ));
        assert!(!is_nous_url(
            "http://inference-api.nousresearch.com/v1/chat/completions"
        ));
        assert!(!is_nous_url(
            "https://inference-api.nousresearch.com/v1/other"
        ));
        assert!(!is_nous_url("nope"));
    }
}
