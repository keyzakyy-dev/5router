//! Port of the pure half of `open-sse/executors/kiro.js` (ADR-086).
//!
//! The executor's transport (`fetch`, `AbortController`, timers, `Response`
//! streams) needs `reqwest` + `tokio`, which are Fase 4. Everything that decides
//! *what* the executor does is pure, and that is what lives here:
//!
//! | module | JS |
//! |---|---|
//! | [`stop`] | `normalizeStopReason`, `stopDisposition`, `mergeStopReason`, `isEllipsisOnly`, `isShortFutureAction` |
//! | [`transform`] | `transformEventStreamToSSE` and its state machine |
//! | [`repair`] | `appendRepairInstruction`, the short-final heuristics |
//! | [`headers`] | `buildHeaders`, `getOrderedBaseUrls`, `buildUrl`, `shouldRetry` |
//!
//! The caller owns the transport: it reads upstream bytes and feeds them to
//! [`transform::TransformState::push_bytes`], then calls
//! [`transform::TransformState::finish`] at EOF. That is the same split ADR-055
//! uses for `fetchImageAsBase64`.

pub mod headers;
pub mod integrity;
pub mod repair;
pub mod stop;
pub mod transform;
