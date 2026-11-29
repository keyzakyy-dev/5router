//! Test-only seams for the integration tests.
//!
//! Compiled only under `cfg(test)` or the never-default `test-hooks` feature,
//! so a production binary has neither this module nor any way to redirect a
//! token endpoint.
//!
//! A process static replaces the environment variable the tests used to set:
//! `setenv` is not thread-safe against a concurrent `getenv` (and is `unsafe`
//! in edition 2024), while the test harness runs a binary's tests in threads.
//! The override is also cleared by the guard's `Drop`, so a panicking test
//! cannot leak it into the next one.

use std::sync::Mutex;

static TOKEN_URL: Mutex<Option<String>> = Mutex::new(None);

/// The override in force, if any.
pub fn token_url() -> Option<String> {
    TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Redirect refresh POSTs for this process until the guard drops.
///
/// Tests that call this must also serialize on their own mutex: the override is
/// process-wide, and two tests with different mocks would overwrite each other.
#[must_use = "the override is cleared when the guard drops; bind it to a named \
              variable (e.g. `let _hook = ...`) and keep it alive while the \
              override is needed"]
pub fn token_url_override(url: impl Into<String>) -> TokenUrlGuard {
    *TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.into());
    TokenUrlGuard
}

/// Clears the override on drop.
pub struct TokenUrlGuard;

impl Drop for TokenUrlGuard {
    fn drop(&mut self) {
        *TOKEN_URL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// Per-endpoint overrides so a multi-hop handler can pin **each** hop: the key
/// is the real URL the handler would call.
static HOST_USAGE: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The override registered for `url`, if any.
///
/// The entry's target matches by prefix, and only the **origin** is replaced:
/// the original path and query are appended to the replacement, so a
/// path-routed mock still sees the real hop.
pub fn host_usage_url(url: &str) -> Option<String> {
    let entry = HOST_USAGE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(target, _)| url.starts_with(target.as_str()))
        .cloned()?;
    let (target, base) = entry;
    let tail = &url[target.len()..];
    Some(format!("{}{}", base.trim_end_matches('/'), tail))
}

/// Redirect named usage URLs for this process until the guard drops.
#[must_use = "the override is cleared when the guard drops; bind it to a named \
              variable and keep it alive while the override is needed"]
pub fn host_usage_override(pairs: impl IntoIterator<Item = (String, String)>) -> HostUsageGuard {
    *HOST_USAGE.lock().unwrap_or_else(|e| e.into_inner()) = pairs.into_iter().collect();
    HostUsageGuard
}

/// Clears the per-host overrides on drop.
pub struct HostUsageGuard;

impl Drop for HostUsageGuard {
    fn drop(&mut self) {
        HOST_USAGE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Per-origin overrides for the chat executors' own hops (deepseek-web's
/// three endpoints, perplexity web's POST). Same prefix rule as the usage set.
static CHAT_HOSTS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// The override registered for `url`, if any.
pub fn chat_host_url(url: &str) -> Option<String> {
    let entry = CHAT_HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(target, _)| url.starts_with(target.as_str()))
        .cloned()?;
    let (target, base) = entry;
    Some(format!(
        "{}{}",
        base.trim_end_matches('/'),
        &url[target.len()..]
    ))
}

/// Redirect named chat-executor origins for this process until the guard drops.
#[must_use = "the override is cleared when the guard drops; bind it to a named \
              variable and keep it alive while the override is needed"]
pub fn chat_host_override(pairs: impl IntoIterator<Item = (String, String)>) -> ChatHostGuard {
    *CHAT_HOSTS.lock().unwrap_or_else(|e| e.into_inner()) = pairs.into_iter().collect();
    ChatHostGuard
}

/// Clears the chat-host overrides on drop.
pub struct ChatHostGuard;

impl Drop for ChatHostGuard {
    fn drop(&mut self) {
        CHAT_HOSTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

static USAGE_URL: Mutex<Option<String>> = Mutex::new(None);

/// The usage-URL override in force, if any.
pub fn usage_url() -> Option<String> {
    USAGE_URL.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Redirect the per-provider usage GET for this process until the guard drops.
///
/// The same process-wide caveat as [`token_url_override`] applies: tests using
/// this must serialize on their own mutex.
#[must_use = "the override is cleared when the guard drops; bind it to a named \
              variable (e.g. `let _hook = ...`) and keep it alive while the \
              override is needed"]
pub fn usage_url_override(url: impl Into<String>) -> UsageUrlGuard {
    *USAGE_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.into());
    UsageUrlGuard
}

/// Clears the usage override on drop.
pub struct UsageUrlGuard;

impl Drop for UsageUrlGuard {
    fn drop(&mut self) {
        *USAGE_URL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

static COPILOT_URL: Mutex<Option<String>> = Mutex::new(None);

/// The Copilot-token exchange override in force, if any.
pub fn copilot_url() -> Option<String> {
    COPILOT_URL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Redirect the GitHub Copilot token exchange for this process until the guard
/// drops. Same process-wide caveat as [`token_url_override`].
#[must_use = "the override is cleared when the guard drops; bind it to a named \
              variable (e.g. `let _hook = ...`) and keep it alive while the \
              override is needed"]
pub fn copilot_url_override(url: impl Into<String>) -> CopilotUrlGuard {
    *COPILOT_URL.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.into());
    CopilotUrlGuard
}

/// Clears the Copilot override on drop.
pub struct CopilotUrlGuard;

impl Drop for CopilotUrlGuard {
    fn drop(&mut self) {
        *COPILOT_URL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}
