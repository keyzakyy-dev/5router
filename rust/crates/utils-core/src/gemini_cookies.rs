//! Port of `open-sse/utils/geminiCookies.js` — bug-for-bug (ADR-010 D-3).
//!
//! Quirk preserved deliberately: `cookiePairsFromJson` returns `[]` for a parsed
//! object with no string values, and `[]` is indistinguishable from "not JSON",
//! so `{"cookies":[]}` falls through to the bare-value branch and becomes
//! `__Secure-1PSID={"cookies":[]}`. Do not "fix" this during the migration.

use serde_json::Value;

/// `cookiePairsFromJson(raw)`; `None` means "not JSON / no pairs".
fn cookie_pairs_from_json(raw: &str) -> Option<Vec<String>> {
    if !raw.starts_with('{') {
        return None;
    }
    let parsed: Value = serde_json::from_str(raw).ok()?;
    let cookies = match parsed.get("cookies") {
        // JS: `parsed.cookies` must be a non-array object, else use the root.
        Some(Value::Object(_)) => parsed.get("cookies")?,
        _ => &parsed,
    };
    let obj = cookies.as_object()?;
    let mut pairs = Vec::new();
    for (name, value) in obj {
        if let Value::String(s) = value {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                pairs.push(format!("{name}={trimmed}"));
            }
        }
    }
    Some(pairs)
}

/// `normalizeGeminiCookieInput(raw, cookieName)`.
pub fn normalize_gemini_cookie_input(raw: &str, cookie_name: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // JS: `if (jsonPairs.length > 0)`. An empty pair list falls through — that is
    // the `{"cookies":[]}` quirk, kept on purpose.
    if let Some(pairs) = cookie_pairs_from_json(trimmed) {
        if !pairs.is_empty() {
            return pairs.join("; ");
        }
    }
    if trimmed.contains('=') {
        trimmed.to_string()
    } else {
        format!("{cookie_name}={trimmed}")
    }
}

/// `normalizeGeminiValidationCookie(raw)` — `None` when no non-empty
/// `__Secure-1PSID` is present.
pub fn normalize_gemini_validation_cookie(raw: &str) -> Option<String> {
    // `.trim().replace(/^cookie:\s*/i, "")`
    let stripped = strip_cookie_prefix(raw.trim());
    let cookie = normalize_gemini_cookie_input(&stripped, "__Secure-1PSID");
    let psid = cookie
        .split(';')
        .map(str::trim)
        .find(|part| part.to_ascii_lowercase().starts_with("__secure-1psid="))?;
    let eq = psid.find('=')?;
    if psid[eq + 1..].trim().is_empty() {
        return None;
    }
    Some(cookie)
}

/// `/^cookie:\s*/i` — the prefix is dropped, not the rest of the string.
fn strip_cookie_prefix(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("cookie:") {
        let rest = &s["cookie:".len()..];
        return rest.trim_start().to_string();
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_input_cases() {
        let c = |s: &str| normalize_gemini_cookie_input(s, "__Secure-1PSID");
        assert_eq!(c("  "), "");
        assert_eq!(c("PSIDVALUE"), "__Secure-1PSID=PSIDVALUE");
        assert_eq!(c("__Secure-1PSID=abc"), "__Secure-1PSID=abc");
        assert_eq!(c(r#"{"cookies":{"a":"b","c":"  "}}"#), "a=b");
        assert_eq!(c(r#"{"a":"b"}"#), "a=b");
        assert_eq!(c("Cookie: __Secure-1PSID=x"), "Cookie: __Secure-1PSID=x");
        assert_eq!(c("x=1; y=2"), "x=1; y=2");
        // The preserved quirk.
        assert_eq!(c(r#"{"cookies":[]}"#), r#"__Secure-1PSID={"cookies":[]}"#);
    }

    #[test]
    fn validation_cases() {
        let v = normalize_gemini_validation_cookie;
        assert_eq!(v("PSIDVAL").as_deref(), Some("__Secure-1PSID=PSIDVAL"));
        assert_eq!(v("__Secure-1PSID=a").as_deref(), Some("__Secure-1PSID=a"));
        assert_eq!(v("__Secure-1PSID= "), None);
        assert_eq!(v("x=1"), None);
        assert_eq!(
            v("Cookie: __Secure-1PSID=z").as_deref(),
            Some("__Secure-1PSID=z")
        );
        assert_eq!(
            v("__secure-1psid=a; q=1").as_deref(),
            Some("__secure-1psid=a; q=1")
        );
    }
}
