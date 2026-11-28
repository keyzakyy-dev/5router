//! Ports of the OpenAI-compatible entries in `open-sse/translator/request/` and
//! `open-sse/translator/response/` (ADR-064).
//!
//! Each module is one source file's function(s); `register(...)` calls are the
//! engine's wiring and live in the Fase 5 front door, not here.

pub mod antigravity_request;
pub mod claude;
pub mod claude_request;
pub mod claude_to_kiro;
pub mod commandcode;
pub mod commandcode_request;
pub mod cursor;
pub mod cursor_response;
pub mod gemini;
pub mod gemini_response;
pub mod kiro_response;
pub mod kiro_to_claude;
pub mod ollama;
pub mod openai_responses;
pub mod openai_to_antigravity;
pub mod openai_to_claude;
pub mod openai_to_kiro;
pub mod responses_request;
pub mod vertex;
