//! Port of `open-sse/config/grokCli.js`.

pub const GROK_CLI_VERSION: &str = "1.0.44";
pub const GROK_CLI_MODEL: &str = "grok-build";
pub const GROK_CLI_BASE_URL: &str = "https://cli-chat-proxy.grok.com/v1";
pub const GROK_CLI_CLIENT_IDENTIFIER: &str = "grok-shell";
pub const GROK_CLI_USER_AGENT: &str = "grok-shell/1.0.44 (linux; x86_64)";
pub const GROK_CLI_PAGER_USER_AGENT: &str = "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)";

/// `/^grok-4\.5(?:$|-)/` — matches `grok-4.5` and any `grok-4.5-…` variant.
pub fn supports_grok_cli_reasoning_effort(model: Option<&str>) -> bool {
    match model {
        None => false,
        Some(m) => m == "grok-4.5" || m.starts_with("grok-4.5-"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasoning_effort_regex_parity() {
        // JS: /^grok-4\.5(?:$|-)/.test(String(model || ""))
        assert!(supports_grok_cli_reasoning_effort(Some("grok-4.5")));
        assert!(supports_grok_cli_reasoning_effort(Some("grok-4.5-mini")));
        assert!(!supports_grok_cli_reasoning_effort(Some("grok-4.50")));
        assert!(!supports_grok_cli_reasoning_effort(Some("grok-4.4")));
        assert!(!supports_grok_cli_reasoning_effort(Some("")));
        assert!(!supports_grok_cli_reasoning_effort(None));
        assert!(!supports_grok_cli_reasoning_effort(Some("GROK-4.5")));
    }
}
