//! Port of the pure half of `src/lib/oauth/kiroExternalIdp.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `validateMicrosoftTokenEndpoint(endpoint)` | [`validate_microsoft_token_endpoint`] |
//! | `normalizeScope(scopes)` | [`normalize_scope`] |
//! | `decodeJwtPayload(jwt)` (this module's copy) | [`decode_external_idp_jwt_payload`] |
//! | `buildExternalIdpRefreshParams(refreshToken, psd)` | [`build_external_idp_refresh_params`] |
//!
//! **Not ported:** `normalizeKiroExternalIdpAuth` and `resolveExpiresAt`. Both
//! read `Date.now()` (a clock) and the importer route owns persisting the
//! connection, so they stay in JavaScript until a caller with an injected clock
//! exists (ADR-013's precedent, same as `openai_to_kiro`'s `now_ms`).
//!
//! # Why this has its own JWT decoder
//!
//! `kiroExternalIdp.decodeJwtPayload` is **not** `web_identity.decodeJwtPayload`:
//! it requires exactly three segments (web_identity accepts two), never strips a
//! `base64-` prefix, and translates the URL-safe alphabet before decoding.
//! `providerHelpers.decodeJwtPayload` is a third, nearly identical variant.
//! Porting the wrong one would change behaviour, so the source is followed here
//! and the divergence is recorded in the ADR rather than deduplicated away.
//!
//! # Fidelity
//!
//! - `validateMicrosoftTokenEndpoint` returns `new URL(text).toString()`, i.e.
//!   the **normalised** serialisation, not the trimmed input.
//! - `normalizeScope` trims each element and joins the survivors with a space.
//! - `buildExternalIdpRefreshParams` spreads `providerSpecificData` first, so an
//!   existing `clientId`/`tokenEndpoint`/`scope` key is overwritten while any
//!   other key survives.

use serde_json::{json, Map, Value};
use url::Url;

use crate::base64_node;
use crate::kiro_external_idp_error::Error;

/// Hosts `MICROSOFT_TOKEN_ENDPOINT_HOSTS` allows, already lowercased.
const MICROSOFT_TOKEN_ENDPOINT_HOSTS: [&str; 3] = [
    "login.microsoftonline.com",
    "login.microsoft.com",
    "login.windows.net",
];

/// `normalizeString(value)` — a string is trimmed, anything else is `""`.
///
/// A raw `&str` can only be a string, so the `typeof` branch never fires for a
/// typed caller; [`normalize_string_value`] covers the `Value` entry points.
pub fn normalize_string(value: &str) -> &str {
    js_trim(value)
}

/// `typeof value === "string" ? value.trim() : ""`.
pub fn normalize_string_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => js_trim(s).to_string(),
        _ => String::new(),
    }
}

/// `String.prototype.trim` — the JS WhiteSpace + LineTerminator set.
fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_whitespace)
}

fn is_js_whitespace(c: char) -> bool {
    matches!(c,
        '\u{0009}'..='\u{000d}' | '\u{0020}' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// `validateMicrosoftTokenEndpoint(rawEndpoint)`.
///
/// Errors are the source's own messages, in its own check order: required,
/// valid URL, https, allow-listed host.
pub fn validate_microsoft_token_endpoint(raw_endpoint: Option<&Value>) -> Result<String, Error> {
    let token_endpoint = normalize_string_value(raw_endpoint);
    if token_endpoint.is_empty() {
        return Err(Error::required());
    }

    // `new URL(...)` — a relative or schemeless string throws.
    let parsed = Url::parse(&token_endpoint).map_err(|_| Error::invalid_url())?;
    if parsed.scheme() != "https" {
        return Err(Error::not_https());
    }
    let host = parsed.host_str().map(str::to_lowercase).unwrap_or_default();
    if !MICROSOFT_TOKEN_ENDPOINT_HOSTS.contains(&host.as_str()) {
        return Err(Error::not_microsoft());
    }

    Ok(parsed.to_string())
}

/// `normalizeScope(scopes)`.
///
/// An array keeps only non-empty trimmed strings, joined by a single space; any
/// other value is normalised like one string (so a non-string is `""`).
pub fn normalize_scope(scopes: Option<&Value>) -> String {
    match scopes {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| normalize_string_value(Some(item)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        other => normalize_string_value(other),
    }
}

/// `decodeJwtPayload(jwt)` as `kiroExternalIdp.js` defines it.
///
/// `None` is the source's `null`: a non-string, a segment count other than
/// three, an undecodable body, or a body that is not JSON.
pub fn decode_external_idp_jwt_payload(jwt: Option<&Value>) -> Option<Value> {
    let Some(Value::String(jwt)) = jwt else {
        return None;
    };
    if jwt.is_empty() {
        return None;
    }
    let parts: Vec<&str> = jwt.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let base64 = parts[1].replace('-', "+").replace('_', "/");
    let padding = (4 - (base64.len() % 4)) % 4;
    let padded = format!("{base64}{}", "=".repeat(padding));
    let bytes = base64_node::decode(&padded);
    // `Buffer.from(...).toString("utf8")` never throws; invalid UTF-8 is
    // replaced. `JSON.parse` then fails on anything that is not JSON.
    let text = String::from_utf8_lossy(&bytes).to_string();
    serde_json::from_str::<Value>(&text).ok()
}

/// `resolveExpiresAt(input)`.
///
/// The source's three branches, in order:
///
/// 1. `input.expired || input.expires_at || input.expiresAt` — the first
///    **truthy** raw value; a `new Date` that parses wins.
/// 2. `Number(input.expires_in || input.expiresIn || 0)` when finite and `> 0`
///    — `now + expiresIn * 1000`.
/// 3. the `exp` claim of `access_token || accessToken`'s JWT payload.
/// 4. otherwise `now + DEFAULT_EXPIRES_IN * 1000`.
///
/// `now_ms` is injected, never read. Every branch ends in
/// `new Date(x).toISOString()`, so the return is always an ISO string.
pub fn resolve_expires_at(input: Option<&Value>, now_ms: i64) -> String {
    let field = |names: &[&str]| -> Option<&Value> {
        let object = input?.as_object()?;
        names
            .iter()
            .filter_map(|name| object.get(*name))
            .find(|value| js_truthy(value))
    };

    // 1. An explicit absolute expiry.
    if let Some(explicit) = field(&["expired", "expires_at", "expiresAt"]) {
        if let Some(millis) = date_value_to_millis(explicit) {
            if let Some(iso) = js_date_core::iso_from_millis(millis) {
                return iso;
            }
        }
    }

    // 2. A relative lifetime in seconds.
    let expires_in = field(&["expires_in", "expiresIn"])
        .map(js_number_core::js_to_number)
        .unwrap_or(0.0);
    if expires_in.is_finite() && expires_in > 0.0 {
        return iso_or_fallback(now_ms as f64 + expires_in * 1000.0);
    }

    // 3. The access token's `exp` claim.
    let token = field(&["access_token", "accessToken"]);
    if let Some(payload) = decode_external_idp_jwt_payload(token) {
        if let Some(exp) = payload.get("exp").filter(|value| js_truthy(value)) {
            return iso_or_fallback(js_number_core::js_to_number(exp) * 1000.0);
        }
    }

    // 4. The default lifetime.
    iso_or_fallback(now_ms as f64 + DEFAULT_EXPIRES_IN as f64 * 1000.0)
}

/// `DEFAULT_EXPIRES_IN`.
const DEFAULT_EXPIRES_IN: i64 = 3600;

/// An invalid `Date` in the last-resort branches would throw; the source never
/// reaches that from realistic input, so `now` is echoed rather than panicking.
fn iso_or_fallback(millis: f64) -> String {
    js_date_core::iso_from_millis(millis)
        .or_else(|| js_date_core::iso_from_millis(0.0))
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".to_string())
}

/// `new Date(value).getTime()` for the values `resolveExpiresAt` sees.
///
/// A number is a Unix timestamp in **ms or s** (`parseResetTime`'s rule is the
/// only one the source applies here — `new Date(1800000000)` is seconds-magnitude
/// only because it lands in January 1970). ISO strings are parsed by the shared
/// `usage-models-core` helper's rules; anything unparseable is `None`.
fn date_value_to_millis(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => Some(n.as_f64()?),
        Value::String(_) | Value::Bool(_) | Value::Array(_) => {
            usage_models_core::parse_reset_time(Some(value))
                .and_then(|iso| iso_string_to_millis(&iso))
        }
        _ => None,
    }
}

/// Turn an already-serialised ISO string back into millis.
fn iso_string_to_millis(iso: &str) -> Option<f64> {
    let (date, time) = iso.split_once('T')?;
    let date_parts: Vec<i64> = date
        .split('-')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let time = time.trim_end_matches('Z');
    let (hms, frac) = match time.split_once('.') {
        Some((hms, frac)) => (hms, frac),
        None => (time, "0"),
    };
    let hms_parts: Vec<i64> = hms
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    if date_parts.len() != 3 || hms_parts.len() != 3 {
        return None;
    }
    let millis: i64 = frac.parse().ok()?;
    Some(
        js_date_core::civil_to_millis(
            date_parts[0],
            date_parts[1],
            date_parts[2],
            hms_parts[0],
            hms_parts[1],
            hms_parts[2],
        ) as f64
            + millis as f64,
    )
}

/// The result of [`build_external_idp_refresh_params`].
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalIdpRefreshParams {
    /// `new URL(...).toString()`.
    pub token_endpoint: String,
    /// `new URLSearchParams({...}).toString()`.
    pub body: String,
    /// `providerSpecificData` spread, then the four overridden keys.
    pub provider_specific_data: Value,
}

/// `buildExternalIdpRefreshParams(refreshToken, providerSpecificData = {})`.
///
/// The `||` chains pick the first **truthy raw** value and only then normalise
/// it, so a truthy non-string (`clientId: 5`) wins the chain and then normalises
/// to `""` and fails the guard — it does not fall through to `client_id`.
///
/// `refreshToken` is different: it is guarded by raw truthiness but written to
/// the body **raw**, i.e. `URLSearchParams` stringifies it. A whitespace-only
/// token survives (`"  "` → `++`), and `5` becomes `5`.
pub fn build_external_idp_refresh_params(
    refresh_token: Option<&Value>,
    provider_specific_data: Option<&Value>,
) -> Result<ExternalIdpRefreshParams, Error> {
    let psd = match provider_specific_data {
        // A default parameter applies to `undefined` only, so `null` stays null.
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(Value::Null) => return Err(Error::null_psd()),
        // A non-object, non-null value reads every key as `undefined`.
        Some(_) => Map::new(),
    };
    // `a || b`: the first truthy raw value, whatever its type.
    let pick = |first: &str, second: &str| {
        psd.get(first)
            .filter(|v| js_truthy(v))
            .or_else(|| psd.get(second).filter(|v| js_truthy(v)))
    };

    let client_id = normalize_string_value(pick("clientId", "client_id"));
    let token_endpoint =
        validate_microsoft_token_endpoint(pick("tokenEndpoint", "token_endpoint"))?;
    let scope = normalize_scope(pick("scope", "scopes"));

    if !refresh_token.is_some_and(js_truthy) {
        return Err(Error::refresh_token_required());
    }
    if client_id.is_empty() {
        return Err(Error::client_id_required());
    }
    if scope.is_empty() {
        return Err(Error::scope_required());
    }

    let refresh_token_text = js_string(refresh_token.unwrap_or(&Value::Null));
    let body = [
        ("grant_type", "refresh_token".to_string()),
        ("client_id", client_id.clone()),
        ("refresh_token", refresh_token_text),
        ("scope", scope.clone()),
    ]
    .iter()
    .map(|(key, value)| format!("{}={}", key, form_encode(value)))
    .collect::<Vec<_>>()
    .join("&");

    let mut merged = psd;
    merged.insert("authMethod".into(), json!("external_idp"));
    merged.insert("clientId".into(), json!(client_id));
    merged.insert("tokenEndpoint".into(), json!(token_endpoint));
    merged.insert("scope".into(), json!(scope));

    Ok(ExternalIdpRefreshParams {
        token_endpoint,
        body,
        provider_specific_data: Value::Object(merged),
    })
}

/// `String(value)` — what `URLSearchParams` writes for a non-string value.
fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => js_number_core::js_number_to_string(n),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_string(),
    }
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

/// `URLSearchParams` form encoding.
fn form_encode(value: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Borrow a temporary for the duration of one assertion.
    fn url(value: &str) -> Value {
        json!(value)
    }

    fn as_opt(value: &Value) -> Option<&Value> {
        Some(value)
    }

    #[test]
    fn a_valid_microsoft_endpoint_is_normalised() {
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url(
                "https://login.microsoftonline.com/t/oauth2/v2.0/token"
            )))
            .unwrap(),
            "https://login.microsoftonline.com/t/oauth2/v2.0/token"
        );
        // Host case and the default https port are normalised away.
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url(
                "HTTPS://Login.MicrosoftOnline.COM/A/B"
            )))
            .unwrap(),
            "https://login.microsoftonline.com/A/B"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url(
                "https://login.microsoftonline.com:443/x"
            )))
            .unwrap(),
            "https://login.microsoftonline.com/x"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url(
                "  https://login.microsoftonline.com/a  "
            )))
            .unwrap(),
            "https://login.microsoftonline.com/a"
        );
    }

    #[test]
    fn endpoint_errors_keep_their_source_messages_and_order() {
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url("")))
                .unwrap_err()
                .message(),
            "token_endpoint is required"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url("   ")))
                .unwrap_err()
                .message(),
            "token_endpoint is required"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(None)
                .unwrap_err()
                .message(),
            "token_endpoint is required"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url("not a url")))
                .unwrap_err()
                .message(),
            "token_endpoint must be a valid URL"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url("http://login.microsoftonline.com/x")))
                .unwrap_err()
                .message(),
            "token_endpoint must use https"
        );
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url("https://evil.com/x")))
                .unwrap_err()
                .message(),
            "token_endpoint must be a Microsoft login endpoint"
        );
        // A subdomain is not in the allow-list.
        assert_eq!(
            validate_microsoft_token_endpoint(as_opt(&url(
                "https://sub.login.microsoftonline.com/x"
            )))
            .unwrap_err()
            .message(),
            "token_endpoint must be a Microsoft login endpoint"
        );
    }

    #[test]
    fn scope_normalisation_trims_and_joins() {
        assert_eq!(normalize_scope(Some(&json!(["a", "b"]))), "a b");
        assert_eq!(normalize_scope(Some(&json!(["a", "", "b"]))), "a b");
        assert_eq!(normalize_scope(Some(&json!(["  a  ", "b "]))), "a b");
        assert_eq!(normalize_scope(Some(&json!([]))), "");
        assert_eq!(normalize_scope(Some(&json!("  a  "))), "a");
        assert_eq!(normalize_scope(Some(&json!(5))), "");
        assert_eq!(normalize_scope(None), "");
        // Only strings survive the array mapping.
        assert_eq!(normalize_scope(Some(&json!([null, "x"]))), "x");
        assert_eq!(normalize_scope(Some(&json!(["a", 5]))), "a");
    }

    #[test]
    fn three_segment_jwts_decode_and_everything_else_is_null() {
        let payload = json!({"email": "e@x"});
        let encoded = base64url(serde_json::to_string(&payload).unwrap().as_bytes());
        let jwt = format!("x.{encoded}.y");
        assert_eq!(
            decode_external_idp_jwt_payload(Some(&json!(jwt))).unwrap(),
            payload
        );

        assert!(decode_external_idp_jwt_payload(None).is_none());
        assert!(decode_external_idp_jwt_payload(Some(&json!(""))).is_none());
        assert!(decode_external_idp_jwt_payload(Some(&json!("a.b"))).is_none());
        assert!(decode_external_idp_jwt_payload(Some(&json!("abc"))).is_none());
        assert!(decode_external_idp_jwt_payload(Some(&json!("x..y"))).is_none());
        assert!(decode_external_idp_jwt_payload(Some(&json!(5))).is_none());
        // Four segments is not three.
        assert!(decode_external_idp_jwt_payload(Some(&json!("a.b.c.d"))).is_none());
        // Decodable but not JSON.
        let not_json = format!("x.{}.y", base64url(b"notjson"));
        assert!(decode_external_idp_jwt_payload(Some(&json!(not_json))).is_none());
    }

    fn base64url(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[n as usize & 63] as char);
            }
        }
        out
    }

    #[test]
    fn refresh_params_merge_the_source_fields() {
        let psd = json!({"client_id": " c ", "token_endpoint": "https://login.microsoftonline.com/t/x", "scopes": ["a", "b"]});
        let built = build_external_idp_refresh_params(Some(&json!("rt")), Some(&psd)).unwrap();
        assert_eq!(
            built.token_endpoint,
            "https://login.microsoftonline.com/t/x"
        );
        assert_eq!(
            built.body,
            "grant_type=refresh_token&client_id=c&refresh_token=rt&scope=a+b"
        );
        assert_eq!(
            built.provider_specific_data["authMethod"],
            json!("external_idp")
        );
        assert_eq!(built.provider_specific_data["clientId"], json!("c"));
        assert_eq!(built.provider_specific_data["scope"], json!("a b"));
        // The original keys survive the spread.
        assert_eq!(built.provider_specific_data["client_id"], json!(" c "));
        assert_eq!(built.provider_specific_data["scopes"], json!(["a", "b"]));
    }

    #[test]
    fn refresh_params_error_in_the_source_order() {
        let good = json!({"clientId": "c", "tokenEndpoint": "https://login.microsoftonline.com/t/x", "scope": "s"});
        assert_eq!(
            build_external_idp_refresh_params(Some(&json!("")), Some(&good))
                .unwrap_err()
                .message(),
            "refresh token is required"
        );
        assert_eq!(
            build_external_idp_refresh_params(
                Some(&json!("rt")),
                Some(
                    &json!({"tokenEndpoint": "https://login.microsoftonline.com/t/x", "scope": "s"})
                )
            )
            .unwrap_err()
            .message(),
            "clientId is required for external_idp refresh"
        );
        assert_eq!(
            build_external_idp_refresh_params(Some(&json!("rt")), Some(&json!({"clientId": "c", "tokenEndpoint": "https://login.microsoftonline.com/t/x"})))
                .unwrap_err()
                .message(),
            "scope is required for external_idp refresh"
        );
        assert_eq!(
            build_external_idp_refresh_params(
                Some(&json!("rt")),
                Some(&json!({"clientId": "c", "scope": "s"}))
            )
            .unwrap_err()
            .message(),
            "token_endpoint is required"
        );
        assert!(build_external_idp_refresh_params(Some(&json!("rt")), Some(&Value::Null)).is_err());
        // An omitted argument is `{}`, not `null`.
        assert!(build_external_idp_refresh_params(Some(&json!("rt")), None).is_err());
    }

    // Expected values measured from the live source with `Date.now` pinned to
    // NOW via the crosscheck oracle.
    const NOW: i64 = 1_785_000_000_000;

    fn iso(ms: i64) -> String {
        js_date_core::iso_from_millis(ms as f64).unwrap()
    }

    fn jwt_with(payload: &str) -> String {
        format!("h.{}.s", base64url(payload.as_bytes()))
    }

    #[test]
    fn expiry_falls_through_to_the_default_lifetime() {
        assert_eq!(
            resolve_expires_at(Some(&json!({})), NOW),
            iso(NOW + 3_600_000)
        );
    }

    #[test]
    fn an_explicit_expiry_is_absolute() {
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_at": "2027-01-15T10:00:00Z"})), NOW),
            "2027-01-15T10:00:00.000Z"
        );
        // A bare number is a Date value in ms (the source does not scale it).
        assert_eq!(
            resolve_expires_at(Some(&json!({"expiresAt": 1_800_000_000_000i64})), NOW),
            "2027-01-15T08:00:00.000Z"
        );
        // `expired` is checked first.
        assert_eq!(
            resolve_expires_at(
                Some(&json!({"expired": "2027-01-15T10:00:00Z", "expires_in": 60})),
                NOW
            ),
            "2027-01-15T10:00:00.000Z"
        );
    }

    #[test]
    fn a_relative_lifetime_wins_over_the_token_claim() {
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_in": 3600})), NOW),
            iso(NOW + 3_600_000)
        );
        assert_eq!(
            resolve_expires_at(Some(&json!({"expiresIn": "7200"})), NOW),
            iso(NOW + 7_200_000)
        );
        // 0 and negatives fall through.
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_in": 0})), NOW),
            iso(NOW + 3_600_000)
        );
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_in": -5})), NOW),
            iso(NOW + 3_600_000)
        );
        // A non-numeric string is NaN and falls through.
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_in": "abc"})), NOW),
            iso(NOW + 3_600_000)
        );
    }

    #[test]
    fn a_truthy_but_invalid_explicit_value_falls_through() {
        assert_eq!(
            resolve_expires_at(
                Some(&json!({"expires_at": "bogus", "expires_in": 3600})),
                NOW
            ),
            iso(NOW + 3_600_000)
        );
        // An empty string and 0 are falsy, so `expires_in` is used.
        assert_eq!(
            resolve_expires_at(Some(&json!({"expires_at": ""})), NOW),
            iso(NOW + 3_600_000)
        );
    }

    #[test]
    fn the_access_token_claim_is_the_third_choice() {
        let jwt = jwt_with("{\"exp\":1900000000}");
        assert_eq!(
            resolve_expires_at(Some(&json!({"access_token": jwt})), NOW),
            "2030-03-17T17:46:40.000Z"
        );
        // `exp: 0` is falsy and falls through to the default.
        let zero = jwt_with("{\"exp\":0}");
        assert_eq!(
            resolve_expires_at(Some(&json!({"accessToken": zero})), NOW),
            iso(NOW + 3_600_000)
        );
        // A payload without `exp`, or a non-JWT token, falls through.
        let no_exp = jwt_with("{}");
        assert_eq!(
            resolve_expires_at(Some(&json!({"access_token": no_exp})), NOW),
            iso(NOW + 3_600_000)
        );
        assert_eq!(
            resolve_expires_at(Some(&json!({"access_token": "notajwt"})), NOW),
            iso(NOW + 3_600_000)
        );
    }

    #[test]
    fn no_input_uses_the_default() {
        assert_eq!(resolve_expires_at(None, NOW), iso(NOW + 3_600_000));
    }
}
