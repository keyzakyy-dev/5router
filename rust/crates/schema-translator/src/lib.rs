//! Port of `open-sse/translator/schema/*` — pure enums, no logic.
//! Values must stay byte-identical to the JS constants: they are discriminators
//! in request/response bodies and SSE chunks.

pub mod blocks;
pub mod concerns;
pub mod defaults;
pub mod finish_reasons;
pub mod roles;
pub mod stream_events;

pub use blocks::*;
pub use defaults::*;
pub use finish_reasons::*;
pub use roles::*;
pub use stream_events::*;
