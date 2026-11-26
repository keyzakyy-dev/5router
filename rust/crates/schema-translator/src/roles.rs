//! Port of `open-sse/translator/schema/roles.js`.

pub const ROLE_USER: &str = "user";
pub const ROLE_ASSISTANT: &str = "assistant";
pub const ROLE_TOOL: &str = "tool";
pub const ROLE_SYSTEM: &str = "system";
pub const ROLE_DEVELOPER: &str = "developer";

pub const GEMINI_ROLE_USER: &str = "user";
pub const GEMINI_ROLE_MODEL: &str = "model";

#[cfg(test)]
mod tests {
    #[test]
    fn role_values() {
        use super::*;
        assert_eq!(
            [
                ROLE_USER,
                ROLE_ASSISTANT,
                ROLE_TOOL,
                ROLE_SYSTEM,
                ROLE_DEVELOPER
            ],
            ["user", "assistant", "tool", "system", "developer"]
        );
        assert_eq!([GEMINI_ROLE_USER, GEMINI_ROLE_MODEL], ["user", "model"]);
    }
}
