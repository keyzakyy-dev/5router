//! Port of the network half of `open-sse/services/webIdentity.js` — the
//! per-provider liveness/identity probes.
//!
//! A probe answers three things, not two: **valid** (with an email when the
//! provider exposes one), **invalid** (the credential really is rejected), and
//! **unknown** (the network failed, or the reply made no sense). The third exists
//! so a flaky probe never flips a healthy connection to "error".
//!
//! Used by:
//! * `GET /api/providers/web-login?provider=` — names the new connection after
//!   the account that just logged in.
//! * the connection Test endpoint (`providers/[id]/test`) for web-cookie
//!   providers, whose generic API-key probe knows nothing about a session cookie.
//!
//! # Security notes
//!
//! * The credential (a whole cookie header or a bearer token) is only ever sent
//!   to the provider's own fixed origin — never to a caller-supplied URL.
//! * The probe result is returned to the client; the credential is not.
//! * All requests carry a timeout, so a hung provider cannot pin a request
//!   handler.

use std::time::Duration;

use serde_json::Value;

/// `TIMEOUT_MS`.
const TIMEOUT_MS: u64 = 15_000;

/// `webIdentity.js`'s own UA — deliberately **not** `GROK_TLS_USER_AGENT`; only
/// the Grok probe uses that one, because it must match the browser that earned
/// `cf_clearance`.
const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
                   (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36";

/// The three-way verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Valid { email: String },
    Invalid { error: String },
    Unknown { error: String },
}

impl Identity {
    pub fn status(&self) -> &'static str {
        match self {
            Identity::Valid { .. } => "valid",
            Identity::Invalid { .. } => "invalid",
            Identity::Unknown { .. } => "unknown",
        }
    }

    pub fn email(&self) -> &str {
        match self {
            Identity::Valid { email } => email,
            _ => "",
        }
    }

    pub fn error(&self) -> Option<&str> {
        match self {
            Identity::Valid { .. } => None,
            Identity::Invalid { error } | Identity::Unknown { error } => Some(error),
        }
    }

    pub fn is_valid(&self) -> bool {
        matches!(self, Identity::Valid { .. })
    }

    pub fn to_json(&self) -> Value {
        let mut out = serde_json::json!({
            "ok": self.is_valid(),
            "status": self.status(),
            "email": self.email(),
        });
        if let Some(error) = self.error() {
            out["error"] = Value::String(error.to_string());
        }
        out
    }
}

fn valid(email: &str) -> Identity {
    Identity::Valid {
        email: email.to_string(),
    }
}

fn rejected(error: &str) -> Identity {
    Identity::Invalid {
        error: error.to_string(),
    }
}

fn unknown(error: impl Into<String>) -> Identity {
    Identity::Unknown {
        error: error.into(),
    }
}

/// One probe's reply.
struct Reply {
    status: u16,
    ok: bool,
    text: String,
    /// Present when no reply arrived at all (`status == 0`).
    error: Option<String>,
}

impl Reply {
    fn transport_failed(&self) -> bool {
        self.status == 0
    }

    fn unauthorized(&self) -> bool {
        self.status == 401 || self.status == 403
    }

    fn json(&self) -> Option<Value> {
        serde_json::from_str(&self.text).ok()
    }
}

/// The URL a probe actually calls: the test override when installed.
///
/// A probe targets a **fixed** origin (`https://chat.deepseek.com`, …), so a
/// test can only exercise it by swapping that origin for a loopback mock.
fn resolve(url: &str) -> String {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(overridden) = crate::test_hooks::chat_host_url(url) {
        return overridden;
    }
    url.to_string()
}

/// The shared `request(url, {method, headers, body})` helper.
async fn send(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&str>,
    user_agent: &str,
) -> Reply {
    let url = resolve(url);
    let mut request = client
        .request(method, &url)
        .timeout(Duration::from_millis(TIMEOUT_MS))
        .header(reqwest::header::USER_AGENT, user_agent);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    if let Some(body) = body {
        request = request.body(body.to_string());
    }
    match request.send().await {
        Ok(response) => {
            let status = response.status().as_u16();
            let ok = response.status().is_success();
            // `await res.text().catch(() => "")` — a broken body is not a
            // transport failure.
            let text = response.text().await.unwrap_or_default();
            Reply {
                status,
                ok,
                text,
                error: None,
            }
        }
        Err(error) => Reply {
            status: 0,
            ok: false,
            text: String::new(),
            error: Some(error.to_string()),
        },
    }
}

/// `Number(value)` for a JSON scalar, as the source compares `json.code`.
fn js_number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Some(0.0)
            } else {
                trimmed.parse::<f64>().ok()
            }
        }
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::Null) | None => Some(0.0),
        _ => None,
    }
}

/// `PROBES` keys — the providers with an identity probe.
pub const PROBE_PROVIDERS: [&str; 6] = [
    "deepseek-web",
    "chatgpt-web",
    "grok-web",
    "gemini-web",
    "muse-web",
    "uc-web",
];

/// `hasWebIdentityProbe(providerId)`.
pub fn has_probe(provider_id: &str) -> bool {
    utils_core::web_identity::has_web_identity_probe(provider_id)
}

/// `fetchWebIdentity(providerId, credential)`.
///
/// An unknown provider answers **unknown**, never valid.
pub async fn fetch(client: &reqwest::Client, provider_id: &str, credential: &str) -> Identity {
    match provider_id {
        "deepseek-web" => deepseek_web(client, credential).await,
        "chatgpt-web" => chatgpt_web(client, credential).await,
        "grok-web" => grok_web(client, credential).await,
        "gemini-web" => gemini_web(client, credential).await,
        "muse-web" => muse_web(client, credential).await,
        "uc-web" => uc_web(client, credential).await,
        _ => unknown("No identity probe for this provider"),
    }
}

async fn deepseek_web(client: &reqwest::Client, credential: &str) -> Identity {
    // `JSON.parse(token)` then `parsed?.value`, else the raw token.
    let mut token = credential.trim().to_string();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&token) {
        if let Some(value) = map.get("value").and_then(Value::as_str) {
            token = value.to_string();
        }
    }
    if token.is_empty() {
        return rejected("Missing userToken");
    }

    let reply = send(
        client,
        reqwest::Method::GET,
        "https://chat.deepseek.com/api/v0/users/current",
        &[
            ("Authorization", format!("Bearer {token}")),
            ("Accept", "*/*".into()),
            ("Origin", "https://chat.deepseek.com".into()),
            ("Referer", "https://chat.deepseek.com/".into()),
            ("X-Client-Bundle-Id", "com.deepseek.chat".into()),
            ("X-Client-Platform", "web".into()),
            ("X-Client-Version", "2.0.0".into()),
        ],
        None,
        UA,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("userToken is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("DeepSeek returned HTTP {}", reply.status));
    }
    let Some(body) = reply.json() else {
        return unknown("DeepSeek returned invalid JSON");
    };
    // Auth failures arrive as HTTP 200 with application-level code 40003.
    if js_number(body.get("code")) == Some(40003.0) {
        return rejected("userToken is invalid or expired");
    }
    let Some(Value::Object(biz)) = body.pointer("/data/biz_data") else {
        return rejected("DeepSeek rejected the userToken");
    };
    if !biz.get("token").is_some_and(js_truthy) {
        return rejected("DeepSeek rejected the userToken");
    }
    valid(biz.get("email").and_then(Value::as_str).unwrap_or(""))
}

async fn chatgpt_web(client: &reqwest::Client, credential: &str) -> Identity {
    let cookie = utils_core::web_cookie_auth::normalize_session_cookie_header(
        Some(credential),
        "__Secure-next-auth.session-token",
    )
    .unwrap_or_default();
    if cookie.is_empty() {
        return rejected("Missing session cookie");
    }
    let reply = send(
        client,
        reqwest::Method::GET,
        "https://chatgpt.com/api/auth/session",
        &[("Cookie", cookie), ("Accept", "application/json".into())],
        None,
        UA,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("Session cookie is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("ChatGPT returned HTTP {}", reply.status));
    }
    let Some(body) = reply.json() else {
        return unknown("ChatGPT returned invalid JSON");
    };
    let email = body
        .pointer("/user/email")
        .and_then(Value::as_str)
        .unwrap_or("");
    if email.is_empty() {
        return rejected("ChatGPT session is not signed in");
    }
    valid(email)
}

async fn grok_web(client: &reqwest::Client, credential: &str) -> Identity {
    let sso = utils_core::web_cookie_auth::extract_cookie_value(Some(credential), "sso");
    if sso.is_empty() {
        return rejected("Missing sso cookie");
    }
    let reply = send(
        client,
        reqwest::Method::GET,
        "https://grok.com/api/auth/session",
        &[
            ("Cookie", credential.to_string()),
            (
                "User-Agent",
                utils_core::web_identity::GROK_TLS_USER_AGENT.to_string(),
            ),
            ("Accept", "application/json".into()),
            ("Origin", "https://grok.com".into()),
            ("Referer", "https://grok.com/".into()),
        ],
        None,
        utils_core::web_identity::GROK_TLS_USER_AGENT,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("sso cookie is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("Grok returned HTTP {}", reply.status));
    }
    let Some(body) = reply.json() else {
        return unknown("Grok returned invalid JSON");
    };
    if body.get("status").and_then(Value::as_str) != Some("authenticated") {
        return rejected("Grok session is not signed in");
    }
    valid(
        body.pointer("/session/email")
            .and_then(Value::as_str)
            .unwrap_or(""),
    )
}

async fn gemini_web(client: &reqwest::Client, credential: &str) -> Identity {
    let cookie = utils_core::gemini_cookies::normalize_gemini_validation_cookie(credential)
        .unwrap_or_default();
    if cookie.is_empty() {
        return rejected("Missing __Secure-1PSID cookie");
    }
    // Gemini's replies carry headers past reqwest's defaults, which is why the
    // source drops to a raw `https` client with a 2 MiB `maxHeaderSize`. reqwest
    // has no total-header cap to raise, so one plain request serves here.
    let reply = send(
        client,
        reqwest::Method::GET,
        "https://gemini.google.com/app",
        &[
            ("Cookie", cookie),
            ("Accept", "text/html,application/xhtml+xml".into()),
        ],
        None,
        UA,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("__Secure-1PSID cookie is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("Gemini returned HTTP {}", reply.status));
    }
    // A signed-out landing page also answers 200; only a real session carries
    // `SNlM0e`.
    if !contains_snlm0e(&reply.text) {
        return rejected("Gemini session is not signed in");
    }
    valid("")
}

/// `/"SNlM0e"\s*:\s*"[^"]+"/` without pulling in a regex crate.
fn contains_snlm0e(text: &str) -> bool {
    let mut rest = text;
    while let Some(index) = rest.find("\"SNlM0e\"") {
        let mut tail = rest[index + 8..].trim_start();
        if let Some(after) = tail.strip_prefix(':') {
            tail = after.trim_start();
            if let Some(mut value) = tail.strip_prefix('"') {
                value = &value[..value.find('"').unwrap_or(0)];
                if !value.is_empty() {
                    return true;
                }
            }
        }
        rest = &rest[index + 8..];
    }
    false
}

async fn muse_web(client: &reqwest::Client, credential: &str) -> Identity {
    let normalized =
        match utils_core::web_cookie_auth::normalize_cookie_header_input(Some(credential)) {
            Ok(value) => value,
            Err(error) => return rejected(&error.message()),
        };
    let has_session = utils_core::web_identity::cookie_jar(Some(&normalized))
        .iter()
        .any(|(name, _)| name == "hatch_sess");
    if !has_session {
        return rejected("Missing hatch_sess cookie");
    }
    let reply = send(
        client,
        reqwest::Method::GET,
        "https://muse.ai/api/session",
        &[
            ("Cookie", normalized),
            ("Accept", "application/json".into()),
            ("Origin", "https://muse.ai".into()),
            ("Referer", "https://muse.ai/thread/new".into()),
        ],
        None,
        UA,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("muse.ai session cookie is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("muse.ai returned HTTP {}", reply.status));
    }
    valid("")
}

async fn uc_web(client: &reqwest::Client, credential: &str) -> Identity {
    const CLERK: &str = "https://clerk.uncensored.com";
    const ORIGIN: &str = "https://uncensored.com";
    const JS_VERSION: &str = "_clerk_js_version=5.127.1";

    let jar = utils_core::web_identity::cookie_jar(Some(credential));
    let Some((_, client_token)) = jar.iter().find(|(name, _)| name == "__client") else {
        return rejected("Missing __client cookie");
    };
    let client_cookie = format!("__client={client_token}");

    // Legacy `__client` JWTs carry `sid`; current ones only `{id, rotating_token}`,
    // so fall back to the client's own session list.
    let mut sid = utils_core::web_identity::decode_jwt_payload(Some(client_token))
        .and_then(|payload| {
            payload
                .get("sid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();

    if sid.is_empty() {
        let list = send(
            client,
            reqwest::Method::GET,
            &format!("{CLERK}/v1/client?{JS_VERSION}"),
            &[
                ("Cookie", client_cookie.clone()),
                ("Accept", "application/json".into()),
                ("Origin", ORIGIN.into()),
                ("Referer", format!("{ORIGIN}/")),
            ],
            None,
            UA,
        )
        .await;
        if list.transport_failed() {
            return unknown(list.error.unwrap_or_default());
        }
        if list.unauthorized() {
            return rejected("Clerk session is invalid or expired");
        }
        if !list.ok {
            return unknown(format!("Clerk returned HTTP {}", list.status));
        }
        let Some(body) = list.json() else {
            return unknown("Clerk returned invalid JSON");
        };
        // `body?.response ?? body?.client ?? body` — first non-nullish.
        let payload = body
            .get("response")
            .filter(|v| !v.is_null())
            .or_else(|| body.get("client").filter(|v| !v.is_null()))
            .unwrap_or(&body);
        let sessions: &[Value] = payload
            .get("sessions")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let active = sessions
            .iter()
            .find(|session| session.get("status").and_then(Value::as_str) == Some("active"))
            .or_else(|| sessions.first());
        sid = active
            .and_then(|session| session.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if sid.is_empty() {
            return rejected("Not signed in to uncensored.com — use Login via Browser");
        }
    }

    let reply = send(
        client,
        reqwest::Method::POST,
        &format!(
            "{CLERK}/v1/client/sessions/{}/tokens?{JS_VERSION}",
            percent_encode(&sid)
        ),
        &[
            ("Cookie", client_cookie),
            ("Content-Type", "application/x-www-form-urlencoded".into()),
            ("Origin", ORIGIN.into()),
        ],
        Some(""),
        UA,
    )
    .await;
    if reply.transport_failed() {
        return unknown(reply.error.unwrap_or_default());
    }
    if reply.unauthorized() {
        return rejected("Clerk session is invalid or expired");
    }
    if !reply.ok {
        return unknown(format!("Clerk returned HTTP {}", reply.status));
    }
    let Some(body) = reply.json() else {
        return unknown("Clerk returned invalid JSON");
    };
    let Some(jwt) = body.get("jwt").and_then(Value::as_str) else {
        return rejected("Clerk did not mint a session token");
    };
    if jwt.is_empty() {
        return rejected("Clerk did not mint a session token");
    }
    let uid = utils_core::web_identity::decode_jwt_payload(Some(jwt))
        .and_then(|payload| {
            payload
                .get("uid")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    valid(if uid.contains('@') { &uid } else { "" })
}

/// `encodeURIComponent` for a Clerk session id (alphanumerics, `-_.!~*'()` pass).
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `if (!value)` — JS falsiness for a JSON value.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snlm0e_marker_is_found_through_whitespace_but_not_empty() {
        assert!(contains_snlm0e(r#"{"SNlM0e":"AK-1"}"#));
        assert!(contains_snlm0e(r#""SNlM0e" :  "AK-1""#));
        assert!(!contains_snlm0e(r#""SNlM0e":"""#));
        assert!(!contains_snlm0e(r#""SNlM0e":null"#));
        assert!(!contains_snlm0e("signed out"));
    }

    #[test]
    fn only_the_declared_providers_have_a_probe() {
        for provider in PROBE_PROVIDERS {
            assert!(has_probe(provider), "{provider}");
        }
        assert!(!has_probe("openai"));
        assert!(!has_probe("constructor"));
    }

    #[test]
    fn a_transport_failure_is_unknown_never_invalid() {
        let reply = Reply {
            status: 0,
            ok: false,
            text: String::new(),
            error: Some("connection reset".into()),
        };
        assert!(reply.transport_failed());
        assert!(!reply.unauthorized());
    }

    #[test]
    fn only_401_and_403_reject() {
        for status in [400u16, 404, 429, 500] {
            let reply = Reply {
                status,
                ok: false,
                text: String::new(),
                error: None,
            };
            assert!(!reply.unauthorized(), "{status}");
        }
        for status in [401u16, 403] {
            let reply = Reply {
                status,
                ok: false,
                text: String::new(),
                error: None,
            };
            assert!(reply.unauthorized(), "{status}");
        }
    }

    #[test]
    fn the_verdicts_carry_the_right_status_and_email() {
        let ok = valid("a@b.c");
        assert_eq!(ok.status(), "valid");
        assert_eq!(ok.email(), "a@b.c");
        assert!(ok.is_valid());
        assert!(ok.error().is_none());

        let bad = rejected("nope");
        assert_eq!(bad.status(), "invalid");
        assert_eq!(bad.email(), "");
        assert_eq!(bad.error(), Some("nope"));

        let unk = unknown("timeout");
        assert_eq!(unk.status(), "unknown");
        assert!(!unk.is_valid());
    }

    #[test]
    fn a_verdict_serializes_the_source_shape() {
        let json = valid("x@y.z").to_json();
        assert_eq!(json["ok"], serde_json::json!(true));
        assert_eq!(json["status"], serde_json::json!("valid"));
        assert_eq!(json["email"], serde_json::json!("x@y.z"));
        assert!(json.get("error").is_none());

        let json = rejected("gone").to_json();
        assert_eq!(json["ok"], serde_json::json!(false));
        assert_eq!(json["error"], serde_json::json!("gone"));
    }

    #[test]
    fn a_session_id_is_percent_encoded_like_encodeuricomponent() {
        assert_eq!(percent_encode("sess_0123abc"), "sess_0123abc");
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(percent_encode("a/b?c"), "a%2Fb%3Fc");
        assert_eq!(percent_encode("-_.!~*'()"), "-_.!~*'()");
    }
}
