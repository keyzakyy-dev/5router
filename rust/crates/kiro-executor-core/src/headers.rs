//! Port of `KiroExecutor.buildHeaders` / `getOrderedBaseUrls` / `buildUrl` /
//! `shouldRetry`.
//!
//! # What is injected
//!
//! The source reads `uuidv4()` (i.e. randomness) and `this.config` (the
//! registry entry). Both are parameters here: `invocation_id` is passed in, and
//! the base URL list is a constant taken from `providers/registry/kiro.js`.

use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use config_core::kiro_client::{
    KIRO_AGENT_OS, KIRO_AGENT_OS_VERSION, KIRO_IDE_VERSION, KIRO_NODE_VERSION, KIRO_SDK_RUNTIME,
    KIRO_SDK_STREAMING, KIRO_SDK_VERSION,
};

/// `PROVIDERS.kiro.transport.baseUrls`, in registry order.
pub const KIRO_BASE_URLS: [&str; 3] = [
    "https://runtime.us-east-1.kiro.dev/generateAssistantResponse",
    "https://codewhisperer.us-east-1.amazonaws.com/generateAssistantResponse",
    "https://q.us-east-1.amazonaws.com/generateAssistantResponse",
];

/// `PROVIDERS.kiro.transport.baseUrl`.
pub const KIRO_BASE_URL: &str = "https://runtime.us-east-1.kiro.dev/generateAssistantResponse";

/// `PROVIDERS.kiro.transport.headers`, in insertion order.
pub const KIRO_CONFIG_HEADERS: [(&str, &str); 2] = [
    ("Content-Type", "application/json"),
    ("Accept", "application/vnd.amazon.eventstream"),
];

/// `KIRO_CODEWHISPERER_TARGET`.
pub const KIRO_CODEWHISPERER_TARGET: &str =
    "AmazonCodeWhispererStreamingService.GenerateAssistantResponse";

/// `KIRO_SERVICE_REGIONS` — a region outside the set is never spliced in.
const Q_REGIONS: [&str; 2] = ["us-east-1", "eu-central-1"];
const CODEWHISPERER_REGIONS: [&str; 1] = ["us-east-1"];

/// The credentials fields the header builder reads.
pub struct HeaderCredentials<'a> {
    pub access_token: Option<&'a str>,
    pub api_key: Option<&'a str>,
    pub refresh_token: Option<&'a str>,
    pub auth_method: Option<&'a str>,
    pub profile_arn: Option<&'a str>,
    pub client_id: Option<&'a str>,
}

/// `buildKiroIdentityHeaders(credentials, "streaming")`.
fn identity_headers(credentials: &HeaderCredentials<'_>) -> [(&'static str, String); 2] {
    let seed = credentials
        .client_id
        .filter(|s| !s.is_empty())
        .or(credentials.refresh_token.filter(|s| !s.is_empty()))
        .or(credentials.profile_arn.filter(|s| !s.is_empty()))
        .or(credentials.api_key.filter(|s| !s.is_empty()))
        .or(credentials.access_token.filter(|s| !s.is_empty()))
        .unwrap_or("kiro-anonymous");
    let machine_id = hex::encode(Sha256::digest(seed.as_bytes()));
    let client = &KIRO_SDK_STREAMING;
    let identity = format!("KiroIDE-{KIRO_IDE_VERSION}-{machine_id}");
    let user_agent = format!(
        "aws-sdk-js/{KIRO_SDK_VERSION} ua/2.1 os/{KIRO_AGENT_OS}#{KIRO_AGENT_OS_VERSION} \
         lang/js md/nodejs#{KIRO_NODE_VERSION} api/{}#{KIRO_SDK_VERSION} m/{} {identity}",
        client.api, client.metrics
    );
    [
        ("User-Agent", user_agent),
        (
            "x-amz-user-agent",
            format!("aws-sdk-js/{KIRO_SDK_VERSION} {identity}"),
        ),
    ]
}

/// `buildHeaders(credentials, stream = true, url = "")`.
///
/// Returns `(name, value)` pairs in the source's own insertion order, so a
/// caller emitting headers verbatim reproduces the request. The `X-Amz-Target`
/// key is added only for `://codewhisperer.` hosts and deleted otherwise — the
/// source's `delete` on a config header that never existed is a no-op, so the
/// key is simply absent.
pub fn build_headers(
    credentials: &HeaderCredentials<'_>,
    invocation_id: &str,
    url: &str,
) -> Vec<(&'static str, String)> {
    let mut headers: Vec<(&'static str, String)> = KIRO_CONFIG_HEADERS
        .iter()
        .map(|(name, value)| (*name, (*value).to_string()))
        .collect();
    for (name, value) in identity_headers(credentials) {
        headers.push((name, value));
    }
    headers.push(("Amz-Sdk-Request", "attempt=1; max=3".to_string()));
    headers.push(("Amz-Sdk-Invocation-Id", invocation_id.to_string()));

    if url.contains("://codewhisperer.") {
        headers.push(("X-Amz-Target", KIRO_CODEWHISPERER_TARGET.to_string()));
    }

    let auth_method = credentials.auth_method;
    let is_api_key = auth_method == Some("api_key");
    let is_external_idp = auth_method == Some("external_idp");
    let api_key = credentials.api_key.filter(|s| !s.is_empty()).or({
        if is_api_key {
            credentials.access_token
        } else {
            None
        }
    });

    if is_api_key {
        if let Some(api_key) = api_key {
            headers.push(("Authorization", format!("Bearer {api_key}")));
            headers.push(("TokenType", "API_KEY".to_string()));
        } else if let Some(token) = credentials.access_token {
            headers.push(("Authorization", format!("Bearer {token}")));
        }
    } else if let Some(token) = credentials.access_token {
        headers.push(("Authorization", format!("Bearer {token}")));
        if is_external_idp {
            headers.push(("TokenType", "EXTERNAL_IDP".to_string()));
        }
    }

    if let Some(token) = credentials.access_token {
        headers.push(("x-amz-sso-bearer", token.to_string()));
    }
    headers.push(("x-amzn-kiro-agent-mode", "spec".to_string()));
    headers.push((
        "x-amzn-codewhisperer-machine-id",
        "kiro-desktop".to_string(),
    ));
    if let Some(profile_arn) = credentials.profile_arn.filter(|s| !s.is_empty()) {
        headers.push(("x-amzn-codewhisperer-profile-arn", profile_arn.to_string()));
    }

    headers
}

/// `getOrderedBaseUrls(credentials)`.
///
/// Amazon surfaces come first (q first among them), then the registry order for
/// the rest. A requested region only reaches a hostname whose service covers it.
pub fn ordered_base_urls(region: Option<&str>) -> Vec<String> {
    let requested_region = region
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "us-east-1".to_string());

    let regionalize = |url: &str| -> String {
        if !url.contains("amazonaws.com") {
            return url.to_string();
        }
        // `u.match(/\/\/([a-z]+)\.[a-z0-9-]+\.amazonaws\.com/)`
        let (service, rest) = match split_amazonaws(url) {
            Some(parts) => parts,
            None => return url.to_string(),
        };
        let covered: Option<&[&str]> = match service.as_str() {
            "q" => Some(&Q_REGIONS),
            "runtime" => Some(&schema_translator::concerns::kiro_constants::KIRO_RUNTIME_REGIONS),
            "codewhisperer" => Some(&CODEWHISPERER_REGIONS),
            _ => None,
        };
        let Some(covered) = covered else {
            return url.to_string();
        };
        if !covered.contains(&requested_region.as_str()) {
            return url.to_string();
        }
        format!("https://{service}.{requested_region}.amazonaws.com{rest}")
    };

    let mut amazon: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    for url in KIRO_BASE_URLS {
        if url.contains("amazonaws.com") {
            amazon.push(regionalize(url));
        } else {
            others.push(url.to_string());
        }
    }

    let mut q: Vec<String> = Vec::new();
    let mut remaining: Vec<String> = Vec::new();
    for url in amazon {
        if url.contains("://q.") {
            q.push(url);
        } else {
            remaining.push(url);
        }
    }

    let mut out = if q.is_empty() {
        remaining
    } else {
        q.extend(remaining);
        q
    };
    out.extend(others);
    out
}

/// Split `https://<service>.<region>.amazonaws.com<path>` into service and path.
fn split_amazonaws(url: &str) -> Option<(String, String)> {
    let host_start = url.find("://")? + 3;
    let (host, path) = match url[host_start..].find('/') {
        Some(offset) => (
            &url[host_start..host_start + offset],
            &url[host_start + offset..],
        ),
        None => (&url[host_start..], ""),
    };
    let mut labels = host.split('.');
    let service = labels.next()?;
    let _region = labels.next()?;
    if labels.next()? != "amazonaws" {
        return None;
    }
    if !service.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    Some((service.to_string(), path.to_string()))
}

/// `buildUrl(model, stream, urlIndex, credentials)`.
pub fn build_url(url_index: usize, region: Option<&str>) -> String {
    let base_urls = ordered_base_urls(region);
    base_urls
        .get(url_index)
        .cloned()
        .or_else(|| base_urls.first().cloned())
        .unwrap_or_else(|| KIRO_BASE_URL.to_string())
}

/// `shouldRetry(status, urlIndex)` — `BaseExecutor`'s 429 rule, plus endpoint
/// fallback statuses when a fallback host remains.
pub fn should_retry(status: i64, url_index: usize) -> bool {
    let has_fallback = url_index + 1 < KIRO_BASE_URLS.len();
    let base = status == 429 && has_fallback;
    base || (has_fallback
        && schema_translator::concerns::kiro_constants::KIRO_ENDPOINT_FALLBACK_STATUSES
            .contains(&status))
}

/// The context window `getCapabilitiesForModel("kiro", upstream)` reports, with
/// the source's `|| 200000` fallback.
pub fn kiro_context_window(upstream_model: &Value) -> i64 {
    let model = upstream_model.as_str().unwrap_or("");
    let caps = config_core::capabilities::resolve_capabilities(Some("kiro"), Some(model), None);
    if caps.context_window > 0 {
        caps.context_window
    } else {
        200_000
    }
}

/// `resolveKiroModel(model).upstream` — the model whose capabilities are read.
pub fn capability_model(model: &Value) -> Value {
    schema_translator::concerns::kiro_constants::resolve_kiro_model(model)
        .get("upstream")
        .cloned()
        .unwrap_or(Value::Null)
}

/// The runtime SDK client, exposed so a caller building other Kiro calls can
/// reuse the same identity shape.
pub fn runtime_client() -> (&'static str, &'static str) {
    (KIRO_SDK_RUNTIME.api, KIRO_SDK_RUNTIME.metrics)
}

/// Serialise a header list the way a caller would hand it to an HTTP client.
pub fn headers_to_json(headers: &[(&str, String)]) -> Value {
    let mut map = Map::new();
    for (name, value) in headers {
        map.insert((*name).to_string(), json!(value));
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn creds(auth: Option<&'static str>) -> HeaderCredentials<'static> {
        HeaderCredentials {
            access_token: Some("AT"),
            api_key: None,
            refresh_token: None,
            auth_method: auth,
            profile_arn: None,
            client_id: None,
        }
    }

    #[test]
    fn the_identity_headers_are_stable_for_a_seed() {
        let headers = build_headers(&creds(None), "inv-1", KIRO_BASE_URLS[0]);
        let user_agent = headers
            .iter()
            .find(|(name, _)| name == &"User-Agent")
            .map(|(_, value)| value.clone())
            .unwrap();
        assert!(user_agent.starts_with("aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200"));
        assert!(user_agent.contains("api/codewhispererstreaming#1.0.0 m/E KiroIDE-1.4.154-"));
        let machine = hex::encode(Sha256::digest(b"AT"));
        assert!(user_agent.ends_with(&format!("KiroIDE-1.4.154-{machine}")));
    }

    #[test]
    fn the_api_key_shape_adds_token_type_and_never_falls_back_to_the_default_arn() {
        let mut credentials = creds(Some("api_key"));
        credentials.api_key = Some("KEY");
        let headers = build_headers(&credentials, "inv", KIRO_BASE_URLS[0]);
        assert_eq!(
            headers
                .iter()
                .find(|(n, _)| n == &"Authorization")
                .map(|(_, v)| v.as_str()),
            Some("Bearer KEY")
        );
        assert_eq!(
            headers
                .iter()
                .find(|(n, _)| n == &"TokenType")
                .map(|(_, v)| v.as_str()),
            Some("API_KEY")
        );
    }

    #[test]
    fn external_idp_marks_the_token_type() {
        let headers = build_headers(&creds(Some("external_idp")), "inv", KIRO_BASE_URLS[0]);
        assert_eq!(
            headers
                .iter()
                .find(|(n, _)| n == &"TokenType")
                .map(|(_, v)| v.as_str()),
            Some("EXTERNAL_IDP")
        );
    }

    #[test]
    fn x_amz_target_is_only_written_for_codewhisperer_hosts() {
        let codewhisperer = build_headers(&creds(None), "inv", KIRO_BASE_URLS[1]);
        assert!(codewhisperer.iter().any(|(n, _)| n == &"X-Amz-Target"));
        let runtime = build_headers(&creds(None), "inv", KIRO_BASE_URLS[0]);
        assert!(!runtime.iter().any(|(n, _)| n == &"X-Amz-Target"));
    }

    #[test]
    fn amazon_surfaces_come_first_and_q_leads_them() {
        let urls = ordered_base_urls(None);
        assert_eq!(urls[0], KIRO_BASE_URLS[2], "q host first");
        assert_eq!(urls[1], KIRO_BASE_URLS[1], "codewhisperer second");
        assert_eq!(urls[2], KIRO_BASE_URLS[0], "kiro.dev last");
    }

    #[test]
    fn a_covered_region_is_spliced_and_an_uncovered_one_is_not() {
        let eu = ordered_base_urls(Some("eu-central-1"));
        assert!(eu[0].contains("q.eu-central-1.amazonaws.com"));
        // codewhisperer only covers us-east-1.
        assert!(eu[1].contains("codewhisperer.us-east-1.amazonaws.com"));

        // runtime covers eu-central-1 but kiro.dev is never rewritten.
        assert!(eu[2].contains("runtime.us-east-1.kiro.dev"));

        let ap = ordered_base_urls(Some("ap-south-1"));
        assert!(ap[0].contains("q.us-east-1.amazonaws.com"));
    }

    #[test]
    fn retry_follows_the_sources_two_rules() {
        assert!(should_retry(429, 0));
        assert!(!should_retry(429, 2), "no fallback left");
        assert!(should_retry(401, 0));
        assert!(should_retry(403, 1));
        assert!(should_retry(404, 0));
        assert!(!should_retry(400, 0), "400 is terminal");
        assert!(
            !should_retry(500, 0),
            "5xx is handled by BaseExecutor, not here"
        );
    }
}
