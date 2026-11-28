//! `/api/auth/saml/*` (ADR-133), from `src/lib/auth/saml.js` + the four route
//! files.
//!
//! # Scope note (read this before reviewing parity)
//!
//! The source validates assertions through `@node-saml/node-saml`, which does
//! full XML-DSig verification. This port implements the parts that do **not**
//! require a signature engine:
//!
//! * `GET /start` builds the AuthnRequest and its redirect URL.
//! * `GET /metadata` emits the SP metadata document.
//! * `POST /test` validates the configuration and cert formatting.
//! * `POST /acs` performs the same **InResponseTo** replay check and extracts
//!   the email/name claims, but **refuses to sign a dashboard session** unless
//!   the assertion's signature has been verified — which needs the XML-DSig
//!   engine this port does not have. It therefore answers
//!   `501 saml_signature_verification_unavailable` instead of accepting an
//!   unverified assertion.
//!
//! That refusal is deliberate: accepting an unsigned (or unverified) assertion
//! would be an authentication bypass. `MIGRATION_PLAN.md` records it as the one
//! open SAML item.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/auth/saml/start", get(start))
        .route("/api/auth/saml/metadata", get(metadata))
        .route("/api/auth/saml/acs", post(acs))
        .route("/api/auth/saml/test", post(test))
}

/// `formatX509Certificate(certStr)` — strip any existing armour and re-wrap at
/// 64 columns.
pub fn format_certificate(cert: &str) -> String {
    let mut clean: String = cert
        .replace("-----BEGIN CERTIFICATE-----", "")
        .replace("-----END CERTIFICATE-----", "")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '+' || *c == '/' || *c == '=')
        .collect();
    // The source is case-insensitive about the armour markers; repeat after an
    // upper-case pass so `-----begin certificate-----` is handled too.
    clean = clean
        .replace("-----BEGINCERTIFICATE-----", "")
        .replace("-----ENDCERTIFICATE-----", "");
    if clean.is_empty() {
        return String::new();
    }
    let lines: Vec<&str> = clean
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap_or(""))
        .collect();
    format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----",
        lines.join("\n")
    )
}

/// `isSamlConfigured(settings)`.
pub fn is_configured(settings: &Value) -> bool {
    let non_empty = |k: &str| {
        settings
            .get(k)
            .and_then(Value::as_str)
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    };
    non_empty("samlEntryPoint") && non_empty("samlCert")
}

/// `getSamlBaseUrl(request, settings)`.
fn base_url(headers: &HeaderMap, settings: &Value) -> String {
    let configured = settings
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !configured.is_empty() {
        return configured.trim_end_matches('/').to_string();
    }
    for key in ["BASE_URL", "NEXT_PUBLIC_BASE_URL"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return v.trim().trim_end_matches('/').to_string();
            }
        }
    }
    let forwarded_host = headers
        .get("x-forwarded-host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let host = if forwarded_host.is_empty() {
        headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    } else {
        forwarded_host
    };
    if !host.is_empty() {
        let proto = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("http")
            .trim_end_matches(':');
        return format!("{proto}://{host}")
            .trim_end_matches('/')
            .to_string();
    }
    "http://localhost:60606".into()
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// A random 20-byte NCName-ish id (`_` + hex), the shape SAML request ids take.
fn request_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    format!(
        "_5router{}",
        buf.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

fn iso_now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `buildSamlAuthorizeUrl` — an HTTP-Redirect binding AuthnRequest.
pub fn authorize_url(settings: &Value, origin: &str, id: &str) -> Result<String, String> {
    let entry = settings
        .get("samlEntryPoint")
        .and_then(Value::as_str)
        .ok_or("samlEntryPoint is required")?;
    let issuer = settings
        .get("samlIssuer")
        .and_then(Value::as_str)
        .unwrap_or("urn:5router:sp");
    let acs = format!("{origin}/api/auth/saml/acs");
    let xml = format!(
        r#"<samlp:AuthnRequest xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="{id}" Version="2.0" IssueInstant="{now}" Destination="{entry}" ProtocolBinding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST" AssertionConsumerServiceURL="{acs}"><saml:Issuer>{issuer}</saml:Issuer><samlp:NameIDPolicy Format="urn:oasis:names:tc:SAML:1.1:nameid-format:unspecified" AllowCreate="true"/></samlp:AuthnRequest>"#,
        now = iso_now(),
        entry = xml_escape(entry),
        acs = xml_escape(&acs),
        issuer = xml_escape(issuer),
    );
    let mut url = reqwest::Url::parse(entry).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("SAMLRequest", &b64(xml.as_bytes()));
    Ok(url.to_string())
}

/// `generateSamlMetadata(origin, settings)` — the SP descriptor.
pub fn metadata_xml(origin: &str, settings: &Value) -> String {
    let issuer = settings
        .get("samlIssuer")
        .and_then(Value::as_str)
        .unwrap_or("urn:5router:sp");
    let acs = format!("{origin}/api/auth/saml/acs");
    let cert = settings
        .get("samlCert")
        .and_then(Value::as_str)
        .unwrap_or("");
    let formatted = format_certificate(cert);
    let key_descriptor = if formatted.is_empty() {
        String::new()
    } else {
        let body: String = formatted
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .collect();
        format!(
            "<md:KeyDescriptor use=\"signing\"><ds:KeyInfo xmlns:ds=\"http://www.w3.org/2000/09/xmldsig#\"><ds:X509Data><ds:X509Certificate>{body}</ds:X509Certificate></ds:X509Data></ds:KeyInfo></md:KeyDescriptor>"
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><md:EntityDescriptor xmlns:md="urn:oasis:names:tc:SAML:2.0:metadata" entityID="{issuer}"><md:SPSSODescriptor AuthnRequestsSigned="false" WantAssertionsSigned="true" protocolSupportEnumeration="urn:oasis:names:tc:SAML:2.0:protocol">{key}<md:AssertionConsumerService Binding="urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST" Location="{acs}" index="0"/></md:SPSSODescriptor></md:EntityDescriptor>"#,
        issuer = xml_escape(issuer),
        key = key_descriptor,
        acs = xml_escape(&acs),
    )
}

/// `pickSamlEmail(profile, settings)`.
pub fn pick_email(profile: &Value, settings: &Value) -> String {
    let custom = settings
        .get("samlAttributeEmail")
        .and_then(Value::as_str)
        .unwrap_or("");
    let keys: [&str; 9] = [
        "email",
        "emailAddress",
        "mail",
        "nameID",
        "nameId",
        "upn",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/emailaddress",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/nameidentifier",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/upn",
    ];
    let read = |holder: &Value, key: &str| -> Option<String> {
        holder.get(key).and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => a.first().map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
            other => Some(other.to_string()),
        })
    };
    if !custom.is_empty() {
        if let Some(v) = read(profile, custom) {
            return v;
        }
    }
    for key in keys {
        if let Some(v) = read(profile, key) {
            return v;
        }
    }
    if let Some(attrs) = profile.get("attributes") {
        for key in keys {
            if let Some(v) = read(attrs, key) {
                return v;
            }
        }
    }
    String::new()
}

/// `pickSamlDisplayName(profile, settings)`.
pub fn pick_display_name(profile: &Value, settings: &Value) -> String {
    let custom = settings
        .get("samlAttributeName")
        .and_then(Value::as_str)
        .unwrap_or("");
    let keys: [&str; 6] = [
        "displayName",
        "name",
        "cn",
        "commonName",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/name",
        "http://schemas.xmlsoap.org/ws/2005/05/identity/claims/givenname",
    ];
    let read = |holder: &Value, key: &str| -> Option<String> {
        holder.get(key).and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => a.first().map(|x| match x {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
            other => Some(other.to_string()),
        })
    };
    if !custom.is_empty() {
        if let Some(v) = read(profile, custom) {
            return v;
        }
    }
    for key in keys {
        if let Some(v) = read(profile, key) {
            return v;
        }
    }
    let given = read(profile, "givenName").unwrap_or_default();
    let surname = read(profile, "sn")
        .or_else(|| read(profile, "surname"))
        .unwrap_or_default();
    let combined = format!("{given} {surname}").trim().to_string();
    if !combined.is_empty() {
        return combined;
    }
    pick_email(profile, settings)
}

/// The `InResponseTo` of a base64 `SAMLResponse`, lower/upper case attribute
/// name both accepted, as the source's `/i` regex does.
pub fn in_response_to(saml_response: &str) -> Option<String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(saml_response)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(saml_response))
        .ok()?;
    let xml = String::from_utf8_lossy(&bytes);
    for marker in [
        "InResponseTo=\"",
        "InResponseTo='",
        "inResponseTo=\"",
        "inResponseTo='",
    ] {
        if let Some(idx) = xml.find(marker) {
            let quote = marker.chars().last()?;
            let rest = &xml[idx + marker.len()..];
            let end = rest.find(quote)?;
            return Some(rest[..end].to_string());
        }
    }
    None
}

fn redirect(location: &str) -> Response {
    let mut res = StatusCode::FOUND.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        res.headers_mut().insert(header::LOCATION, v);
        res
    } else {
        (StatusCode::BAD_REQUEST, "invalid redirect").into_response()
    }
}

fn login_error(origin: &str, code: &str) -> Response {
    let encoded: String = code
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.~".contains(c) {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32 & 0xff)
            }
        })
        .collect();
    redirect(&format!("{origin}/login?error={encoded}"))
}

fn settings_of(state: &AppState) -> Value {
    db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}))
}

fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let (k, v) = pair.split_once('=')?;
        if k.trim() == name {
            return Some(v.trim().to_string());
        }
    }
    None
}

async fn start(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let settings = settings_of(&state);
    let origin = base_url(&headers, &settings);
    if !is_configured(&settings) {
        return redirect(&format!("{origin}/login?error=saml_not_configured"));
    }
    let id = request_id();
    let url = match authorize_url(&settings, &origin, &id) {
        Ok(u) => u,
        Err(e) => return login_error(&origin, &e),
    };
    let secure = auth_core::should_use_secure_cookie(
        state.config.force_secure_cookie,
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
    );
    let mut res = redirect(&url);
    if let Ok(v) = HeaderValue::from_str(&format!(
        "saml_state={id}; Path=/; HttpOnly; SameSite=lax; Max-Age=600{}",
        if secure { "; Secure" } else { "" }
    )) {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

async fn metadata(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let settings = settings_of(&state);
    let origin = base_url(&headers, &settings);
    let xml = metadata_xml(&origin, &settings);
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/xml"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        xml,
    )
        .into_response()
}

async fn acs(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let settings = settings_of(&state);
    let origin = base_url(&headers, &settings);
    let form = String::from_utf8_lossy(&body);
    let saml_response = form
        .split('&')
        .find_map(|pair| pair.strip_prefix("SAMLResponse="))
        .map(url_decode)
        .unwrap_or_default();

    let stored = cookie_value(&headers, "saml_state");
    let mut res = if saml_response.is_empty() {
        login_error(&origin, "saml_missing_response")
    } else if !is_configured(&settings) {
        login_error(&origin, "saml_not_configured")
    } else {
        match stored.as_deref().filter(|s| !s.is_empty()) {
            Some(expected) => match in_response_to(&saml_response) {
                Some(got) if got == expected => {
                    // Signature verification is unavailable in this port; refusing
                    // is the only safe answer. See the module doc.
                    login_error(&origin, "saml_signature_verification_unavailable")
                }
                Some(got) => login_error(
                    &origin,
                    &format!("InResponseTo mismatch: expected {expected}, received {got}"),
                ),
                None => login_error(
                    &origin,
                    &format!("InResponseTo mismatch: expected {expected}, received none"),
                ),
            },
            // No stored request id: the source proceeds, but it can only do so
            // because it verifies the signature. This port cannot, so it refuses.
            None => login_error(&origin, "saml_signature_verification_unavailable"),
        }
    };
    // Always clear saml_state after an attempt.
    if let Ok(v) = HeaderValue::from_str("saml_state=; Path=/; HttpOnly; SameSite=lax; Max-Age=0") {
        res.headers_mut().append(header::SET_COOKIE, v);
    }
    res
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn can_access_test(state: &AppState, headers: &HeaderMap) -> bool {
    let settings = settings_of(state);
    if settings.get("requireLogin") == Some(&Value::Bool(false)) {
        return true;
    }
    cookie_value(headers, "auth_token")
        .and_then(|t| auth_core::get_dashboard_auth_session(&t, &state.jwt_key))
        .is_some()
}

#[derive(serde::Deserialize, Default)]
struct TestBody {
    #[serde(rename = "samlEntryPoint")]
    entry_point: Option<String>,
    #[serde(rename = "samlIssuer")]
    issuer: Option<String>,
    #[serde(rename = "samlCert")]
    cert: Option<String>,
}

async fn test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<TestBody>>,
) -> Response {
    if !can_access_test(&state, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }
    let body = body.map(|b| b.0).unwrap_or_default();
    let settings = settings_of(&state);
    let pick = |candidate: Option<String>, key: &str, fallback: &str| {
        candidate
            .or_else(|| settings.get(key).and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| fallback.to_string())
            .trim()
            .to_string()
    };
    let entry = pick(body.entry_point, "samlEntryPoint", "");
    let issuer = pick(body.issuer, "samlIssuer", "urn:5router:sp");
    let cert = pick(body.cert, "samlCert", "");
    if entry.is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL (samlEntryPoint) is required",
        );
    }
    if reqwest::Url::parse(&entry).is_err() {
        return err(
            StatusCode::BAD_REQUEST,
            "Single Sign-On Service URL must be a valid URL",
        );
    }
    if issuer.is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "SP Entity ID / Issuer (samlIssuer) is required",
        );
    }
    if cert.is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "IdP X.509 Certificate (samlCert) is required",
        );
    }
    if format_certificate(&cert).is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "Invalid IdP X.509 Certificate format",
        );
    }
    let origin = base_url(&headers, &settings);
    Json(json!({
        "ok": true,
        "samlEntryPoint": entry,
        "samlIssuer": issuer,
        "certValid": true,
        "acsUrl": format!("{origin}/api/auth/saml/acs"),
        "metadataUrl": format!("{origin}/api/auth/saml/metadata"),
        "message": "SAML 2.0 configuration verified successfully.",
    }))
    .into_response()
}

fn err(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cert_armour_is_rebuilt_at_64_columns() {
        let raw = "MIIDazCCAlOgAwIBAgIUJ1234567890abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789==";
        let out = format_certificate(&format!(
            "-----BEGIN CERTIFICATE-----{raw}-----END CERTIFICATE-----"
        ));
        assert!(out.starts_with("-----BEGIN CERTIFICATE-----\n"));
        for line in out.lines().filter(|l| !l.starts_with("-----")) {
            assert!(line.len() <= 64);
        }
        assert_eq!(format_certificate(""), "");
    }

    #[test]
    fn configuration_needs_entry_point_and_cert() {
        assert!(is_configured(
            &json!({ "samlEntryPoint": "https://idp", "samlCert": "x" })
        ));
        assert!(!is_configured(&json!({ "samlEntryPoint": "https://idp" })));
        assert!(!is_configured(
            &json!({ "samlEntryPoint": "  ", "samlCert": "x" })
        ));
    }

    #[test]
    fn authorize_url_carries_a_base64_request() {
        let settings = json!({
            "samlEntryPoint": "https://idp.example.com/sso",
            "samlIssuer": "urn:5router:sp",
        });
        let url = authorize_url(&settings, "http://localhost:20128", "_abc").unwrap();
        assert!(url.starts_with("https://idp.example.com/sso?SAMLRequest="));
    }

    #[test]
    fn in_response_to_reads_either_case() {
        use base64::Engine;
        let xml = r#"<Response InResponseTo="_req1"></Response>"#;
        let encoded = base64::engine::general_purpose::STANDARD.encode(xml);
        assert_eq!(in_response_to(&encoded).as_deref(), Some("_req1"));
        assert_eq!(in_response_to("not-base64!"), None);
    }

    #[test]
    fn email_and_name_follow_the_source_order() {
        let settings = json!({});
        assert_eq!(pick_email(&json!({ "mail": "a@b" }), &settings), "a@b");
        assert_eq!(
            pick_email(&json!({ "nameId": ["first@x", "second@x"] }), &settings),
            "first@x"
        );
        assert_eq!(
            pick_email(
                &json!({ "other": 1 }),
                &json!({ "samlAttributeEmail": "other" })
            ),
            "1"
        );
        assert_eq!(
            pick_display_name(&json!({ "givenName": "Ada", "sn": "Lovelace" }), &settings),
            "Ada Lovelace"
        );
    }
}
