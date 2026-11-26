//! Port of `open-sse/translator/schema/blocks.js` — content-block type discriminators.

// OpenAI chat content blocks + tool_call wrapper.
pub const OPENAI_BLOCK_TEXT: &str = "text";
pub const OPENAI_BLOCK_IMAGE_URL: &str = "image_url";
pub const OPENAI_BLOCK_IMAGE: &str = "image";
pub const OPENAI_BLOCK_INPUT_AUDIO: &str = "input_audio";
pub const OPENAI_BLOCK_AUDIO_URL: &str = "audio_url";
pub const OPENAI_BLOCK_FILE: &str = "file";
pub const OPENAI_BLOCK_FUNCTION: &str = "function";

// CommandCode native content blocks.
pub const COMMANDCODE_BLOCK_TOOL_CALL: &str = "tool-call";
pub const COMMANDCODE_BLOCK_TOOL_RESULT: &str = "tool-result";

// Claude content blocks.
pub const CLAUDE_BLOCK_TEXT: &str = "text";
pub const CLAUDE_BLOCK_IMAGE: &str = "image";
pub const CLAUDE_BLOCK_DOCUMENT: &str = "document";
pub const CLAUDE_BLOCK_TOOL_USE: &str = "tool_use";
pub const CLAUDE_BLOCK_TOOL_RESULT: &str = "tool_result";
pub const CLAUDE_BLOCK_TOOL_REFERENCE: &str = "tool_reference";
pub const CLAUDE_BLOCK_CONTAINER_UPLOAD: &str = "container_upload";
pub const CLAUDE_BLOCK_THINKING: &str = "thinking";
pub const CLAUDE_BLOCK_REDACTED_THINKING: &str = "redacted_thinking";
pub const CLAUDE_BLOCK_SERVER_TOOL_USE: &str = "server_tool_use";
pub const CLAUDE_BLOCK_WEB_SEARCH_TOOL_RESULT: &str = "web_search_tool_result";

// OpenAI Responses API item types.
pub const RESPONSES_ITEM_MESSAGE: &str = "message";
pub const RESPONSES_ITEM_FUNCTION_CALL: &str = "function_call";
pub const RESPONSES_ITEM_FUNCTION_CALL_OUTPUT: &str = "function_call_output";
pub const RESPONSES_ITEM_CUSTOM_TOOL_CALL: &str = "custom_tool_call";
pub const RESPONSES_ITEM_CUSTOM_TOOL_CALL_OUTPUT: &str = "custom_tool_call_output";
pub const RESPONSES_ITEM_ADDITIONAL_TOOLS: &str = "additional_tools";
pub const RESPONSES_ITEM_REASONING: &str = "reasoning";
pub const RESPONSES_ITEM_OUTPUT_TEXT: &str = "output_text";
pub const RESPONSES_ITEM_INPUT_TEXT: &str = "input_text";
pub const RESPONSES_ITEM_INPUT_IMAGE: &str = "input_image";
pub const RESPONSES_ITEM_SUMMARY_TEXT: &str = "summary_text";

/// Port of `VALID_OPENAI_CONTENT_TYPES`.
pub const VALID_OPENAI_CONTENT_TYPES: &[&str] = &[
    OPENAI_BLOCK_TEXT,
    OPENAI_BLOCK_IMAGE_URL,
    OPENAI_BLOCK_IMAGE,
    OPENAI_BLOCK_INPUT_AUDIO,
    OPENAI_BLOCK_AUDIO_URL,
    OPENAI_BLOCK_FILE,
];

/// Port of `VALID_OPENAI_MESSAGE_TYPES` — note the JS mixes in `CLAUDE_BLOCK.TOOL_RESULT`.
pub const VALID_OPENAI_MESSAGE_TYPES: &[&str] = &[
    OPENAI_BLOCK_TEXT,
    OPENAI_BLOCK_IMAGE_URL,
    OPENAI_BLOCK_IMAGE,
    "tool_calls",
    CLAUDE_BLOCK_TOOL_RESULT,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_match_js_order() {
        assert_eq!(
            VALID_OPENAI_CONTENT_TYPES,
            [
                "text",
                "image_url",
                "image",
                "input_audio",
                "audio_url",
                "file"
            ]
        );
        assert_eq!(
            VALID_OPENAI_MESSAGE_TYPES,
            ["text", "image_url", "image", "tool_calls", "tool_result"]
        );
    }

    #[test]
    fn block_values() {
        assert_eq!(COMMANDCODE_BLOCK_TOOL_CALL, "tool-call");
        assert_eq!(CLAUDE_BLOCK_REDACTED_THINKING, "redacted_thinking");
        assert_eq!(RESPONSES_ITEM_FUNCTION_CALL_OUTPUT, "function_call_output");
    }
}
