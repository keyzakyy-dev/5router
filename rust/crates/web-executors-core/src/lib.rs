//! Pure halves of the browser-backed web executors.
//!
//! Each module is the half of one `open-sse/executors/*.js` that holds no
//! socket: request shaping, upstream parsing, response writers. The page flows
//! live in `crates/server/src/routes/chat/` because they need the CDP driver,
//! the HTTP client and the app state.
//!
//! | JS | Rust |
//! |---|---|
//! | `translator/webTools.js` + `executors/chatgptWebTools.js` | [`web_tools`] |
//! | `executors/muse-web.js`, `muse-web/{session,prompt}.js` | [`muse`] |
//! | `executors/chatgpt-web/*` | [`chatgpt`] |
//! | `executors/gemini-web.js`, `gemini-web/*` | [`gemini`] |
//! | `executors/grok-web.js`, `grok-web-tools.js` | [`grok`] |

pub mod chatgpt;
pub mod gemini;
pub mod grok;
pub mod muse;
pub mod veoaifree;
pub mod web_tools;
