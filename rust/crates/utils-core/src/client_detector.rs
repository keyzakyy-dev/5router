//! Port of `open-sse/utils/clientDetector.js`.
//!
//! Header lookup mirrors the JS exactly: keys are lowercased by the caller, and
//! only `x-initiator` also reads the capitalised spelling (as the JS does).

use std::collections::HashMap;

pub const CLIENT_CLAUDE: &str = "claude";
pub const CLIENT_GEMINI_CLI: &str = "gemini-cli";
pub const CLIENT_ANTIGRAVITY: &str = "antigravity";
pub const CLIENT_CODEX: &str = "codex";
pub const CLIENT_GITHUB_COPILOT: &str = "github-copilot";
pub const CLIENT_DEEPSEEK_TUI: &str = "deepseek-tui";

/// `NATIVE_PAIRS` — CLI tools that may pass through losslessly for a provider.
fn native_pairs(client_tool: &str) -> Option<&'static [&'static str]> {
    match client_tool {
        CLIENT_CLAUDE => Some(&["claude", "anthropic"]),
        CLIENT_GEMINI_CLI => Some(&["gemini-cli"]),
        CLIENT_ANTIGRAVITY => Some(&["antigravity"]),
        CLIENT_CODEX => Some(&["codex"]),
        _ => None,
    }
}

fn lower_opt(headers: &HashMap<String, String>, key: &str) -> String {
    headers
        .get(key)
        .map(|v| v.to_lowercase())
        .unwrap_or_default()
}

/// `detectClientTool(headers, body)`; `body_user_agent` is `body.userAgent`.
pub fn detect_client_tool(
    headers: &HashMap<String, String>,
    body_user_agent: Option<&str>,
) -> Option<&'static str> {
    let ua = lower_opt(headers, "user-agent");
    let x_app = lower_opt(headers, "x-app");
    let openai_intent = lower_opt(headers, "openai-intent");
    // JS: headers["x-initiator"] || headers["X-Initiator"]
    let initiator = {
        let a = lower_opt(headers, "x-initiator");
        if a.is_empty() {
            lower_opt(headers, "X-Initiator")
        } else {
            a
        }
    };
    let originator = lower_opt(headers, "originator");

    if body_user_agent == Some("antigravity") {
        return Some(CLIENT_ANTIGRAVITY);
    }
    if ua.contains("githubcopilotchat")
        || openai_intent == "conversation-panel"
        || initiator == "user"
    {
        return Some(CLIENT_GITHUB_COPILOT);
    }
    if ua.contains("claude-cli") || ua.contains("claude-code") || x_app == "cli" {
        return Some(CLIENT_CLAUDE);
    }
    if ua.contains("gemini-cli") {
        return Some(CLIENT_GEMINI_CLI);
    }
    if ua.contains("codex-tui")
        || ua.contains("codex-cli")
        || ua.contains("codex_cli_rs")
        || ua.contains("codex desktop")
        || originator.starts_with("codex_")
    {
        return Some(CLIENT_CODEX);
    }
    if ua.contains("deepseek-tui") {
        return Some(CLIENT_DEEPSEEK_TUI);
    }
    None
}

/// `isNativePassthrough(clientTool, provider)`.
pub fn is_native_passthrough(client_tool: Option<&str>, provider: &str) -> bool {
    let Some(tool) = client_tool else {
        return false;
    };
    let Some(native) = native_pairs(tool) else {
        return false;
    };
    // anthropic-compatible-* variants are treated as "anthropic".
    let normalized = if provider.starts_with("anthropic-compatible") {
        "anthropic"
    } else {
        provider
    };
    native.contains(&normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn detects_each_cli() {
        assert_eq!(
            detect_client_tool(&h(&[("user-agent", "claude-cli/1")]), None),
            Some("claude")
        );
        assert_eq!(
            detect_client_tool(&h(&[("x-app", "CLI")]), None),
            Some("claude")
        );
        assert_eq!(
            detect_client_tool(&h(&[("originator", "codex_work")]), None),
            Some("codex")
        );
        assert_eq!(
            detect_client_tool(&h(&[("user-agent", "githubcopilotchat/1")]), None),
            Some("github-copilot")
        );
        assert_eq!(
            detect_client_tool(&h(&[]), Some("antigravity")),
            Some("antigravity")
        );
        assert_eq!(
            detect_client_tool(&h(&[("user-agent", "deepseek-tui")]), None),
            Some("deepseek-tui")
        );
        assert_eq!(
            detect_client_tool(&h(&[("user-agent", "codex desktop")]), None),
            Some("codex")
        );
        assert_eq!(
            detect_client_tool(&h(&[("openai-intent", "conversation-panel")]), None),
            Some("github-copilot")
        );
        assert_eq!(
            detect_client_tool(&h(&[("x-initiator", "user")]), None),
            Some("github-copilot")
        );
        // Capitalised spelling is the JS fallback.
        assert_eq!(
            detect_client_tool(&h(&[("X-Initiator", "user")]), None),
            Some("github-copilot")
        );
        assert_eq!(
            detect_client_tool(&h(&[("user-agent", "curl/8")]), None),
            None
        );
    }

    #[test]
    fn native_passthrough_rules() {
        assert!(is_native_passthrough(
            Some("claude"),
            "anthropic-compatible-x"
        ));
        assert!(!is_native_passthrough(Some("claude"), "openai"));
        assert!(!is_native_passthrough(None, "claude"));
        assert!(!is_native_passthrough(Some("github-copilot"), "x"));
        assert!(is_native_passthrough(Some("codex"), "codex"));
    }
}
