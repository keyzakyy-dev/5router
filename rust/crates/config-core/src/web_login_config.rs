//! Port of `open-sse/services/webLoginConfig.js`.
//!
//! Per-provider login-capture configs for web-cookie providers: where to open a
//! headed browser, which cookie domain to harvest, and which tokens gate
//! completion.
//!
//! # Validators are behaviour, not data
//!
//! Two entries carry a JS closure (`deepseek-web`'s `validateToken` and
//! `uc-web`'s per-source `validateCookie`). They cannot live in a static table,
//! so they are **parameterised**: [`get_web_login_config`] returns the data and
//! [`validate_token_deepseek`] / [`validate_cookie_uc`] implement the two
//! closures with their exact semantics, ready to be plugged into
//! [`is_source_ready`].
//!
//! # Parity notes
//!
//! - `getWebLoginConfig` is `WEB_LOGIN_CONFIGS[id] || null` — a **property read**
//!   on a plain object, so only own keys resolve. `"constructor"` and
//!   `"toString"` are inherited and therefore absent here too.
//! - `listWebLoginProviders` is `Object.keys`, in insertion order.

use serde_json::{json, Map, Value};

/// One `tokenSources` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSource {
    /// `"cookie"` or `"localStorage"`.
    pub kind: &'static str,
    pub name: &'static str,
    /// `source.optional === true`. Optional sources enrich the credential without
    /// gating completion.
    pub optional: bool,
    /// The provider's per-source validator, when the source declares one.
    pub validate_cookie: Option<CookieValidator>,
}

/// The only per-source validator in the table (`uc-web`'s `__client_uat`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieValidator {
    /// `(value) => Number(value) > 0`
    PositiveNumber,
}

/// One provider's config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebLoginConfig {
    pub provider: &'static str,
    pub login_url: &'static str,
    pub cookie_domain: &'static str,
    pub token_sources: &'static [TokenSource],
    /// `credentialFrom`.
    pub credential_from: Option<&'static str>,
    /// The provider-level `validateToken` (`deepseek-web` only).
    pub validate_token: Option<TokenValidator>,
}

/// The only provider-level validator in the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenValidator {
    /// `deepseek-web`
    DeepSeekLocalStorage,
}

/// `WEB_LOGIN_CONFIGS` in insertion order.
pub const WEB_LOGIN_CONFIGS: [WebLoginConfig; 6] = [
    WebLoginConfig {
        provider: "grok-web",
        login_url: "https://grok.com/",
        cookie_domain: ".grok.com",
        token_sources: &[TokenSource {
            kind: "cookie",
            name: "sso",
            optional: false,
            validate_cookie: None,
        }],
        credential_from: None,
        validate_token: None,
    },
    WebLoginConfig {
        provider: "chatgpt-web",
        login_url: "https://chatgpt.com/",
        cookie_domain: ".chatgpt.com",
        token_sources: &[TokenSource {
            kind: "cookie",
            name: "__Secure-next-auth.session-token",
            optional: false,
            validate_cookie: None,
        }],
        credential_from: None,
        validate_token: None,
    },
    WebLoginConfig {
        provider: "gemini-web",
        login_url: "https://gemini.google.com/",
        cookie_domain: ".google.com",
        token_sources: &[
            TokenSource {
                kind: "cookie",
                name: "__Secure-1PSID",
                optional: false,
                validate_cookie: None,
            },
            TokenSource {
                kind: "cookie",
                name: "__Secure-1PSIDTS",
                optional: true,
                validate_cookie: None,
            },
        ],
        credential_from: None,
        validate_token: None,
    },
    WebLoginConfig {
        provider: "muse-web",
        login_url: "https://muse.ai/",
        cookie_domain: ".muse.ai",
        token_sources: &[
            TokenSource {
                kind: "cookie",
                name: "hatch_sess",
                optional: false,
                validate_cookie: None,
            },
            TokenSource {
                kind: "cookie",
                name: "hatch_gw",
                optional: true,
                validate_cookie: None,
            },
            TokenSource {
                kind: "cookie",
                name: "hatch_vml",
                optional: true,
                validate_cookie: None,
            },
            TokenSource {
                kind: "cookie",
                name: "hatch_native_auth_device",
                optional: true,
                validate_cookie: None,
            },
        ],
        credential_from: None,
        validate_token: None,
    },
    WebLoginConfig {
        provider: "deepseek-web",
        login_url: "https://chat.deepseek.com/sign_in",
        cookie_domain: ".deepseek.com",
        token_sources: &[TokenSource {
            kind: "localStorage",
            name: "userToken",
            optional: false,
            validate_cookie: None,
        }],
        credential_from: Some("localStorageValue"),
        validate_token: Some(TokenValidator::DeepSeekLocalStorage),
    },
    WebLoginConfig {
        provider: "uc-web",
        login_url: "https://uncensored.com/",
        cookie_domain: ".uncensored.com",
        token_sources: &[
            TokenSource {
                kind: "cookie",
                name: "__client",
                optional: false,
                validate_cookie: None,
            },
            TokenSource {
                kind: "cookie",
                name: "__client_uat",
                optional: false,
                validate_cookie: Some(CookieValidator::PositiveNumber),
            },
        ],
        credential_from: None,
        validate_token: None,
    },
];

/// `getWebLoginConfig(providerId)`.
///
/// **Inherited members resolve to a truthy value, not `null`.** The source reads
/// `WEB_LOGIN_CONFIGS[id] || null` on a plain object literal, so `"constructor"`,
/// `"toString"` and `"__proto__"` return the inherited function/object —
/// `getWebLoginConfig("constructor")` is **not** `null` there. This port cannot
/// hand back a JS function, so those three names resolve to `None`; the
/// crosscheck pins that divergence explicitly instead of pretending it matches.
pub fn get_web_login_config(provider_id: &str) -> Option<&'static WebLoginConfig> {
    WEB_LOGIN_CONFIGS
        .iter()
        .find(|config| config.provider == provider_id)
}

/// `listWebLoginProviders()` — `Object.keys`, insertion order.
pub fn list_web_login_providers() -> Vec<&'static str> {
    WEB_LOGIN_CONFIGS
        .iter()
        .map(|config| config.provider)
        .collect()
}

/// `deepseek-web`'s `validateToken(value)`.
///
/// Accepts `{"value":"<token>"}` (using `.value` when it is a string) or a bare
/// token, and requires at least 20 characters. **`JSON.parse` failure does not
/// mean rejection** — it falls back to testing the raw string length.
pub fn validate_token_deepseek(value: &str) -> bool {
    if value.trim().is_empty() {
        return false;
    }
    match serde_json::from_str::<Value>(value) {
        Ok(parsed) => {
            let token = parsed.get("value").and_then(Value::as_str).unwrap_or(value);
            token.chars().count() >= 20
        }
        Err(_) => value.chars().count() >= 20,
    }
}

/// `uc-web`'s `(value) => Number(value) > 0`.
pub fn validate_cookie_positive_number(value: &str) -> bool {
    match js_number(value) {
        // `NaN > 0` is false; `Infinity > 0` is true.
        Some(number) => number > 0.0,
        None => false,
    }
}

/// The value a jar holds: `source.type === "cookie"` reads the jar, otherwise
/// the localStorage map. `None` stands for JS `undefined`/`null`.
fn source_value(
    source: &TokenSource,
    cookies: &std::collections::BTreeMap<String, String>,
    local_storage: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    if source.kind == "cookie" {
        // `findCookieValue` — NextAuth/Supabase split a large value into
        // `.0`, `.1`, … chunks, so a missing direct hit falls back to joining
        // them from index 0 until the first gap.
        if let Some(direct) = cookies.get(source.name) {
            return Some(direct.clone());
        }
        let prefix = format!("{}.", source.name);
        let mut joined = String::new();
        let mut index = 0usize;
        while let Some(chunk) = cookies.get(&format!("{prefix}{index}")) {
            joined.push_str(chunk);
            index += 1;
        }
        if joined.is_empty() {
            None
        } else {
            Some(joined)
        }
    } else {
        local_storage.get(source.name).cloned()
    }
}

/// `config.tokenSources.every(...)` from `harvest`, with the two validator
/// families injected so a caller can supply its own.
///
/// The cascade is the source's: optional wins first, then an empty value fails,
/// then the source validator, then the provider validator.
pub fn is_source_ready(
    config: &WebLoginConfig,
    cookies: &std::collections::BTreeMap<String, String>,
    local_storage: &std::collections::BTreeMap<String, String>,
) -> bool {
    config.token_sources.iter().all(|source| {
        let value = source_value(source, cookies, local_storage);
        if source.optional {
            return true;
        }
        let Some(value) = value else { return false };
        // `if (!value) return false` — an empty string is falsy too.
        if value.is_empty() {
            return false;
        }
        if let Some(validator) = source.validate_cookie {
            return match validator {
                CookieValidator::PositiveNumber => validate_cookie_positive_number(&value),
            };
        }
        match config.validate_token {
            Some(TokenValidator::DeepSeekLocalStorage) => validate_token_deepseek(&value),
            None => true,
        }
    })
}

/// `Number(value)` for a string.
fn js_number(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Some(0.0);
    }
    trimmed.parse::<f64>().ok().filter(|n| !n.is_nan())
}

/// The table as JSON, for the crosscheck and for any caller that wants the
/// source's shape.
pub fn config_to_json(config: &WebLoginConfig) -> Value {
    let mut map = Map::new();
    map.insert("loginUrl".into(), json!(config.login_url));
    map.insert("cookieDomain".into(), json!(config.cookie_domain));
    map.insert(
        "tokenSources".into(),
        Value::Array(
            config
                .token_sources
                .iter()
                .map(|source| {
                    let mut entry = Map::new();
                    entry.insert("type".into(), json!(source.kind));
                    entry.insert("name".into(), json!(source.name));
                    if source.optional {
                        entry.insert("optional".into(), json!(true));
                    }
                    if source.validate_cookie.is_some() {
                        entry.insert("validateCookie".into(), json!("present"));
                    }
                    Value::Object(entry)
                })
                .collect(),
        ),
    );
    if let Some(from) = config.credential_from {
        map.insert("credentialFrom".into(), json!(from));
    }
    if config.validate_token.is_some() {
        map.insert("validateToken".into(), json!("present"));
    }
    Value::Object(map)
}

#[cfg(test)]
mod chunk_tests {
    use super::*;
    use std::collections::BTreeMap;

    fn jar(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_split_session_token_is_joined_from_index_zero() {
        let config = get_web_login_config("chatgpt-web").expect("config");
        let cookies = jar(&[
            ("__Secure-next-auth.session-token.0", "abc"),
            ("__Secure-next-auth.session-token.1", "def"),
            ("__Secure-next-auth.session-token.2", "ghi"),
        ]);
        assert!(is_source_ready(config, &cookies, &BTreeMap::new()));
    }

    #[test]
    fn a_direct_value_wins_over_chunks() {
        let config = get_web_login_config("chatgpt-web").expect("config");
        let cookies = jar(&[
            ("__Secure-next-auth.session-token", "direct"),
            ("__Secure-next-auth.session-token.0", "chunk"),
        ]);
        assert!(is_source_ready(config, &cookies, &BTreeMap::new()));
    }

    #[test]
    fn a_gap_stops_the_join_so_a_partial_token_is_not_ready() {
        let config = get_web_login_config("chatgpt-web").expect("config");
        // `.0` missing means nothing joins at all.
        let cookies = jar(&[("__Secure-next-auth.session-token.1", "def")]);
        assert!(!is_source_ready(config, &cookies, &BTreeMap::new()));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn jar(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn the_table_lists_six_providers_in_source_order() {
        assert_eq!(
            list_web_login_providers(),
            vec![
                "grok-web",
                "chatgpt-web",
                "gemini-web",
                "muse-web",
                "deepseek-web",
                "uc-web"
            ]
        );
    }

    #[test]
    fn an_unknown_key_resolves_to_none_and_inherited_names_are_documented() {
        assert!(get_web_login_config("nope").is_none());
        // The source returns an *inherited* value for these three (a JS function
        // or object), not `null`. This port has no equivalent type, so it
        // answers `None`; the crosscheck asserts that divergence by name.
        assert!(get_web_login_config("constructor").is_none());
        assert!(get_web_login_config("toString").is_none());
        assert_eq!(
            get_web_login_config("grok-web").map(|c| c.login_url),
            Some("https://grok.com/")
        );
    }

    #[test]
    fn the_urls_and_domains_match_the_source() {
        let grok = get_web_login_config("grok-web").unwrap();
        assert_eq!(grok.cookie_domain, ".grok.com");
        assert_eq!(grok.token_sources.len(), 1);
        assert_eq!(grok.token_sources[0].name, "sso");

        let deepseek = get_web_login_config("deepseek-web").unwrap();
        assert_eq!(deepseek.login_url, "https://chat.deepseek.com/sign_in");
        assert_eq!(deepseek.credential_from, Some("localStorageValue"));
        assert_eq!(deepseek.token_sources[0].kind, "localStorage");

        let uc = get_web_login_config("uc-web").unwrap();
        assert_eq!(
            uc.token_sources[1].validate_cookie,
            Some(CookieValidator::PositiveNumber)
        );
    }

    #[test]
    fn the_deepseek_validator_follows_the_source_cascade() {
        // Bare token of 20+ chars.
        assert!(validate_token_deepseek(&"a".repeat(20)));
        assert!(!validate_token_deepseek(&"a".repeat(19)));
        // JSON with a `value` string.
        assert!(validate_token_deepseek(&format!(
            "{{\"value\":\"{}\",\"__version\":\"0\"}}",
            "b".repeat(20)
        )));
        assert!(!validate_token_deepseek("{\"value\":\"short\"}"));
        // A JSON object without a string `value` falls back to the whole string.
        let long_object = format!("{{\"other\":\"{}\"}}", "c".repeat(20));
        assert!(validate_token_deepseek(&long_object));
        // A blank value is rejected before parsing.
        assert!(!validate_token_deepseek("   "));
    }

    #[test]
    fn the_uc_validator_is_a_positive_number_test() {
        assert!(validate_cookie_positive_number("1"));
        assert!(validate_cookie_positive_number("1700000000"));
        assert!(!validate_cookie_positive_number("0"));
        assert!(!validate_cookie_positive_number("-1"));
        assert!(!validate_cookie_positive_number("abc"));
        assert!(!validate_cookie_positive_number(""));
    }

    #[test]
    fn readiness_skips_optional_sources_and_honours_validators() {
        let gemini = get_web_login_config("gemini-web").unwrap();
        // PSID present, optional PSIDTS absent -> ready.
        assert!(is_source_ready(
            gemini,
            &jar(&[("__Secure-1PSID", "x")]),
            &jar(&[])
        ));
        // PSID absent -> not ready.
        assert!(!is_source_ready(gemini, &jar(&[]), &jar(&[])));

        let uc = get_web_login_config("uc-web").unwrap();
        assert!(is_source_ready(
            uc,
            &jar(&[("__client", "x"), ("__client_uat", "1700000000")]),
            &jar(&[])
        ));
        // `__client_uat` present but not a positive number -> not ready.
        assert!(!is_source_ready(
            uc,
            &jar(&[("__client", "x"), ("__client_uat", "0")]),
            &jar(&[])
        ));

        let deepseek = get_web_login_config("deepseek-web").unwrap();
        assert!(is_source_ready(
            deepseek,
            &jar(&[]),
            &jar(&[("userToken", &"t".repeat(24))])
        ));
        assert!(!is_source_ready(
            deepseek,
            &jar(&[]),
            &jar(&[("userToken", "short")])
        ));
    }
}
