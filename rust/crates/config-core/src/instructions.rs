//! Port of `open-sse/config/codexInstructions.js`,
//! `open-sse/config/defaultThinkingSignature.js` and `CLAUDE_SYSTEM_PROMPT`
//! from `open-sse/config/appConstants.js`.
//!
//! All are pure literals, generated from the live JS modules by
//! `tests/compat/gen-config-core-literals.mjs`. The BYTE length is what the
//! crosscheck pins: a dropped escape or a re-encoded character changes it.

pub use crate::literals_generated::{
    CLAUDE_SYSTEM_PROMPT, CODEX_DEFAULT_INSTRUCTIONS, DEFAULT_THINKING_AG_SIGNATURE,
    DEFAULT_THINKING_CLAUDE_SIGNATURE, DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
    DEFAULT_THINKING_TEXT, DEFAULT_THINKING_VERTEX_SIGNATURE,
};

/// Signature per thinking provider key, mirroring how the JS module's exports
/// are looked up. `None` for any provider without a bundled signature.
pub fn default_thinking_signature(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "claude" => DEFAULT_THINKING_CLAUDE_SIGNATURE,
        "antigravity" => DEFAULT_THINKING_AG_SIGNATURE,
        "vertex" => DEFAULT_THINKING_VERTEX_SIGNATURE,
        "gemini-cli" => DEFAULT_THINKING_GEMINI_CLI_SIGNATURE,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_are_the_live_values() {
        // Lengths are pinned by tests/compat/config-crosscheck.mjs against the
        // JS modules; here we assert they are non-empty and stable.
        assert!(CODEX_DEFAULT_INSTRUCTIONS.starts_with("You are Codex"));
        assert!(CODEX_DEFAULT_INSTRUCTIONS.len() > 10_000);
        assert_eq!(DEFAULT_THINKING_TEXT, "...");
        assert!(DEFAULT_THINKING_CLAUDE_SIGNATURE.starts_with("EpwGCkYIChgCKkCz"));
    }

    #[test]
    fn signature_lookup() {
        assert!(default_thinking_signature("claude").is_some());
        assert!(default_thinking_signature("unknown").is_none());
    }
}
