//! Port of `open-sse/rtk/filters/*` — the pure string transforms the RTK token
//! saver applies to `tool_result` content (ADR-047).
//!
//! Every function takes the tool output as text and returns the compressed
//! text; nothing here reads a clock, a file, or an environment variable. The
//! caps are the JS constants (`open-sse/rtk/constants.js`), mirrored at the
//! bottom of this file.
//!
//! `smartTruncate.filterName` and siblings are JS-only labelling consumed by
//! `registry.js`; they are not part of a filter's behaviour, so no Rust
//! equivalent is defined here.

pub mod autodetect;
pub mod build_output;
pub mod compress;
pub mod constants;
pub mod dedup_log;
pub mod find;
pub mod git_diff;
pub mod git_log;
pub mod git_status;
pub mod grep;
pub mod ls;
pub mod read_numbered;
pub mod search_list;
pub mod smart_truncate;
pub mod tree;

pub use autodetect::{auto_detect_filter, safe_apply, Detected};
pub use build_output::build_output;
pub use compress::{compress_messages, format_rtk_log, RtkHit, RtkStats};
pub use dedup_log::dedup_log;
pub use find::find;
pub use git_diff::git_diff;
pub use git_log::git_log;
pub use git_status::git_status;
pub use grep::grep;
pub use ls::ls;
pub use read_numbered::read_numbered;
pub use search_list::search_list;
pub use smart_truncate::smart_truncate;
pub use tree::tree;

// --- caps, from `open-sse/rtk/constants.js` --------------------------------
pub const GIT_DIFF_HUNK_MAX_LINES: usize = 100;
pub const GIT_LOG_MAX_LINES: usize = constants::GIT_LOG_MAX_LINES;
pub const DEDUP_LINE_MAX: usize = 2000;
pub const GREP_PER_FILE_MAX: usize = 10;
pub const FIND_PER_DIR_MAX: usize = 10;
pub const FIND_TOTAL_DIR_MAX: usize = 20;
pub const STATUS_MAX_FILES: usize = 10;
pub const STATUS_MAX_UNTRACKED: usize = 10;
pub const LS_EXT_SUMMARY_TOP: usize = 5;
pub const TREE_MAX_LINES: usize = 200;
pub const SEARCH_LIST_PER_DIR_MAX: usize = 10;
pub const SEARCH_LIST_TOTAL_DIR_MAX: usize = 20;
pub const SMART_TRUNCATE_HEAD: usize = 120;
pub const SMART_TRUNCATE_TAIL: usize = 60;
pub const SMART_TRUNCATE_MIN_LINES: usize = constants::SMART_TRUNCATE_MIN_LINES;

/// `LS_NOISE_DIRS`, in the source's order.
pub const LS_NOISE_DIRS: [&str; 25] = [
    "node_modules",
    ".git",
    "target",
    "__pycache__",
    ".next",
    "dist",
    "build",
    ".cache",
    ".turbo",
    ".vercel",
    ".pytest_cache",
    ".mypy_cache",
    ".tox",
    ".venv",
    "venv",
    "env",
    "coverage",
    ".nyc_output",
    ".DS_Store",
    "Thumbs.db",
    ".idea",
    ".vscode",
    ".vs",
    "*.egg-info",
    ".eggs",
];
