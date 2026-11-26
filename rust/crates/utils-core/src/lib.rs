//! Port of the pure parts of `open-sse/utils/*` — Cluster 1b, stage 1.
//!
//! Eleven units are moved in full; four are moved partially (`tag_blocks`,
//! `web_cookie_auth`, `claude_cli_version`, `request_logger`). Deferred parts and
//! their target phase are recorded in `rust/DECISIONS.md` ADR-010. A partially
//! ported module is named `partial` in that ADR and its deferred functions are
//! simply absent here — nothing pretends to be a complete port.

pub mod base64_node;
pub mod browser_profile_cache;
pub mod claude_cli_version;
pub mod claude_signature;
pub mod client_detector;
pub mod cline_auth;
pub mod cn;
pub mod codex_tool_schema;
pub mod combo_helpers;
pub mod connection_status;
pub mod debug_log;
pub mod gemini_cookies;
pub mod gemini_long_decode;
pub mod kiro_create_response;
pub mod kiro_external_idp;
pub mod kiro_external_idp_error;
pub mod kiro_session_replay;
pub mod model_markers;
pub mod model_search_filter;
pub mod ollama_transform;
pub mod reasoning_content_injector;
pub mod request_logger;
pub mod session_manager;
pub mod shared_index;
pub mod sse;
pub mod tag_blocks;
pub mod thought_signature;
pub mod upstream_headers;
pub mod utf16;
pub mod web_cookie_auth;
pub mod web_identity;
pub mod writable_data_dir;

pub use base64_node as base64;
pub use claude_cli_version::*;
pub use claude_signature::*;
pub use client_detector::*;
pub use cline_auth::*;
pub use cn::*;
pub use codex_tool_schema::*;
pub use connection_status::*;
pub use debug_log::*;
pub use gemini_cookies::*;
pub use gemini_long_decode::*;
pub use kiro_session_replay::{
    KiroReplayInput, KiroReplayOutput, KiroSessionStore, SESSION_TTL_MS as KIRO_SESSION_TTL_MS,
};
pub use model_markers::*;
pub use model_search_filter::*;
pub use ollama_transform::*;
// `request_logger::format_timestamp` would collide with `debug_log`'s; the two
// format different things (HH:MM:SS vs YYYYMMDD_HHmmss_SSS), so both stay
// reachable through their module path.
pub use request_logger::{mask_sensitive_headers, session_folder_name};
pub use session_manager::*;
pub use shared_index::*;
pub use sse::*;
pub use tag_blocks::*;
pub use thought_signature::{
    signature_family, MemorySignatures, SignatureEntry, MAX_SIGNATURES as SIGNATURE_MAX,
    MEMORY_TTL_MS as SIGNATURE_TTL_MS,
};
pub use upstream_headers::*;
pub use web_cookie_auth::*;
