pub mod capabilities;
pub mod capabilities_generated;
pub mod claude_format;
pub mod openai_format;
pub mod thinking;
pub mod thinking_levels;

pub use capabilities::{
    base_model, get_capabilities_for_model, is_commandcode_text_only, is_gemini4_model,
    looks_like_vision_model, match_pattern, model_row, pattern_for_model, provider_model_row,
    CapValue, Fields, ModelCapabilities,
};
pub use claude_format::{
    ensure_trailing_user_turn, fix_tool_use_ordering, has_valid_content, hoist_tool_result_images,
    is_valid_claude_signature, last_cacheable_tool_index, normalize_message_content,
    prepare_claude_request, DEFAULT_THINKING_CLAUDE_SIGNATURE,
};
pub use openai_format::{filter_to_openai_format, FilterOptions};
pub use thinking::{apply_thinking, resolve_thinking_format};
pub use thinking_levels::get_thinking_levels;

pub use formats_core::provider_helpers::{
    has_thinking_config, is_last_message_from_user, is_openai_compatible,
    normalize_thinking_config, resolve_openai_compatible_api_type,
};

#[cfg(test)]
mod tests;
