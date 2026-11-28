//! `open-sse/shared/awsCredentials.js` — the **pure** half: mode detection,
//! region precedence, static-key validation, and the cache expiry rule.
//!
//! The profile half (an AWS SDK `fromIni` call, §`readProfileCredentials`)
//! resolves SSO/role-chain credentials through `@aws-sdk/credential-providers`.
//! That has no Rust equivalent in this workspace yet, so it is **not** ported
//! and callers get [`CredentialError::ProfileUnsupported`] rather than a guess.
//!
//! Everything here is pure: no I/O, no clock. The caller passes `now_ms`, which
//! keeps the cache rule testable and mirrors the source's `now` seam.

use config_core::aws::{
    AWS_CREDENTIAL_MODE_PROFILE, AWS_CREDENTIAL_MODE_STATIC, AWS_CREDENTIAL_NO_EXPIRY_TTL_MS,
    AWS_CREDENTIAL_REFRESH_LEAD_MS, BEDROCK_DEFAULT_REGION,
};
use serde_json::Value;

/// `AWS_CREDENTIAL_MODE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialMode {
    Static,
    Profile,
}

impl CredentialMode {
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialMode::Static => AWS_CREDENTIAL_MODE_STATIC,
            CredentialMode::Profile => AWS_CREDENTIAL_MODE_PROFILE,
        }
    }
}

/// Why a credential could not be resolved. The messages are the source's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// `resolveRegion` — the value is interpolated into the hostname, so it is
    /// validated rather than sent to an unintended origin.
    InvalidRegion { raw: String, source: &'static str },
    /// `readStaticCredentials` — a missing key or secret.
    StaticIncomplete,
    /// `readStaticCredentials` — `ASIA…` key without its session token.
    TemporaryKeyWithoutSessionToken,
    /// Profile mode: no SDK resolver in this build.
    ProfileUnsupported,
}

impl CredentialError {
    /// The source's message for this failure.
    pub fn message(&self) -> String {
        match self {
            CredentialError::InvalidRegion { raw, source } => format!(
                "Invalid AWS region {} from {source}. A region looks like \"us-east-1\": lowercase \
                 letters, digits and hyphens only. It is used to build the Bedrock hostname, so \
                 anything else is rejected rather than sent to an unintended host.",
                json_string(raw)
            ),
            CredentialError::StaticIncomplete => "Bedrock static credentials are incomplete. Set \
                 the AWS secret access key as the provider API key and \
                 providerSpecificData.accessKeyId to the AWS access key id, or set \
                 providerSpecificData.profile to use a local AWS profile instead."
                .to_string(),
            CredentialError::TemporaryKeyWithoutSessionToken => {
                "This looks like a temporary AWS access key (ASIA…) but no sessionToken was \
                 provided. Add providerSpecificData.sessionToken, or use \
                 providerSpecificData.profile so credentials are resolved and refreshed \
                 automatically."
                    .to_string()
            }
            CredentialError::ProfileUnsupported => "Bedrock profile mode needs the \
                 @aws-sdk/credential-providers resolver, which this build does not ship. Set \
                 providerSpecificData.accessKeyId and the AWS secret access key as the API key \
                 instead."
                .to_string(),
        }
    }
}

/// `JSON.stringify` for a scalar, which is how the source quotes a region.
fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

/// `detectCredentialMode(credentials)` — a named profile wins over stray static
/// keys, because a user who filled in a profile meant to use it.
pub fn detect_credential_mode(credentials: Option<&Value>) -> CredentialMode {
    let profile = credentials
        .and_then(|c| c.pointer("/providerSpecificData/profile"))
        .filter(|v| js_truthy(v));
    if profile.is_some() {
        return CredentialMode::Profile;
    }
    CredentialMode::Static
}

/// `Boolean(value)` with JS truthiness.
fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

/// The environment half of `resolveRegion`, so the caller owns `std::env` and the
/// function stays pure and testable.
#[derive(Debug, Clone, Default)]
pub struct AwsEnv {
    pub aws_region: Option<String>,
    pub aws_default_region: Option<String>,
}

impl AwsEnv {
    /// The process environment, which is what the source's default `env = process.env` is.
    pub fn from_process() -> AwsEnv {
        AwsEnv {
            aws_region: std::env::var("AWS_REGION").ok(),
            aws_default_region: std::env::var("AWS_DEFAULT_REGION").ok(),
        }
    }
}

/// `resolveRegion(credentials, env)` — explicit connection setting, then the AWS
/// env vars, then Bedrock's default. Deliberately does not read the profile's
/// own region: sending traffic to a region the user did not choose is worse than
/// making them state it.
///
/// The value is validated because it becomes part of the request hostname.
pub fn resolve_region(
    credentials: Option<&Value>,
    env: &AwsEnv,
) -> Result<String, CredentialError> {
    let psd_region = credentials
        .and_then(|c| c.pointer("/providerSpecificData/region"))
        .cloned();
    let candidates: [(&Option<Value>, &'static str); 3] = [
        (&psd_region, "providerSpecificData.region"),
        (
            &env.aws_region.clone().map(Value::String),
            "the AWS_REGION environment variable",
        ),
        (
            &env.aws_default_region.clone().map(Value::String),
            "the AWS_DEFAULT_REGION environment variable",
        ),
    ];
    // `candidates.find(([value]) => value)` — the first **truthy** value, so "" and
    // 0 fall through rather than being rejected.
    let chosen = candidates
        .iter()
        .find(|(value, _)| value.as_ref().is_some_and(js_truthy));
    let (raw, source) = match chosen {
        Some((Some(value), source)) => (value.clone(), *source),
        // Nothing configured: the built-in default, which is always valid.
        _ => (
            Value::String(BEDROCK_DEFAULT_REGION.to_string()),
            "the built-in default",
        ),
    };
    // `.trim()` only for a string; anything else fails the pattern.
    let region = match &raw {
        Value::String(text) => text.trim().to_string(),
        other => other.to_string(),
    };
    if !matches!(&raw, Value::String(_)) || !config_core::aws::is_valid_aws_region(&region) {
        return Err(CredentialError::InvalidRegion {
            raw: match &raw {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
            source,
        });
    }
    Ok(region)
}

/// A resolved credential, `present(...)` in the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsCredentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub region: String,
    pub mode: CredentialMode,
    /// `computeExpiresAt(...)`. The source's `present()` gets `null` in the static
    /// branch (it computes no expiry there), so a static credential is `None` and
    /// only a profile-resolved one carries a deadline.
    pub expires_at: Option<i64>,
}

/// `probeBedrockCredentials(credentials, fetchFn)` — the decision half of the
/// dashboard's Test/validate call, with the transport left to the caller.
///
/// The source signs a `GET` on the control-plane host (`bedrock.<region>`, not
/// `bedrock-runtime.<region>`) and treats `200` and `AccessDeniedException` as
/// "credentials work": a key that may not list models is still a valid key.
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeOutcome {
    /// Valid, carrying the signed request the caller still has to send.
    Request {
        url: String,
        headers: std::collections::BTreeMap<String, String>,
    },
    /// Resolution failed before any request: exactly what the user must fix.
    Invalid(String),
}

/// Build the signed probe request, or the resolution error.
pub fn bedrock_probe_request(
    credentials: Option<&Value>,
    env: &AwsEnv,
    now_ms: i64,
) -> ProbeOutcome {
    let resolved = match resolve_aws_credentials(credentials, env, now_ms) {
        Ok(resolved) => resolved,
        Err(error) => return ProbeOutcome::Invalid(error.message()),
    };
    // `resolve_aws_credentials` validated the region, so it is safe in the hostname.
    let url = format!(
        "https://bedrock.{}.amazonaws.com/{}",
        resolved.region,
        config_core::aws::BEDROCK_PROBE_PATH
    );
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("Accept".to_string(), "application/json".to_string());
    let (amz_date, date_stamp) = crate::amz_dates(now_ms);
    match crate::sign_aws_request(&crate::SignRequest {
        method: "GET",
        url: &url,
        headers: &headers,
        // A GET has no body; the source signs the empty payload.
        body: "",
        region: &resolved.region,
        service: config_core::aws::BEDROCK_SERVICE,
        credentials: crate::Credentials {
            access_key_id: &resolved.access_key_id,
            secret_access_key: &resolved.secret_access_key,
            session_token: resolved.session_token.as_deref(),
        },
        // The probe URL carries no path parameter to escape.
        double_encode_path: false,
        amz_date: &amz_date,
        date_stamp: &date_stamp,
    }) {
        Ok(signed) => ProbeOutcome::Request {
            url,
            headers: signed.headers,
        },
        Err(message) => ProbeOutcome::Invalid(message),
    }
}

/// The verdict for the response, given what the caller observed.
///
/// `error_type` is the `x-amzn-errortype` header split at `:` — AWS names the
/// failure there (`AccessDeniedException:<namespace>`).
pub fn bedrock_probe_verdict(
    ok: bool,
    status: u16,
    error_type: Option<&str>,
    message: Option<&str>,
) -> (bool, Option<String>) {
    if ok {
        return (true, None);
    }
    let error_type = error_type
        .map(|value| value.split(':').next().unwrap_or("").to_string())
        .unwrap_or_default();
    // A key that may not list models is still a valid key.
    if error_type == config_core::aws::BEDROCK_ACCESS_DENIED_ERROR_TYPE {
        return (true, None);
    }
    let label = if error_type.is_empty() {
        format!("HTTP {status}")
    } else {
        error_type
    };
    let suffix = message.map(|m| format!(": {m}")).unwrap_or_default();
    (
        false,
        Some(format!("AWS rejected the credentials ({label}){suffix}")),
    )
}

/// `readStaticCredentials(credentials)` — pure object reads, never cached by the
/// source (a cache would hide a rotated secret).
pub fn read_static_credentials(
    credentials: Option<&Value>,
) -> Result<(String, String, Option<String>), CredentialError> {
    let psd = credentials
        .and_then(|c| c.get("providerSpecificData"))
        .cloned()
        .unwrap_or(Value::Null);
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let access_key_id = text(psd.get("accessKeyId"));
    let secret_access_key = text(credentials.and_then(|c| c.get("apiKey")));
    let (Some(access_key_id), Some(secret_access_key)) = (access_key_id, secret_access_key) else {
        return Err(CredentialError::StaticIncomplete);
    };
    let session_token = text(psd.get("sessionToken"));
    // Temporary keys (ASIA…) are useless without their session token; catching it
    // here turns a confusing upstream SignatureDoesNotMatch into a fixable message.
    if access_key_id.starts_with("ASIA") && session_token.is_none() {
        return Err(CredentialError::TemporaryKeyWithoutSessionToken);
    }
    Ok((access_key_id, secret_access_key, session_token))
}

/// `computeExpiresAt(resolvedCredentials, now)`.
///
/// A credential with no declared expiry gets a short floor rather than `now`:
/// returning `now` made the entry fail its own `expiresAt > currentTime` check
/// immediately, so every request re-read `~/.aws` from disk on the hot path.
pub fn compute_expires_at(expiration: Option<i64>, now_ms: i64) -> i64 {
    match expiration {
        None => now_ms + AWS_CREDENTIAL_NO_EXPIRY_TTL_MS,
        Some(expiration) => expiration - AWS_CREDENTIAL_REFRESH_LEAD_MS,
    }
}

/// `resolveAwsCredentials(credentials, { now })` for the static mode.
///
/// Profile mode returns [`CredentialError::ProfileUnsupported`]: the AWS SDK's
/// `fromIni` (SSO, role chains, `credential_process`) is not available here, and
/// re-implementing it would re-derive credentials the SDK must own.
pub fn resolve_aws_credentials(
    credentials: Option<&Value>,
    env: &AwsEnv,
    now_ms: i64,
) -> Result<AwsCredentials, CredentialError> {
    let mode = detect_credential_mode(credentials);
    // Resolved per call, never cached, so two connections on one profile cannot
    // inherit each other's region and sign with the wrong credential scope.
    let region = resolve_region(credentials, env)?;
    if mode == CredentialMode::Profile {
        // `now` is the profile branch's cache rule (`compute_expires_at`); the
        // static branch never reads the clock, so it is unused until a profile
        // resolver exists. Kept in the signature for that parity.
        let _ = now_ms;
        return Err(CredentialError::ProfileUnsupported);
    }
    let (access_key_id, secret_access_key, session_token) = read_static_credentials(credentials)?;
    Ok(AwsCredentials {
        access_key_id,
        secret_access_key,
        session_token,
        region,
        mode,
        // `present(readStaticCredentials(...), region, mode, null)`.
        expires_at: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env_with(region: Option<&str>) -> AwsEnv {
        AwsEnv {
            aws_region: region.map(str::to_string),
            aws_default_region: None,
        }
    }

    #[test]
    fn a_profile_wins_over_stray_static_keys() {
        let creds = json!({
            "apiKey": "secret",
            "providerSpecificData": { "accessKeyId": "AKIA", "profile": "dev" }
        });
        assert_eq!(
            detect_credential_mode(Some(&creds)),
            CredentialMode::Profile
        );
        // An empty profile string is falsy, so the static keys are used.
        let creds = json!({ "providerSpecificData": { "profile": "" } });
        assert_eq!(detect_credential_mode(Some(&creds)), CredentialMode::Static);
        assert_eq!(detect_credential_mode(None), CredentialMode::Static);
    }

    #[test]
    fn region_precedence_is_connection_then_env_then_default() {
        let creds = json!({ "providerSpecificData": { "region": " eu-west-1 " } });
        assert_eq!(
            resolve_region(Some(&creds), &env_with(Some("us-east-2"))),
            Ok("eu-west-1".into())
        );
        // A trailing space is a typo to absorb, not a failure.
        assert_eq!(
            resolve_region(None, &env_with(Some(" us-west-2 "))),
            Ok("us-west-2".into())
        );
        assert_eq!(
            resolve_region(None, &AwsEnv::default()),
            Ok("us-east-1".into())
        );
    }

    #[test]
    fn an_empty_or_malformed_region_is_rejected() {
        // "" is falsy in the source's `find`, so it falls through to the default.
        let creds = json!({ "providerSpecificData": { "region": "" } });
        assert_eq!(
            resolve_region(Some(&creds), &AwsEnv::default()),
            Ok("us-east-1".into())
        );

        // A hostname-shaped region is refused: it would redirect signed traffic.
        let creds = json!({ "providerSpecificData": { "region": "evil.com/x" } });
        let err = resolve_region(Some(&creds), &AwsEnv::default()).unwrap_err();
        assert!(matches!(err, CredentialError::InvalidRegion { .. }));
        assert!(err.message().contains("evil.com/x"));

        // Uppercase fails the pattern too.
        let creds = json!({ "providerSpecificData": { "region": "US-EAST-1" } });
        assert!(resolve_region(Some(&creds), &AwsEnv::default()).is_err());
    }

    #[test]
    fn static_credentials_need_both_keys() {
        let ok = json!({ "apiKey": "secret", "providerSpecificData": { "accessKeyId": "AKIA" } });
        assert_eq!(
            read_static_credentials(Some(&ok)),
            Ok(("AKIA".into(), "secret".into(), None))
        );
        let missing = json!({ "providerSpecificData": { "accessKeyId": "AKIA" } });
        assert_eq!(
            read_static_credentials(Some(&missing)),
            Err(CredentialError::StaticIncomplete)
        );
        let empty = json!({ "apiKey": "", "providerSpecificData": { "accessKeyId": "AKIA" } });
        assert_eq!(
            read_static_credentials(Some(&empty)),
            Err(CredentialError::StaticIncomplete)
        );
    }

    #[test]
    fn a_temporary_key_needs_its_session_token() {
        let missing =
            json!({ "apiKey": "s", "providerSpecificData": { "accessKeyId": "ASIAXYZ" } });
        assert_eq!(
            read_static_credentials(Some(&missing)),
            Err(CredentialError::TemporaryKeyWithoutSessionToken)
        );
        let ok = json!({
            "apiKey": "s",
            "providerSpecificData": { "accessKeyId": "ASIAXYZ", "sessionToken": "t" }
        });
        assert_eq!(
            read_static_credentials(Some(&ok)),
            Ok(("ASIAXYZ".into(), "s".into(), Some("t".into())))
        );
    }

    #[test]
    fn the_no_expiry_floor_is_a_minute_not_now() {
        // `now` would fail the entry's own `expiresAt > currentTime` check.
        assert_eq!(compute_expires_at(None, 1_000), 1_000 + 60_000);
        // A declared expiry keeps its refresh lead.
        assert_eq!(
            compute_expires_at(Some(10_000_000), 0),
            10_000_000 - 300_000
        );
    }

    #[test]
    fn static_resolution_carries_the_region_and_mode() {
        let creds = json!({
            "apiKey": "secret",
            "providerSpecificData": { "accessKeyId": "AKIA", "region": "us-west-2" }
        });
        let resolved = resolve_aws_credentials(Some(&creds), &AwsEnv::default(), 5).unwrap();
        assert_eq!(resolved.access_key_id, "AKIA");
        assert_eq!(resolved.region, "us-west-2");
        assert_eq!(resolved.mode, CredentialMode::Static);
        assert_eq!(resolved.expires_at, None);
    }

    #[test]
    fn the_probe_signs_a_get_on_the_control_plane_host() {
        let creds = json!({
            "apiKey": "secret",
            "providerSpecificData": { "accessKeyId": "AKIA", "region": "eu-west-1" }
        });
        match bedrock_probe_request(Some(&creds), &AwsEnv::default(), 0) {
            ProbeOutcome::Request { url, headers } => {
                // `bedrock.<region>`, not `bedrock-runtime.<region>`.
                assert_eq!(
                    url,
                    "https://bedrock.eu-west-1.amazonaws.com/foundation-models"
                );
                assert!(headers
                    .get("Authorization")
                    .is_some_and(|a| a.starts_with("AWS4-HMAC-SHA256 Credential=AKIA/")));
                assert!(headers.contains_key("x-amz-date"));
                assert!(headers.contains_key("host"));
            }
            other => panic!("expected a request, got {other:?}"),
        }
    }

    #[test]
    fn the_probe_reports_a_resolution_failure_instead_of_calling() {
        let creds = json!({ "providerSpecificData": { "accessKeyId": "AKIA" } });
        assert!(matches!(
            bedrock_probe_request(Some(&creds), &AwsEnv::default(), 0),
            ProbeOutcome::Invalid(_)
        ));
    }

    #[test]
    fn an_access_denied_probe_still_means_the_key_works() {
        // A key that may not list models is still a valid key.
        assert_eq!(
            bedrock_probe_verdict(false, 403, Some("AccessDeniedException:models"), None),
            (true, None)
        );
        assert_eq!(bedrock_probe_verdict(true, 200, None, None), (true, None));
    }

    #[test]
    fn other_failures_name_the_type_and_message() {
        let (valid, error) = bedrock_probe_verdict(
            false,
            403,
            Some("UnrecognizedClientException:x"),
            Some("bad token"),
        );
        assert!(!valid);
        assert_eq!(
            error.as_deref(),
            Some("AWS rejected the credentials (UnrecognizedClientException): bad token")
        );
        // No type header: fall back to the status.
        let (_, error) = bedrock_probe_verdict(false, 500, None, None);
        assert_eq!(
            error.as_deref(),
            Some("AWS rejected the credentials (HTTP 500)")
        );
    }

    #[test]
    fn profile_mode_is_refused_rather_than_guessed() {
        // The SDK resolver is not ported; guessing would sign with wrong credentials.
        let creds = json!({ "providerSpecificData": { "profile": "dev" } });
        assert_eq!(
            resolve_aws_credentials(Some(&creds), &AwsEnv::default(), 0),
            Err(CredentialError::ProfileUnsupported)
        );
        // The region is still validated first, as the source does.
        let creds = json!({ "providerSpecificData": { "profile": "dev", "region": "bad host" } });
        assert!(matches!(
            resolve_aws_credentials(Some(&creds), &AwsEnv::default(), 0),
            Err(CredentialError::InvalidRegion { .. })
        ));
    }
}
