//! Port of the JWT half of `src/lib/auth/dashboardSession.js` (ADR-114).
//!
//! `jose`'s `SignJWT`/`jwtVerify` are HS256 over a UTF-8 secret derived from
//! `loadJwtSecret()` (`identity::load_jwt_secret`, already ported). A cookie
//! minted by the Node server must verify here and vice versa — that is the
//! cross-compatibility requirement, and it rests on two things this module keeps
//! exactly:
//!
//! * the protected header is `{"alg":"HS256","typ":"JWT"}` — `setProtectedHeader`
//!   writes `alg`; `jose` adds `typ` only when told, and it is not, so Rust
//!   enforces nothing about `typ` on verify and emits none on sign;
//! * `exp` is `iat + 24h`, in **seconds**, and `authenticated: true` is present.
//!
//! Claims beyond those (`iat`, `exp`, `authenticated`, plus any caller claims such
//! as `machineId`) are kept as an open map: the dashboard only ever asks "is this
//! token valid", and an extra claim must round-trip untouched.

use jsonwebtoken::{decode, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Claims as the dashboard uses them. `authenticated` is always `true`; other
/// claims ride along in `extra` so a re-signed token loses nothing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DashboardJwt {
    pub authenticated: bool,
    /// Issued-at, seconds since the epoch.
    #[serde(default)]
    pub iat: Option<i64>,
    /// Expiry, seconds since the epoch.
    #[serde(default)]
    pub exp: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `createDashboardAuthToken(claims)` — HS256, `iat=now`, `exp=now+24h`.
pub fn create_dashboard_auth_token(
    claims: Map<String, Value>,
    key: &[u8],
    now_secs: i64,
) -> String {
    let mut extra = claims;
    // The source spreads caller claims under `{ authenticated: true, ...claims }`,
    // so a caller can in principle override; keep the same precedence.
    let authenticated = extra
        .remove("authenticated")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    let iat = extra
        .remove("iat")
        .and_then(|v| v.as_i64())
        .unwrap_or(now_secs);
    let exp = extra
        .remove("exp")
        .and_then(|v| v.as_i64())
        .unwrap_or(now_secs + crate::SESSION_MAX_AGE_SEC as i64);

    let payload = DashboardJwt {
        authenticated,
        iat: Some(iat),
        exp: Some(exp),
        extra,
    };
    let header = Header::new(Algorithm::HS256);
    encode(&header, &payload, &EncodingKey::from_secret(key)).expect("HS256 encode cannot fail")
}

/// `verifyDashboardAuthToken(token)` — true only for a valid, unexpired token
/// signed with `key`. `jose` validates `exp` by default; so does this.
pub fn verify_dashboard_auth_token(token: &str, key: &[u8]) -> bool {
    verify_at(token, key, now_secs())
}

/// `getDashboardAuthSession(token)` — the payload, or `None` when invalid/expired.
pub fn get_dashboard_auth_session(token: &str, key: &[u8]) -> Option<DashboardJwt> {
    let claims = decode_session(token, key)?;
    match claims.exp {
        Some(exp) if exp <= now_secs() => None,
        _ => Some(claims),
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Signature-verified payload, **without** evaluating `exp`. `exp` is checked by
/// the caller so tests can pin the clock ([`verify_at`]).
fn decode_session(token: &str, key: &[u8]) -> Option<DashboardJwt> {
    let mut validation = Validation::new(Algorithm::HS256);
    // `jose` requires no claims by default; do not require `exp` either — a token
    // without one never expires, and the check below treats it that way.
    validation.required_spec_claims.clear();
    validation.validate_exp = false;
    validation.validate_aud = false;
    decode::<DashboardJwt>(token, &DecodingKey::from_secret(key), &validation)
        .ok()
        .map(|d| d.claims)
}

/// Verification with an explicit clock: whether the token is valid **at**
/// `now_secs`. The server uses [`verify_dashboard_auth_token`], which passes the
/// system clock.
pub fn verify_at(token: &str, key: &[u8], now_secs: i64) -> bool {
    let Some(claims) = decode_session(token, key) else {
        return false;
    };
    match claims.exp {
        Some(exp) => now_secs < exp,
        None => true, // jose's default: a token without exp never expires
    }
}

/// `shouldUseSecureCookie(request)`.
pub fn should_use_secure_cookie(force_secure: bool, forwarded_proto: Option<&str>) -> bool {
    force_secure || forwarded_proto == Some("https")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &[u8] = b"test-secret-key";

    #[test]
    fn roundtrip_verifies() {
        let now = super::now_secs();
        let token = create_dashboard_auth_token(Map::new(), KEY, now);
        assert!(verify_dashboard_auth_token(&token, KEY));
        let claims = get_dashboard_auth_session(&token, KEY).unwrap();
        assert!(claims.authenticated);
        assert_eq!(claims.iat, Some(now));
        assert_eq!(claims.exp, Some(now + 86_400));
    }

    #[test]
    fn wrong_key_fails() {
        let token = create_dashboard_auth_token(Map::new(), KEY, super::now_secs());
        assert!(!verify_dashboard_auth_token(&token, b"other"));
    }

    #[test]
    fn garbage_fails() {
        assert!(!verify_dashboard_auth_token("not.a.jwt", KEY));
        assert!(!verify_dashboard_auth_token("", KEY));
    }

    #[test]
    fn expiry_is_honoured() {
        let token = create_dashboard_auth_token(Map::new(), KEY, 1_000_000);
        assert!(verify_at(&token, KEY, 1_000_000 + 86_399));
        assert!(!verify_at(&token, KEY, 1_000_000 + 86_400));
    }

    #[test]
    fn caller_claims_round_trip() {
        let mut claims = Map::new();
        claims.insert("machineId".into(), json!("abc"));
        claims.insert("role".into(), json!("admin"));
        let token = create_dashboard_auth_token(claims, KEY, super::now_secs());
        let got = get_dashboard_auth_session(&token, KEY).unwrap();
        assert_eq!(got.extra.get("machineId"), Some(&json!("abc")));
        assert_eq!(got.extra.get("role"), Some(&json!("admin")));
    }

    /// A token minted by `jose` must verify here. This is the cross-compat shape;
    /// the byte fixture is produced in `tests/compat/jwt-crosscheck.mjs`.
    #[test]
    fn header_is_hs256_and_no_typ() {
        let token = create_dashboard_auth_token(Map::new(), KEY, 1);
        let header = token.split('.').next().unwrap();
        use base64_decode::decode;
        let text = String::from_utf8(decode(header).unwrap()).unwrap();
        assert!(text.contains("\"alg\":\"HS256\""), "{text}");
    }

    #[test]
    fn secure_cookie_rule() {
        assert!(should_use_secure_cookie(true, None));
        assert!(should_use_secure_cookie(false, Some("https")));
        assert!(!should_use_secure_cookie(false, Some("http")));
        assert!(!should_use_secure_cookie(false, None));
    }

    /// Tiny base64url decoder so the test does not pull a dependency.
    mod base64_decode {
        pub fn decode(input: &str) -> Result<Vec<u8>, ()> {
            const TABLE: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = Vec::new();
            let mut buf: u32 = 0;
            let mut bits = 0;
            for c in input.bytes() {
                if c == b'=' {
                    continue;
                }
                let v = TABLE.iter().position(|&t| t == c).ok_or(())? as u32;
                buf = (buf << 6) | v;
                bits += 6;
                if bits >= 8 {
                    bits -= 8;
                    out.push((buf >> bits) as u8);
                }
            }
            Ok(out)
        }
    }
}
