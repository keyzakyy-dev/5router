//! Port of `open-sse/shared/clineAuth.js` (re-exported by
//! `src/shared/utils/clineAuth.js`).
//!
//! Per ADR-008 rule 5, the process-level values (`process.platform`,
//! `process.version`, the package version) are arguments, not global reads.

use crate::js_trim;

/// Env values `buildClineHeaders` interpolates, injected by the caller.
#[derive(Debug, Clone, Copy)]
pub struct ClineEnv<'a> {
    pub app_version: &'a str,
    pub platform: &'a str,
    pub node_version: &'a str,
}

/// `getClineAccessToken(token)`.
///
/// A WorkOS JWT (`eyJ…`) gains the `workos:` prefix; ClinePass API keys
/// (`clp_…`) are sent verbatim because the Cline API rejects them with 401
/// otherwise. A token that already carries the prefix (any case) is kept as-is.
pub fn get_cline_access_token(token: Option<&str>) -> String {
    let Some(token) = token else {
        return String::new();
    };
    let trimmed = js_trim(token);
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.to_lowercase().starts_with("workos:") {
        return trimmed.to_string();
    }
    if is_workos_jwt(trimmed) {
        return format!("workos:{trimmed}");
    }
    trimmed.to_string()
}

/// `/^eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/` — anchored, so the first segment and
/// an opening dot must precede at least one base64url char.
fn is_workos_jwt(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("eyJ") else {
        return false;
    };
    let is_b64url = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';

    let header_len = rest.chars().take_while(|c| is_b64url(*c)).count();
    if header_len == 0 {
        return false;
    }
    let after_header = &rest[header_len..];
    let Some(after_dot) = after_header.strip_prefix('.') else {
        return false;
    };
    after_dot.chars().next().is_some_and(is_b64url)
}

/// `getClineAuthorizationHeader(token)`.
pub fn get_cline_authorization_header(token: Option<&str>) -> String {
    let access_token = get_cline_access_token(token);
    if access_token.is_empty() {
        String::new()
    } else {
        format!("Bearer {access_token}")
    }
}

/// `buildClineHeaders(token, extraHeaders)`.
///
/// Returns `(name, value)` pairs in JS property-insertion order: the base
/// headers first, then `extra` (overriding in place, appending new names), then
/// `Authorization` if a token produced one.
pub fn build_cline_headers(
    token: Option<&str>,
    extra: &[(String, String)],
    env: ClineEnv<'_>,
) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = vec![
        ("HTTP-Referer".into(), "https://cline.bot".into()),
        ("X-Title".into(), "Cline".into()),
        ("User-Agent".into(), format!("9Router/{}", env.app_version)),
        ("X-PLATFORM".into(), env.platform.to_string()),
        ("X-PLATFORM-VERSION".into(), env.node_version.to_string()),
        ("X-CLIENT-TYPE".into(), "9router".into()),
        ("X-CLIENT-VERSION".into(), env.app_version.into()),
        ("X-CORE-VERSION".into(), env.app_version.into()),
        ("X-IS-MULTIROOT".into(), "false".into()),
    ];

    for (name, value) in extra {
        match headers.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = value.clone(),
            None => headers.push((name.clone(), value.clone())),
        }
    }

    let authorization = get_cline_authorization_header(token);
    if !authorization.is_empty() {
        match headers.iter_mut().find(|(n, _)| n == "Authorization") {
            Some(slot) => slot.1 = authorization,
            None => headers.push(("Authorization".into(), authorization)),
        }
    }

    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENV: ClineEnv<'static> = ClineEnv {
        app_version: "0.5.123",
        platform: "linux",
        node_version: "v22.0.0",
    };

    #[test]
    fn non_string_and_blank_tokens_are_empty() {
        assert_eq!(get_cline_access_token(None), "");
        assert_eq!(get_cline_access_token(Some("   ")), "");
    }

    #[test]
    fn api_keys_pass_through_verbatim() {
        assert_eq!(get_cline_access_token(Some(" clp_abc ")), "clp_abc");
        assert_eq!(get_cline_access_token(Some("plain")), "plain");
    }

    #[test]
    fn workos_jwts_gain_the_prefix_once() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig";
        assert_eq!(get_cline_access_token(Some(jwt)), format!("workos:{jwt}"));
        assert_eq!(
            get_cline_access_token(Some(&format!("workos:{jwt}"))),
            format!("workos:{jwt}")
        );
        // Already prefixed in another case: kept verbatim, not re-prefixed.
        assert_eq!(
            get_cline_access_token(Some(&format!("WorkOS:{jwt}"))),
            format!("WorkOS:{jwt}")
        );
    }

    #[test]
    fn jwt_shape_requires_a_dot_and_a_payload() {
        assert_eq!(get_cline_access_token(Some("eyJabc")), "eyJabc");
        assert_eq!(get_cline_access_token(Some("eyJ.abc")), "eyJ.abc");
        assert_eq!(get_cline_access_token(Some("xeyJabc.def")), "xeyJabc.def");
    }

    #[test]
    fn authorization_header_is_bearer_or_empty() {
        assert_eq!(get_cline_authorization_header(None), "");
        assert_eq!(
            get_cline_authorization_header(Some("clp_x")),
            "Bearer clp_x"
        );
    }

    #[test]
    fn base_header_order_matches_the_js_object_literal() {
        let h = build_cline_headers(None, &[], ENV);
        let names: Vec<&str> = h.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "HTTP-Referer",
                "X-Title",
                "User-Agent",
                "X-PLATFORM",
                "X-PLATFORM-VERSION",
                "X-CLIENT-TYPE",
                "X-CLIENT-VERSION",
                "X-CORE-VERSION",
                "X-IS-MULTIROOT",
            ]
        );
        assert_eq!(h[2].1, "9Router/0.5.123");
    }

    #[test]
    fn extra_overrides_in_place_and_appends_new_names() {
        let extra = vec![
            ("X-Title".to_string(), "custom".to_string()),
            ("Accept".to_string(), "application/json".to_string()),
        ];
        let h = build_cline_headers(Some("clp_x"), &extra, ENV);
        assert_eq!(h[1], ("X-Title".to_string(), "custom".to_string()));
        assert_eq!(h[9], ("Accept".to_string(), "application/json".to_string()));
        // Authorization is last because it was not present yet.
        assert_eq!(h[10].0, "Authorization");
    }

    #[test]
    fn an_extra_authorization_keeps_its_position() {
        let extra = vec![("Authorization".to_string(), "Bearer old".to_string())];
        let h = build_cline_headers(Some("clp_new"), &extra, ENV);
        assert_eq!(h.len(), 10);
        assert_eq!(
            h[9],
            ("Authorization".to_string(), "Bearer clp_new".to_string())
        );
    }
}
