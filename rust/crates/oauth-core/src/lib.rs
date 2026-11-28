//! OAuth authorization-code + PKCE, token exchange and refresh (ADR-129).
//!
//! | JS | Rust |
//! |---|---|
//! | `oauth/utils/pkce.js` | [`generate_pkce`], [`code_challenge`] |
//! | `OAuthService.buildAuthUrl` | [`build_auth_url`] |
//! | `refreshAccessToken`'s grant bodies | [`RefreshGrant`] |
//! | `isUnrecoverableRefreshError` | [`is_unrecoverable_refresh_error`] |
//! | `getRefreshLeadMs` | [`refresh_lead_ms`] |
//!
//! # Security properties this module is responsible for
//!
//! * The code verifier is CSPRNG-generated (`/dev/urandom` through
//!   [`random_bytes`]) and never logged; [`Pkce`] deliberately has no `Display`.
//! * `state` is compared in **constant time** and is single-use: a pending flow
//!   is removed on redemption, so a replayed callback cannot mint a second token.
//! * A flow expires ([`PENDING_FLOW_TTL_MS`]); an expired one is refused exactly
//!   like an unknown one, so a stale tab cannot resurrect it.
//! * No redirect URI is accepted that was not the one the flow was created with.
//!
//! # What is *not* here
//!
//! The interactive part of the CLI flow — binding a loopback port, opening a
//! browser, waiting for the redirect (`oauth/utils/server.js`) — stays in the CLI
//! launcher. This crate is the protocol layer: build the URL, redeem the code,
//! refresh an access token, decide whether an error is terminal.

use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// `OAUTH_TIMEOUT` — 5 minutes, the window a pending flow stays redeemable.
pub const PENDING_FLOW_TTL_MS: u64 = 5 * 60 * 1000;

/// `TOKEN_EXPIRY_BUFFER_MS`.
pub const TOKEN_EXPIRY_BUFFER_MS: u64 = 5 * 60 * 1000;

/// `randomBytes(n)` — CSPRNG bytes. Fails closed: a caller must not fall back to
/// a weak PRNG for a verifier or a state value.
pub fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("csprng unavailable: {e}"))?;
    Ok(buf)
}

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// `generateCodeVerifier(bytes = 32)` — base64url of CSPRNG bytes.
pub fn generate_code_verifier(bytes: usize) -> Result<String, String> {
    Ok(b64url(&random_bytes(bytes)?))
}

/// `generateCodeChallenge(verifier)` — `base64url(sha256(verifier))`.
pub fn code_challenge(verifier: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(verifier.as_bytes());
    b64url(&digest)
}

/// `generateState()` — 32 CSPRNG bytes, base64url.
pub fn generate_state() -> Result<String, String> {
    Ok(b64url(&random_bytes(32)?))
}

/// A PKCE pair plus the CSRF state.
///
/// No `Display`/`Debug` derive beyond the redacted one below: these values are
/// secrets for the duration of the flow.
pub struct Pkce {
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce(…)")
    }
}

/// `generatePKCE(bytes = 32)`.
pub fn generate_pkce(bytes: usize) -> Result<Pkce, String> {
    let code_verifier = generate_code_verifier(bytes)?;
    Ok(Pkce {
        code_challenge: code_challenge(&code_verifier),
        state: generate_state()?,
        code_verifier,
    })
}

/// `buildAuthUrl(redirectUri, state, codeChallenge, extraParams)`.
///
/// Query parameters are percent-encoded with the WHATWG form rules
/// (`URLSearchParams`): space → `+`, and `~` stays literal.
pub fn build_auth_url(
    authorize_url: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    code_challenge_method: &str,
    extra_params: &[(String, String)],
) -> String {
    let mut params: Vec<(String, String)> = vec![
        ("client_id".into(), client_id.into()),
        ("response_type".into(), "code".into()),
        ("redirect_uri".into(), redirect_uri.into()),
        ("state".into(), state.into()),
        ("code_challenge".into(), code_challenge.into()),
        ("code_challenge_method".into(), code_challenge_method.into()),
    ];
    for (k, v) in extra_params {
        // `URLSearchParams({...extraParams})` — a duplicate key replaces the
        // earlier value but keeps its position.
        match params.iter_mut().find(|(existing, _)| existing == k) {
            Some(slot) => slot.1 = v.clone(),
            None => params.push((k.clone(), v.clone())),
        }
    }
    let query = params
        .iter()
        .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{authorize_url}?{query}")
}

/// `URLSearchParams` percent-encoding.
fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            b'~' => out.push('~'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `isUnrecoverableRefreshError(result)` — a refresh that can never succeed
/// again, so the connection must be re-authorized rather than retried.
pub fn is_unrecoverable_refresh_error(result: &Value) -> bool {
    result.is_object()
        && matches!(
            result.get("error").and_then(Value::as_str),
            Some("unrecoverable_refresh_error")
                | Some("refresh_token_reused")
                | Some("invalid_request")
                | Some("invalid_grant")
        )
}

/// `REFRESH_LEAD_MS` — how long before expiry a refresh is attempted.
///
/// Only the providers with a non-default lead appear here; everything else uses
/// [`TOKEN_EXPIRY_BUFFER_MS`].
pub fn refresh_lead_ms(provider: &str) -> u64 {
    match provider {
        "kimi" | "kimi-coding" => 10 * 60 * 1000,
        _ => TOKEN_EXPIRY_BUFFER_MS,
    }
}

/// One provider's token endpoint contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenEndpoint {
    pub token_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    /// `"json"` (default) or `"form"`: how the token request body is encoded.
    pub encoding: BodyEncoding,
}

/// How the token request is encoded — the source has both kinds in the registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyEncoding {
    /// `application/x-www-form-urlencoded` (the OAuth default).
    Form,
    /// `application/json` (some providers only accept this).
    Json,
}

/// What to send to the token endpoint.
pub enum TokenGrant<'a> {
    /// `grant_type=authorization_code` with the PKCE verifier.
    AuthorizationCode {
        code: &'a str,
        redirect_uri: &'a str,
        code_verifier: &'a str,
    },
    /// `grant_type=refresh_token`.
    RefreshToken { refresh_token: &'a str },
}

/// `refreshAccessToken` / code redemption: the request body and content type.
///
/// `client_secret` is included only when the provider's config has one
/// (public clients rely on PKCE instead, and a body carrying a secret they were
/// never issued is rejected by some gateways).
pub fn token_request(
    endpoint: &TokenEndpoint,
    grant: &TokenGrant<'_>,
    extra_params: &[(String, String)],
) -> (String, Value) {
    let mut fields: Vec<(String, String)> = vec![("client_id".into(), endpoint.client_id.clone())];
    if let Some(secret) = &endpoint.client_secret {
        fields.push(("client_secret".into(), secret.clone()));
    }
    match grant {
        TokenGrant::AuthorizationCode {
            code,
            redirect_uri,
            code_verifier,
        } => {
            fields.push(("grant_type".into(), "authorization_code".into()));
            fields.push(("code".into(), (*code).into()));
            fields.push(("redirect_uri".into(), (*redirect_uri).into()));
            fields.push(("code_verifier".into(), (*code_verifier).into()));
        }
        TokenGrant::RefreshToken { refresh_token } => {
            fields.push(("grant_type".into(), "refresh_token".into()));
            fields.push(("refresh_token".into(), (*refresh_token).into()));
        }
    }
    for (k, v) in extra_params {
        match fields.iter_mut().find(|(existing, _)| existing == k) {
            Some(slot) => slot.1 = v.clone(),
            None => fields.push((k.clone(), v.clone())),
        }
    }

    match endpoint.encoding {
        BodyEncoding::Form => {
            let body = fields
                .iter()
                .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
                .collect::<Vec<_>>()
                .join("&");
            (
                "application/x-www-form-urlencoded".into(),
                Value::String(body),
            )
        }
        BodyEncoding::Json => {
            let map: serde_json::Map<String, Value> = fields
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            ("application/json".into(), Value::Object(map))
        }
    }
}

/// A pending authorization flow, keyed by its `state`.
#[derive(Debug, Clone)]
struct PendingFlow {
    provider: String,
    redirect_uri: String,
    created_ms: u64,
}

/// The in-flight flows of one process (the CLI redemption path).
///
/// Thread-safe because the loopback callback and the CLI thread both touch it.
#[derive(Debug, Default)]
pub struct FlowStore {
    pending: std::sync::Mutex<HashMap<String, PendingFlow>>,
}

/// Why a callback was refused. Deliberately coarse for the caller's log: the
/// message never contains the state or the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallbackError {
    UnknownState,
    Expired,
    RedirectMismatch,
}

impl std::fmt::Display for CallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CallbackError::UnknownState => "unknown or already used authorization state",
            CallbackError::Expired => "authorization flow expired",
            CallbackError::RedirectMismatch => "redirect URI does not match the flow",
        })
    }
}

impl FlowStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a flow and returns nothing — the caller already holds the state.
    pub fn begin(&self, state: &str, provider: &str, redirect_uri: &str, now_ms: u64) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(
                state.to_string(),
                PendingFlow {
                    provider: provider.to_string(),
                    redirect_uri: redirect_uri.to_string(),
                    created_ms: now_ms,
                },
            );
        }
    }

    /// Removes and returns the provider for a redeemed state.
    ///
    /// Single-use: the entry is gone whether or not the redirect matches, so a
    /// mismatched callback cannot be retried with a corrected URI.
    pub fn redeem(
        &self,
        state: &str,
        redirect_uri: &str,
        now_ms: u64,
    ) -> Result<String, CallbackError> {
        let taken = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(state));
        let Some(flow) = taken else {
            return Err(CallbackError::UnknownState);
        };
        if now_ms.saturating_sub(flow.created_ms) > PENDING_FLOW_TTL_MS {
            return Err(CallbackError::Expired);
        }
        if flow.redirect_uri != redirect_uri {
            return Err(CallbackError::RedirectMismatch);
        }
        Ok(flow.provider)
    }

    /// Drops every flow older than the TTL — the source's timeout.
    pub fn sweep(&self, now_ms: u64) -> usize {
        let Ok(mut pending) = self.pending.lock() else {
            return 0;
        };
        let before = pending.len();
        pending.retain(|_, f| now_ms.saturating_sub(f.created_ms) <= PENDING_FLOW_TTL_MS);
        before - pending.len()
    }
}

/// Constant-time string comparison for `state`.
///
/// A length difference is not a secret (states are fixed-length), so it may
/// short-circuit; the bytes never do.
pub fn state_eq(expected: &str, got: &str) -> bool {
    let (a, b) = (expected.as_bytes(), got.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

/// `Date.now()`.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The token endpoint for a registry provider, if it declares one.
pub fn token_endpoint_for(provider: &str) -> Option<TokenEndpoint> {
    let cfg = provider_registry::oauth_config(provider)?;
    let token_url = cfg.get("tokenUrl")?.as_str()?.to_string();
    let client_id = cfg
        .get("clientId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let client_secret = cfg
        .get("clientSecret")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let encoding = match cfg.get("encoding").and_then(Value::as_str) {
        Some("json") => BodyEncoding::Json,
        _ => BodyEncoding::Form,
    };
    Some(TokenEndpoint {
        token_url,
        client_id,
        client_secret,
        encoding,
    })
}

/// The `{access_token, refresh_token, expires_in}` slice of a token response.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_ms: Option<u64>,
}

impl TokenSet {
    /// `expiresAt = now + expires_in * 1000` when the response has `expires_in`.
    pub fn from_response(body: &Value, now_ms: u64) -> Option<Self> {
        let access_token = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())?
            .to_string();
        let refresh_token = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let expires_at_ms = body
            .get("expires_in")
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n > 0.0)
            .map(|secs| now_ms + (secs * 1000.0) as u64);
        Some(Self {
            access_token,
            refresh_token,
            expires_at_ms,
        })
    }

    /// Whether the token is within the refresh lead window.
    pub fn needs_refresh(&self, provider: &str, now_ms: u64) -> bool {
        self.expires_at_ms
            .is_some_and(|at| at <= now_ms + refresh_lead_ms(provider))
    }
}

/// `/api/oauth/[provider]/[action]`'s `error` body shape.
pub fn oauth_error(status: u16, message: &str) -> (u16, Value) {
    (status, json!({ "error": message }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_authorization_url_carries_every_pkce_parameter() {
        let url = build_auth_url(
            "https://auth.example/authorize",
            "client-1",
            "http://localhost:54545/callback",
            "state-1",
            "challenge-1",
            "S256",
            &[],
        );
        assert_eq!(
            url,
            "https://auth.example/authorize?client_id=client-1&response_type=code\
             &redirect_uri=http%3A%2F%2Flocalhost%3A54545%2Fcallback&state=state-1\
             &code_challenge=challenge-1&code_challenge_method=S256"
        );
    }

    #[test]
    fn extra_params_replace_in_place_and_encode_like_urlsearchparams() {
        let url = build_auth_url(
            "https://a/b",
            "c",
            "r",
            "s",
            "ch",
            "S256",
            &[
                ("scope".into(), "read write".into()),
                ("prompt".into(), "select_account".into()),
                ("state".into(), "overridden".into()),
            ],
        );
        assert!(url.contains("scope=read+write"), "{url}");
        assert!(url.contains("state=overridden"), "{url}");
        // `state` kept its position: 4th parameter.
        let params: Vec<&str> = url.split('?').nth(1).unwrap().split('&').collect();
        assert_eq!(params[3], "state=overridden");
    }

    #[test]
    fn the_challenge_is_the_sha256_of_the_verifier() {
        // RFC 7636 appendix B vector.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            code_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn a_verifier_is_url_safe_and_long_enough() {
        let v = generate_code_verifier(32).expect("csprng");
        assert_eq!(v.len(), 43);
        assert!(v
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        // Two draws never collide.
        assert_ne!(v, generate_code_verifier(32).unwrap());
    }

    #[test]
    fn a_flow_is_single_use_and_redirect_bound() {
        let store = FlowStore::new();
        store.begin("s1", "claude", "http://localhost:1/callback", 1000);
        assert_eq!(
            store.redeem("s1", "http://evil/callback", 1000),
            Err(CallbackError::RedirectMismatch)
        );
        // The failed attempt consumed the flow.
        assert_eq!(
            store.redeem("s1", "http://localhost:1/callback", 1000),
            Err(CallbackError::UnknownState)
        );

        store.begin("s2", "claude", "http://localhost:1/callback", 1000);
        assert_eq!(
            store.redeem("s2", "http://localhost:1/callback", 1000),
            Ok("claude".into())
        );
    }

    #[test]
    fn a_flow_expires_after_five_minutes() {
        let store = FlowStore::new();
        store.begin("s", "claude", "r", 0);
        assert_eq!(
            store.redeem("s", "r", PENDING_FLOW_TTL_MS + 1),
            Err(CallbackError::Expired)
        );
        store.begin("t", "claude", "r", 0);
        assert_eq!(
            store.redeem("t", "r", PENDING_FLOW_TTL_MS),
            Ok("claude".into())
        );
    }

    #[test]
    fn state_comparison_is_exact() {
        assert!(state_eq("abc", "abc"));
        assert!(!state_eq("abc", "abd"));
        assert!(!state_eq("abc", "ab"));
        assert!(!state_eq("", "a"));
    }

    #[test]
    fn grants_encode_for_form_and_json_endpoints() {
        let form = TokenEndpoint {
            token_url: "https://t".into(),
            client_id: "cid".into(),
            client_secret: None,
            encoding: BodyEncoding::Form,
        };
        let (ct, body) = token_request(
            &form,
            &TokenGrant::AuthorizationCode {
                code: "c0de",
                redirect_uri: "http://localhost:1/callback",
                code_verifier: "v",
            },
            &[],
        );
        assert_eq!(ct, "application/x-www-form-urlencoded");
        assert!(body
            .as_str()
            .unwrap()
            .contains("grant_type=authorization_code"));
        assert!(body.as_str().unwrap().contains("code_verifier=v"));
        // A public client sends no empty client_secret.
        assert!(!body.as_str().unwrap().contains("client_secret"));

        let json_ep = TokenEndpoint {
            encoding: BodyEncoding::Json,
            ..form
        };
        let (ct, body) = token_request(
            &json_ep,
            &TokenGrant::RefreshToken {
                refresh_token: "r1",
            },
            &[("scope".into(), "a b".into())],
        );
        assert_eq!(ct, "application/json");
        assert_eq!(body["grant_type"], json!("refresh_token"));
        assert_eq!(body["refresh_token"], json!("r1"));
        assert_eq!(body["scope"], json!("a b"));
    }

    #[test]
    fn token_sets_apply_the_refresh_lead() {
        let set = TokenSet::from_response(
            &json!({"access_token": "a", "refresh_token": "r", "expires_in": 600}),
            0,
        )
        .expect("token");
        assert_eq!(set.expires_at_ms, Some(600_000));
        assert_eq!(set.refresh_token.as_deref(), Some("r"));
        // 600 s from now, lead is 300 s: not yet.
        assert!(!set.needs_refresh("claude", 0));
        assert!(set.needs_refresh("claude", 400_000));

        // No `expires_in` → no deadline, never "needs refresh".
        let opaque = TokenSet::from_response(&json!({"access_token": "a"}), 0).unwrap();
        assert!(!opaque.needs_refresh("claude", u64::MAX / 2));
    }

    #[test]
    fn unrecoverable_refresh_errors_are_terminal() {
        for error in [
            "unrecoverable_refresh_error",
            "refresh_token_reused",
            "invalid_request",
            "invalid_grant",
        ] {
            assert!(
                is_unrecoverable_refresh_error(&json!({"error": error})),
                "{error}"
            );
        }
        assert!(!is_unrecoverable_refresh_error(
            &json!({"error": "timeout"})
        ));
        assert!(!is_unrecoverable_refresh_error(&json!("invalid_grant")));
    }
}
