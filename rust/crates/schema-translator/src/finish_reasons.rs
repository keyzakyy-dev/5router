//! Port of `open-sse/translator/schema/finishReasons.js`.

// OpenAI finish_reason values (the hub format).
pub const OPENAI_FINISH_STOP: &str = "stop";
pub const OPENAI_FINISH_LENGTH: &str = "length";
pub const OPENAI_FINISH_TOOL_CALLS: &str = "tool_calls";
pub const OPENAI_FINISH_CONTENT_FILTER: &str = "content_filter";

// Claude stop_reason values.
pub const CLAUDE_STOP_END_TURN: &str = "end_turn";
pub const CLAUDE_STOP_MAX_TOKENS: &str = "max_tokens";
pub const CLAUDE_STOP_TOOL_USE: &str = "tool_use";
pub const CLAUDE_STOP_STOP_SEQUENCE: &str = "stop_sequence";
pub const CLAUDE_STOP_REFUSAL: &str = "refusal";

// OpenAI Responses API terminal statuses / incomplete reasons.
pub const RESPONSES_STATUS_COMPLETED: &str = "completed";
pub const RESPONSES_STATUS_INCOMPLETE: &str = "incomplete";
pub const RESPONSES_STATUS_FAILED: &str = "failed";
pub const RESPONSES_INCOMPLETE_MAX_OUTPUT_TOKENS: &str = "max_output_tokens";
pub const RESPONSES_INCOMPLETE_CONTENT_FILTER: &str = "content_filter";

// Gemini finishReason values.
pub const GEMINI_FINISH_STOP: &str = "STOP";
pub const GEMINI_FINISH_MAX_TOKENS: &str = "MAX_TOKENS";
pub const GEMINI_FINISH_SAFETY: &str = "SAFETY";
pub const GEMINI_FINISH_RECITATION: &str = "RECITATION";
pub const GEMINI_FINISH_BLOCKLIST: &str = "BLOCKLIST";
pub const GEMINI_FINISH_PROHIBITED_CONTENT: &str = "PROHIBITED_CONTENT";
pub const GEMINI_FINISH_MALFORMED_FUNCTION_CALL: &str = "MALFORMED_FUNCTION_CALL";
pub const GEMINI_FINISH_UNEXPECTED_TOOL_CALL: &str = "UNEXPECTED_TOOL_CALL";
pub const GEMINI_FINISH_OTHER: &str = "OTHER";

/// Port of `NO_RETRY_EMPTY_FINISH` (a JS `Set` with one member).
pub const NO_RETRY_EMPTY_FINISH: &[&str] = &[OPENAI_FINISH_CONTENT_FILTER];

pub fn is_no_retry_empty_finish(v: &str) -> bool {
    NO_RETRY_EMPTY_FINISH.contains(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_retry_set() {
        assert!(is_no_retry_empty_finish("content_filter"));
        assert!(!is_no_retry_empty_finish("stop"));
        assert!(!is_no_retry_empty_finish("CONTENT_FILTER"));
    }

    #[test]
    fn gemini_values_are_uppercase() {
        assert_eq!(GEMINI_FINISH_STOP, "STOP");
        assert_eq!(
            GEMINI_FINISH_MALFORMED_FUNCTION_CALL,
            "MALFORMED_FUNCTION_CALL"
        );
    }
}
