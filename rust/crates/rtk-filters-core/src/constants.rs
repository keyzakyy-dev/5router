//! The caps from `open-sse/rtk/constants.js` that more than one module needs.
//!
//! The rest stay in `lib.rs` next to the module that owns them.

/// `DETECT_WINDOW` — how many characters `autoDetectFilter` peeks at.
pub const DETECT_WINDOW: usize = 1024;
/// `READ_NUMBERED_MIN_HIT_RATIO`.
pub const READ_NUMBERED_MIN_HIT_RATIO: f64 = 0.7;
/// `SMART_TRUNCATE_MIN_LINES`.
pub const SMART_TRUNCATE_MIN_LINES: usize = 250;
/// `GIT_LOG_MAX_LINES` — the `gitLog` default.
pub const GIT_LOG_MAX_LINES: usize = 200;
/// `RAW_CAP` — 10 MiB; above this the RTK pass is skipped.
pub const RAW_CAP: usize = 10 * 1024 * 1024;
/// `MIN_COMPRESS_SIZE` — below this the RTK pass is skipped.
pub const MIN_COMPRESS_SIZE: usize = 500;
