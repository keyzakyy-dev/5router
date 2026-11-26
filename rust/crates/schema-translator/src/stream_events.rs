//! Port of `open-sse/translator/schema/streamEvents.js`.

// Anthropic Messages SSE events (client format of /v1/messages).
pub const CLAUDE_EVENT_CONTENT_BLOCK_START: &str = "content_block_start";
pub const CLAUDE_EVENT_CONTENT_BLOCK_DELTA: &str = "content_block_delta";
pub const CLAUDE_EVENT_MESSAGE_DELTA: &str = "message_delta";

// Anthropic content_block_delta delta types.
pub const CLAUDE_DELTA_TEXT: &str = "text_delta";
pub const CLAUDE_DELTA_INPUT_JSON: &str = "input_json_delta";

// OpenAI Responses API SSE events (client format of /v1/responses).
pub const RESPONSES_EVENT_PREFIX: &str = "response.";
pub const RESPONSES_EVENT_OUTPUT_ITEM_ADDED: &str = "response.output_item.added";
pub const RESPONSES_EVENT_OUTPUT_ITEM_DONE: &str = "response.output_item.done";
pub const RESPONSES_EVENT_OUTPUT_TEXT_DELTA: &str = "response.output_text.delta";
pub const RESPONSES_EVENT_OUTPUT_TEXT_DONE: &str = "response.output_text.done";
pub const RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA: &str =
    "response.function_call_arguments.delta";
pub const RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA: &str =
    "response.custom_tool_call_input.delta";
pub const RESPONSES_EVENT_COMPLETED: &str = "response.completed";
pub const RESPONSES_EVENT_INCOMPLETE: &str = "response.incomplete";
pub const RESPONSES_EVENT_FAILED: &str = "response.failed";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_responses_event_carries_prefix() {
        for e in [
            RESPONSES_EVENT_OUTPUT_ITEM_ADDED,
            RESPONSES_EVENT_OUTPUT_ITEM_DONE,
            RESPONSES_EVENT_OUTPUT_TEXT_DELTA,
            RESPONSES_EVENT_OUTPUT_TEXT_DONE,
            RESPONSES_EVENT_FUNCTION_CALL_ARGUMENTS_DELTA,
            RESPONSES_EVENT_CUSTOM_TOOL_CALL_INPUT_DELTA,
            RESPONSES_EVENT_COMPLETED,
            RESPONSES_EVENT_INCOMPLETE,
            RESPONSES_EVENT_FAILED,
        ] {
            assert!(e.starts_with(RESPONSES_EVENT_PREFIX), "{e}");
        }
    }
}
