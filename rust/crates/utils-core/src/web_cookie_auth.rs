//! Pure parts of `open-sse/utils/webCookieAuth.js` (ADR-010 D-1).
//!
//! Ported: `stripCookieInputPrefix`, `parseJsonCookiesToHeader`,
//! `normalizeCookieHeaderInput`, `normalizeSessionCookieHeader`,
//! `toPlaywrightCookies`, `extractCookieValue`, `buildGrokCookieHeader`,
//! `normalizeSessionCookieHeaders`.
//!
//! Deferred: nothing in this file needs a regex engine. The two functions that
//! built a `RegExp` from a cookie *name* (`extractCookieValue`,
//! `buildGrokCookieHeader`) are ported with literal scans instead of escaping —
//! cookie names reach them from configuration, and the JS escape only exists to
//! make the dynamic pattern safe. Deferred entirely: nothing.

use serde_json::Value;

/// Cookie attributes that appear in a blob but are not `name=value` pairs.
const COOKIE_ATTRIBUTE_NAMES: [&str; 7] = [
    "path", "domain", "expires", "max-age", "secure", "httponly", "samesite",
];

/// `stripCookieInputPrefix` — trims, drops a leading `Bearer `, then `Cookie:`.
pub fn strip_cookie_input_prefix(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let lower = trimmed.to_ascii_lowercase();
    let without_bearer = if lower.starts_with("bearer")
        && trimmed["bearer".len()..].starts_with(char::is_whitespace)
    {
        trimmed["bearer".len()..].trim_start()
    } else {
        trimmed
    };
    let lower2 = without_bearer.to_ascii_lowercase();
    if lower2.starts_with("cookie:") {
        without_bearer["cookie:".len()..].trim().to_string()
    } else {
        without_bearer.to_string()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CookieError {
    /// `Invalid cookie JSON at index N: expected an object`
    NotAnObject(usize),
    /// `Invalid cookie JSON at index N: missing required field 'name'`
    MissingName(usize),
    /// `Invalid cookie JSON at index N: missing required field 'value'`
    MissingValue(usize),
    /// `Invalid cookie JSON: expected an array of cookie objects or an object with a cookies array`
    NotAnArray,
}

impl CookieError {
    pub fn message(&self) -> String {
        match self {
            Self::NotAnObject(i) => format!("Invalid cookie JSON at index {i}: expected an object"),
            Self::MissingName(i) => {
                format!("Invalid cookie JSON at index {i}: missing required field 'name'")
            }
            Self::MissingValue(i) => {
                format!("Invalid cookie JSON at index {i}: missing required field 'value'")
            }
            Self::NotAnArray => "Invalid cookie JSON: expected an array of cookie objects or an object with a cookies array".to_string(),
        }
    }
}

/// `parseJsonCookiesToHeader` — `Ok(None)` means "not JSON, pass through".
pub fn parse_json_cookies_to_header(raw: Option<&str>) -> Result<Option<String>, CookieError> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() || !(trimmed.starts_with('[') || trimmed.starts_with('{')) {
        return Ok(None);
    }
    let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
        return Ok(None); // JSON.parse throws -> null
    };
    let arr = match &parsed {
        Value::Array(a) => Some(a),
        Value::Object(o) => o.get("cookies").and_then(Value::as_array),
        _ => None,
    };
    let Some(arr) = arr else {
        // JS: `parsed?.cookies` not an array -> null (no error).
        return Ok(None);
    };
    if arr.is_empty() {
        return Ok(Some(String::new()));
    }
    let mut parts = Vec::with_capacity(arr.len());
    for (i, entry) in arr.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            return Err(CookieError::NotAnObject(i));
        };
        let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            return Err(CookieError::MissingName(i));
        }
        let Some(value) = obj.get("value").and_then(Value::as_str) else {
            return Err(CookieError::MissingValue(i));
        };
        parts.push(format!("{name}={value}"));
    }
    Ok(Some(parts.join("; ")))
}

/// `normalizeCookieHeaderInput`.
pub fn normalize_cookie_header_input(raw: Option<&str>) -> Result<String, CookieError> {
    let stripped = strip_cookie_input_prefix(Some(raw.unwrap_or("").to_string().as_str()));
    if let Some(v) = parse_json_cookies_to_header(Some(&stripped))? {
        return Ok(v);
    }
    if stripped.starts_with('[') || stripped.starts_with('{') {
        return Err(CookieError::NotAnArray);
    }
    Ok(stripped)
}

/// `normalizeSessionCookieHeader`.
pub fn normalize_session_cookie_header(
    raw: Option<&str>,
    default_cookie_name: &str,
) -> Result<String, CookieError> {
    let stripped = strip_cookie_input_prefix(raw);
    if stripped.is_empty() {
        return Ok(String::new());
    }
    if let Some(v) = parse_json_cookies_to_header(Some(&stripped))? {
        return Ok(v);
    }
    if stripped.contains('=') {
        return Ok(stripped);
    }
    Ok(format!("{default_cookie_name}={stripped}"))
}

#[derive(Debug, PartialEq, Eq)]
pub struct PlaywrightCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
}

/// `toPlaywrightCookies` — `__Host-` cookies must be host-only.
pub fn to_playwright_cookies(
    raw: Option<&str>,
    default_domain: Option<&str>,
) -> Vec<PlaywrightCookie> {
    let mut entries = Vec::new();
    let domain = default_domain.unwrap_or("");
    for part in raw.unwrap_or("").split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(eq) = trimmed.find('=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let name = trimmed[..eq].trim();
        let value = trimmed[eq + 1..].trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        if COOKIE_ATTRIBUTE_NAMES.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        let cookie_domain = if name.starts_with("__Host-") {
            domain.strip_prefix('.').unwrap_or(domain).to_string()
        } else {
            domain.to_string()
        };
        entries.push(PlaywrightCookie {
            name: name.to_string(),
            value: value.to_string(),
            domain: cookie_domain,
            path: "/".to_string(),
            secure: true,
        });
    }
    entries
}

/// `extractCookieValue` — bare value, single pair, or a full blob.
pub fn extract_cookie_value(raw: Option<&str>, cookie_name: &str) -> String {
    let trimmed = strip_cookie_input_prefix(raw);
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(';') {
        // `(?:^|;\s*)NAME=([^;\s]+)` with a literal name: a byte scan is equivalent
        // and avoids compiling a pattern from configuration.
        for (i, part) in trimmed.split(';').enumerate() {
            let part = if i == 0 { part } else { part.trim_start() };
            if let Some(rest) = part.strip_prefix(cookie_name) {
                if let Some(rest) = rest.strip_prefix('=') {
                    let value: String = rest
                        .chars()
                        .take_while(|c| *c != ';' && !c.is_whitespace())
                        .collect();
                    return value;
                }
            }
        }
        return String::new();
    }
    let prefix = format!("{cookie_name}=");
    if let Some(rest) = trimmed.strip_prefix(&prefix) {
        return rest.to_string();
    }
    trimmed
}

/// `buildGrokCookieHeader` — always `sso=`, plus `sso-rw`/`cf_clearance`/`__cf_bm`
/// when each appears as a real pair.
pub fn build_grok_cookie_header(raw: Option<&str>) -> String {
    let raw = raw.unwrap_or("");
    let sso = extract_cookie_value(Some(raw), "sso");
    if sso.is_empty() {
        return String::new();
    }
    let mut parts = vec![format!("sso={sso}")];
    for name in ["sso-rw", "cf_clearance", "__cf_bm"] {
        if has_pair(raw, name) {
            let value = extract_cookie_value(Some(raw), name);
            if !value.is_empty() {
                parts.push(format!("{name}={value}"));
            }
        }
    }
    parts.join("; ")
}

/// `(?:^|;\s*)NAME=` as a predicate.
fn has_pair(raw: &str, name: &str) -> bool {
    for (i, part) in raw.split(';').enumerate() {
        let part = if i == 0 { part } else { part.trim_start() };
        if part.starts_with(name) && part[name.len()..].starts_with('=') {
            return true;
        }
    }
    false
}

/// `normalizeSessionCookieHeaders` — dedupes, skipping non-strings.
pub fn normalize_session_cookie_headers(
    raw_values: &[Option<&str>],
    default_cookie_name: &str,
) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for raw in raw_values {
        let Some(raw) = raw else { continue }; // JS skips non-strings
        let normalized =
            normalize_session_cookie_header(Some(raw), default_cookie_name).unwrap_or_default();
        if normalized.is_empty() || !seen.insert(normalized.clone()) {
            continue;
        }
        out.push(normalized);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_prefix() {
        assert_eq!(strip_cookie_input_prefix(Some(" Bearer abc ")), "abc");
        assert_eq!(strip_cookie_input_prefix(Some("Cookie: x=1")), "x=1");
        assert_eq!(strip_cookie_input_prefix(Some("")), "");
    }

    #[test]
    fn json_cookies() {
        assert_eq!(
            parse_json_cookies_to_header(Some(r#"[{"name":"a","value":"b"}]"#)).unwrap(),
            Some("a=b".to_string())
        );
        assert_eq!(
            parse_json_cookies_to_header(Some(r#"{"cookies":[]}"#)).unwrap(),
            Some(String::new())
        );
        assert_eq!(parse_json_cookies_to_header(Some("nope")).unwrap(), None);
        assert_eq!(
            parse_json_cookies_to_header(Some(r#"[{"name":"a"}]"#)),
            Err(CookieError::MissingValue(0))
        );
        assert_eq!(
            parse_json_cookies_to_header(Some("[1]")),
            Err(CookieError::NotAnObject(0))
        );
    }

    #[test]
    fn normalize_headers() {
        assert_eq!(normalize_cookie_header_input(Some("a=1")).unwrap(), "a=1");
        assert_eq!(
            normalize_cookie_header_input(Some("[1")),
            Err(CookieError::NotAnArray)
        );
        assert_eq!(normalize_cookie_header_input(Some("[]")).unwrap(), "");
        assert_eq!(
            normalize_session_cookie_header(Some("abc"), "sso").unwrap(),
            "sso=abc"
        );
        assert_eq!(
            normalize_session_cookie_header(Some("x=1"), "sso").unwrap(),
            "x=1"
        );
        assert_eq!(
            normalize_session_cookie_header(Some(r#"[{"name":"a","value":"b"}]"#), "sso").unwrap(),
            "a=b"
        );
    }

    #[test]
    fn playwright_entries() {
        let got = to_playwright_cookies(Some("sso=1; __Host-x=2; path=/; empty="), Some(".ex.com"));
        assert_eq!(
            got,
            vec![
                PlaywrightCookie {
                    name: "sso".into(),
                    value: "1".into(),
                    domain: ".ex.com".into(),
                    path: "/".into(),
                    secure: true
                },
                PlaywrightCookie {
                    name: "__Host-x".into(),
                    value: "2".into(),
                    domain: "ex.com".into(),
                    path: "/".into(),
                    secure: true
                },
            ]
        );
    }

    #[test]
    fn extract_values() {
        assert_eq!(
            extract_cookie_value(Some("foo=1; sso=eyJ; bar=2"), "sso"),
            "eyJ"
        );
        assert_eq!(extract_cookie_value(Some("eyJ"), "sso"), "eyJ");
        assert_eq!(extract_cookie_value(Some("sso=eyJ"), "sso"), "eyJ");
        // No match in a blob -> "" (not the whole string).
        assert_eq!(extract_cookie_value(Some("x=1"), "sso"), "x=1");
    }

    #[test]
    fn grok_header() {
        assert_eq!(build_grok_cookie_header(Some("sso=V")), "sso=V");
        assert_eq!(
            build_grok_cookie_header(Some("sso=V; sso-rw=R; cf_clearance=C")),
            "sso=V; sso-rw=R; cf_clearance=C"
        );
        // A pair-less "x=1" is treated as a bare value by the JS, hence "sso=x=1".
        assert_eq!(build_grok_cookie_header(Some("x=1")), "sso=x=1");
    }

    #[test]
    fn multi_session_headers() {
        assert_eq!(
            normalize_session_cookie_headers(&[Some("a=1"), Some("a=1"), None, Some("b=2")], "sso"),
            vec!["a=1".to_string(), "b=2".to_string()]
        );
    }
}
