//! The Rust front door: bind config, process state and the middleware that
//! replaces `custom-server.js` + `src/dashboardGuard.js` (ADR-115).
//!
//! Phase 3 scope, in the order the prompt lists it: server/runtime, bind rule,
//! IP/local-only and peer-token checks *before* any protected route is reachable,
//! then the routes themselves. Routes land in [`routes`] as each is ported; a
//! route that is not ported yet is simply absent from the router, so it cannot be
//! reached by accident (there is no proxy fallback to Next in the final binary).

pub mod app;
pub mod chat;
pub mod cli;
/// Generated `CLI_TOOLS` id list (`tests/compat/gen-cli-tool-ids.mjs`).
pub mod cli_tool_ids;
pub mod config;
pub mod guard;
pub mod key_access;
pub mod relay;
pub mod relay_sources;
pub mod routes;
pub mod services;
pub mod spa;
/// Generated route table from `src/app/**/page.js` (`tests/compat/gen-spa-routes.mjs`).
pub mod spa_routes;
pub mod state;
pub mod url_shape;
pub mod usage;

/// Shared test fixtures (in-memory DB, throwaway `DATA_DIR`). Integration tests
/// build the lib without `cfg(test)`, so the never-default `test-hooks` feature
/// is what makes this visible to them; a production build has neither.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub mod test_support;

/// Test-only seams (token-endpoint override). Absent from a production build:
/// `test-hooks` is never a default feature.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub mod test_hooks;

pub use config::{BindConfig, RuntimeConfig, DEFAULT_BIND, DEFAULT_PORT};
pub use state::AppState;

/// JSON error body in the source's shape: `{ "error": "..." }`.
pub fn error_body(message: &str) -> serde_json::Value {
    serde_json::json!({ "error": message })
}
