//! Port of the pure half of `open-sse/services/webIdentity.js` and
//! `open-sse/services/grokTlsClient.js`.
//!
//! | JS | Rust |
//! |---|---|
//! | `webIdentity.cookieJar(raw)` | [`cookie_jar`] |
//! | `webIdentity.decodeJwtPayload(token)` | [`decode_jwt_payload`] |
//! | `webIdentity.hasWebIdentityProbe(id)` | [`has_web_identity_probe`] |
//! | `grokTlsClient.isCloudflareChallenge(text)` | [`is_cloudflare_challenge`] |
//! | `grokTlsClient.GROK_TLS_USER_AGENT` | [`GROK_TLS_USER_AGENT`] |
//!
//! **Not ported:** `fetchWebIdentity` and every `PROBES` entry (network), and
//! `grokTlsFetch` (a TLS-impersonating HTTP client).
//!
//! # Parity notes
//!
//! - `cookieJar` splits on `;` and needs a `=` at index `> 0`, so `"=v"` and a
//!   fragment without `=` are both skipped. A repeated name keeps the **last**
//!   value (`Map.set`).
//! - `decodeJwtPayload` strips a leading `base64-` prefix, pads to a multiple of
//!   four, base64-decodes, and parses JSON. **Any** failure returns `null`, and
//!   so does a payload that decodes to a non-object JSON scalar only if the
//!   source's `JSON.parse` would return one — it would, so those are returned.
//! - `hasWebIdentityProbe` is `Object.hasOwn`, so an inherited name
//!   (`"constructor"`) is **false**, unlike the `getWebLoginConfig` divergence.

use serde_json::Value;

/// `GROK_TLS_USER_AGENT` — must match the browser that earned `cf_clearance`.
pub const GROK_TLS_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";

/// The provider ids `PROBES` declares.
pub const PROBE_PROVIDERS: [&str; 6] = [
    "deepseek-web",
    "chatgpt-web",
    "grok-web",
    "gemini-web",
    "muse-web",
    "uc-web",
];

/// `cookieJar(raw)`.
///
/// `String(raw || "")` — `None` and an empty string both produce an empty jar.
///
/// A JS `Map` keeps **insertion order**, and a repeated name updates its value
/// **in place**, so the position of the first occurrence is kept. A sorted map
/// would reorder the entries, which the crosscheck catches.
pub fn cookie_jar(raw: Option<&str>) -> Vec<(String, String)> {
    let mut jar: Vec<(String, String)> = Vec::new();
    for part in raw.unwrap_or("").split(';') {
        // `part.indexOf("=")`; `eq <= 0` skips a missing `=` and a leading one.
        let Some(eq) = part.find('=') else { continue };
        if eq == 0 {
            continue;
        }
        let name = part[..eq].trim().to_string();
        let value = part[eq + 1..].trim().to_string();
        match jar.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, slot)) => *slot = value,
            None => jar.push((name, value)),
        }
    }
    jar
}

/// `decodeJwtPayload(token)` — the parsed payload, or `None` on any failure.
pub fn decode_jwt_payload(token: Option<&str>) -> Option<Value> {
    let raw = token.unwrap_or("");
    let stripped = raw.strip_prefix("base64-").unwrap_or(raw);
    // `stripped.split(".")[1]` — an absent second segment is `undefined`.
    let segment = stripped.split('.').nth(1)?;
    if segment.is_empty() {
        return None;
    }
    // `b64 + "=".repeat((4 - (b64.length % 4)) % 4)` — length in UTF-16 units;
    // for base64 text that is the byte length.
    let padding = (4 - (segment.len() % 4)) % 4;
    let padded = format!("{segment}{}", "=".repeat(padding));
    let bytes = crate::base64_node::decode(&padded);
    if bytes.is_empty() {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

/// `hasWebIdentityProbe(providerId)` — `Object.hasOwn(PROBES, id)`.
///
/// Own keys only: `"constructor"`, `"toString"` and `"__proto__"` are **false**.
pub fn has_web_identity_probe(provider_id: &str) -> bool {
    PROBE_PROVIDERS.contains(&provider_id)
}

/// `isCloudflareChallenge(text)`.
///
/// `typeof text === "string"` is the caller's responsibility here; the flag is
/// case-insensitive and matches `just a moment`, `attention required` or
/// `cf-mitigated` anywhere in the body.
pub fn is_cloudflare_challenge(text: &str) -> bool {
    let lowered = text.to_lowercase();
    lowered.contains("just a moment")
        || lowered.contains("attention required")
        || lowered.contains("cf-mitigated")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cookie_jar_skips_fragments_without_a_usable_equals() {
        let jar = cookie_jar(Some("a=1; b=2; =orphan; noequals; c= 3 "));
        assert_eq!(
            jar,
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string()),
                // `" =orphan"` has its `=` at index 1, so it yields an empty
                // name — the source's `eq <= 0` guard only rejects index 0.
                (String::new(), "orphan".to_string()),
                ("c".to_string(), "3".to_string()),
            ],
            "insertion order is preserved, values are trimmed"
        );

        let leading = cookie_jar(Some("=orphan; a=1"));
        assert_eq!(leading, vec![("a".to_string(), "1".to_string())]);
    }

    #[test]
    fn a_repeated_name_keeps_the_last_value() {
        let jar = cookie_jar(Some("x=1; x=2"));
        assert_eq!(
            jar,
            vec![("x".to_string(), "2".to_string())],
            "value updated in place"
        );
    }

    #[test]
    fn an_absent_or_empty_cookie_string_is_an_empty_jar() {
        assert!(cookie_jar(None).is_empty());
        assert!(cookie_jar(Some("")).is_empty());
    }

    #[test]
    fn a_value_containing_an_equals_sign_keeps_the_tail() {
        // Only the first `=` splits.
        let jar = cookie_jar(Some("t=a=b"));
        assert_eq!(jar, vec![("t".to_string(), "a=b".to_string())]);
    }

    #[test]
    fn jwt_payload_decodes_and_failures_return_none() {
        // `{"sid":"abc","uid":"me@x"}` base64url-encoded, unpadded, as the
        // payload segment of a real `header.payload.signature` token.
        let segment = "eyJzaWQiOiJhYmMiLCJ1aWQiOiJtZUB4In0";
        let payload = format!("header.{segment}.signature");
        let decoded = decode_jwt_payload(Some(&payload)).expect("decodes");
        assert_eq!(decoded["sid"], serde_json::json!("abc"));
        assert_eq!(decoded["uid"], serde_json::json!("me@x"));

        // A `base64-` prefix is stripped.
        let prefixed = format!("base64-header.{segment}.signature");
        assert!(decode_jwt_payload(Some(&prefixed)).is_some());

        assert!(decode_jwt_payload(None).is_none());
        assert!(decode_jwt_payload(Some("")).is_none());
        assert!(decode_jwt_payload(Some("noseparator")).is_none());
        assert!(decode_jwt_payload(Some("a.")).is_none(), "empty segment");
        assert!(decode_jwt_payload(Some("a.!!!!")).is_none(), "not base64");
    }

    #[test]
    fn the_probe_table_is_own_keys_only() {
        for provider in PROBE_PROVIDERS {
            assert!(has_web_identity_probe(provider), "{provider}");
        }
        assert!(!has_web_identity_probe("nope"));
        assert!(!has_web_identity_probe(""));
        // `Object.hasOwn` — inherited members are not probes.
        assert!(!has_web_identity_probe("constructor"));
        assert!(!has_web_identity_probe("toString"));
        assert!(!has_web_identity_probe("__proto__"));
    }

    #[test]
    fn the_cloudflare_challenge_markers_are_case_insensitive() {
        assert!(is_cloudflare_challenge("<title>Just a moment...</title>"));
        assert!(is_cloudflare_challenge("ATTENTION REQUIRED"));
        assert!(is_cloudflare_challenge("cf-mitigated: challenge"));
        assert!(!is_cloudflare_challenge(""));
        assert!(!is_cloudflare_challenge("totally normal page"));
        // `cf-mitigated` is the hyphenated form only.
        assert!(!is_cloudflare_challenge("cf_mitigated"));
    }

    #[test]
    fn the_grok_user_agent_is_the_documented_one() {
        assert!(GROK_TLS_USER_AGENT.contains("Chrome/155.0.0.0"));
        assert!(GROK_TLS_USER_AGENT.starts_with("Mozilla/5.0 (Macintosh;"));
    }
}
