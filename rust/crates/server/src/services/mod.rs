//! Process supervisors ported from `src/lib/{headroom,pxpipe,tunnel,mcp}/**`
//! (ADR-133). Each module owns one external process family and keeps the
//! source's module-level state in [`crate::state::AppState`] instead of a
//! Node global.

pub mod console_logs;
pub mod headroom;
pub mod mcp;
pub mod project_id;
pub mod pxpipe;
pub mod scheduler;
pub mod tailscale;
pub mod token_refresh;
pub mod token_saver;
pub mod tunnel;
pub mod usage_log;
pub mod web_identity;
pub mod web_login;
