//! `open-sse/services/webLogin.js` — the interactive login capture.
//!
//! Flow, in the source's order:
//!
//! 1. Open a **headed** Chromium at the provider's login page, with a persistent
//!    per-profile directory under `<DATA_DIR>/browser-profiles/`, so the user can
//!    log in by hand (and clear any Cloudflare challenge in that window).
//! 2. Poll every [`POLL_INTERVAL_MS`] until every required token from
//!    `webLoginConfig` is present — the readiness rule lives in
//!    [`config_core::web_login_config::is_source_ready`].
//! 3. Serialize the whole cookie jar as a paste-equivalent credential.
//!
//! The session map is process-wide: `POST` starts one and returns at once, and
//! the caller polls `GET ?provider=` for the status.
//!
//! # Why headed
//!
//! The user has to solve the provider's own login. A headless window would make
//! that impossible, so this is the one place in the server that launches a
//! visible browser.
//!
//! # Security notes
//!
//! * The harvested credential is held in memory and handed to the connection
//!   writer; it is never returned to the client (the route sends only a masked
//!   preview).
//! * The profile directory name is sanitized to `[a-zA-Z0-9_-]` (max 40) so a
//!   crafted profile can never traverse out of `browser-profiles/`.
//! * Stale `Singleton*` lock files are cleared before a relaunch, which is what
//!   Chromium needs after a killed session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use browser_cdp_core::{Browser, Cookie, LaunchOptions};

/// `POLL_INTERVAL_MS`.
pub const POLL_INTERVAL_MS: u64 = 1_500;
/// `LOGIN_TIMEOUT_MS`.
pub const LOGIN_TIMEOUT_MS: u64 = 300_000;

/// Where a session is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginStatus {
    Running,
    Success,
    Error,
    Timeout,
    Cancelled,
}

impl LoginStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            LoginStatus::Running => "running",
            LoginStatus::Success => "success",
            LoginStatus::Error => "error",
            LoginStatus::Timeout => "timeout",
            LoginStatus::Cancelled => "cancelled",
        }
    }
}

/// One provider's login session.
#[derive(Debug, Clone)]
pub struct LoginSession {
    pub provider_id: String,
    pub profile: String,
    pub status: LoginStatus,
    pub started_at_ms: i64,
    pub credential: Option<String>,
    pub error: Option<String>,
    /// The connection this login created, once the route has saved it.
    pub saved_connection_id: Option<String>,
    pub account_email: Option<String>,
    pub cancelled: bool,
}

impl LoginSession {
    /// The JSON shape `getWebLoginStatus` returns.
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "providerId": self.provider_id,
            "profile": self.profile,
            "status": self.status.as_str(),
            "startedAt": self.started_at_ms,
        });
        if let Some(error) = &self.error {
            out["error"] = json!(error);
        }
        out
    }

    /// A masked preview of the credential — never the value itself.
    pub fn preview(&self) -> Option<String> {
        self.credential.as_ref().map(|credential| {
            let chars: Vec<char> = credential.chars().collect();
            if chars.len() <= 8 {
                "••••".to_string()
            } else {
                let head: String = chars.iter().take(4).collect();
                let tail: String = chars.iter().skip(chars.len() - 4).collect();
                format!("{head}…{tail}")
            }
        })
    }
}

/// `sessions` + `busyProfiles`, process-wide.
#[derive(Default)]
pub struct LoginManager {
    sessions: Mutex<BTreeMap<String, LoginSession>>,
    busy_profiles: Mutex<BTreeMap<String, String>>,
}

impl LoginManager {
    pub fn status(&self, provider_id: &str) -> Option<LoginSession> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider_id)
            .cloned()
    }

    fn set(&self, session: LoginSession) {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session.provider_id.clone(), session);
    }

    /// Mark a finished login as saved, so the GET does not repeat the write.
    pub fn mark_saved(&self, provider_id: &str, connection_id: &str, email: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get_mut(provider_id) {
            session.saved_connection_id = Some(connection_id.to_string());
            session.account_email = Some(email.to_string());
        }
    }

    /// A finished login whose connection has not been written yet.
    pub fn take_unsaved(&self, provider_id: &str) -> Option<LoginSession> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions
            .get(provider_id)
            .filter(|session| {
                session.status == LoginStatus::Success && session.saved_connection_id.is_none()
            })
            .cloned()
    }

    /// Install a session verbatim. Test-only: a real capture arrives through
    /// [`LoginManager::start`], which needs a browser.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn plant(&self, session: LoginSession) {
        self.set(session);
    }

    /// Turn a finished-but-unsaveable login into the source's `status: "error"`.
    pub fn fail(&self, provider_id: &str, message: &str) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get_mut(provider_id) {
            session.status = LoginStatus::Error;
            session.error = Some(message.to_string());
        }
    }

    /// `cancelWebLogin(providerId)`.
    pub fn cancel(&self, provider_id: &str) -> bool {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        match sessions.get_mut(provider_id) {
            Some(session) if session.status == LoginStatus::Running => {
                session.cancelled = true;
                true
            }
            _ => false,
        }
    }

    /// Reserve a profile for this provider, refusing a concurrent launch on it.
    fn claim_profile(&self, profile: &str, provider: &str) -> Result<(), String> {
        let mut busy = self.busy_profiles.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(owner) = busy.get(profile) {
            return Err(format!(
                "Profile \"{profile}\" is already open for {owner} — finish that login first or \
                 pick another profile"
            ));
        }
        busy.insert(profile.to_string(), provider.to_string());
        Ok(())
    }

    fn release_profile(&self, profile: &str) {
        self.busy_profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(profile);
    }

    /// `startWebLogin(providerId, profileName)`.
    ///
    /// Returns at once; the capture runs in the background and reports through
    /// [`LoginManager::status`].
    pub fn start(
        self: &Arc<Self>,
        provider_id: &str,
        profile_name: &str,
        data_dir: &str,
    ) -> Result<LoginSession, String> {
        let config = config_core::web_login_config::get_web_login_config(provider_id)
            .ok_or_else(|| format!("No web-login config for provider \"{provider_id}\""))?;
        if let Some(existing) = self.status(provider_id) {
            if existing.status == LoginStatus::Running {
                return Ok(existing);
            }
        }
        let profile = sanitize_profile_name(profile_name);
        self.claim_profile(&profile, provider_id)?;

        let session = LoginSession {
            provider_id: provider_id.to_string(),
            profile: profile.clone(),
            status: LoginStatus::Running,
            started_at_ms: chrono::Utc::now().timestamp_millis(),
            credential: None,
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        };
        self.set(session.clone());

        let started = session.clone();
        let manager = self.clone();
        let config = config.clone();
        let dir = profile_dir(data_dir, &profile);
        let provider = provider_id.to_string();
        tokio::spawn(async move {
            let outcome = run_login(&manager, &provider, &config, &dir).await;
            let mut finished = manager.status(&provider).unwrap_or(started);
            match outcome {
                Ok(credential) => {
                    finished.credential = Some(credential);
                    finished.status = LoginStatus::Success;
                }
                Err(LoginError::Cancelled) => finished.status = LoginStatus::Cancelled,
                Err(LoginError::Timeout) => {
                    finished.status = LoginStatus::Timeout;
                    finished.error =
                        Some("Login window timed out after 5 minutes — try again".into());
                }
                Err(LoginError::Other(message)) => {
                    finished.status = LoginStatus::Error;
                    finished.error = Some(message);
                }
            }
            manager.set(finished);
            manager.release_profile(&profile);
        });
        Ok(session)
    }
}

/// Why a capture stopped.
enum LoginError {
    Cancelled,
    Timeout,
    Other(String),
}

/// `sanitizeProfileName(name)`.
pub fn sanitize_profile_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .take(40)
        .collect();
    if cleaned.is_empty() {
        "default".into()
    } else {
        cleaned
    }
}

/// `profileDir(profileName)`.
pub fn profile_dir(data_dir: &str, profile: &str) -> PathBuf {
    Path::new(data_dir)
        .join("browser-profiles")
        .join(sanitize_profile_name(profile))
}

/// `clearStaleSingletonLocks(dir)`.
fn clear_stale_singleton_locks(dir: &Path) {
    for name in ["SingletonLock", "SingletonSocket", "SingletonCookie"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Which `credentialFrom` the config declares.
fn uses_local_storage(config: &config_core::WebLoginConfig) -> bool {
    config.credential_from == Some("localStorageValue")
}

/// Turn the harvested localStorage value into the stored credential.
///
/// `deepseek-web` stores `{"value":"<token>","__version":"0"}`; the executor
/// wants the bare token, so a JSON object's `value` is unwrapped.
pub fn credential_from_local_storage(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or(raw)
            .to_string(),
        _ => raw.to_string(),
    }
}

/// `findCookieValue`/`harvest`'s cookie side: the jar, filtered to the
/// config's domain and sorted by name.
pub fn harvest_cookies(cookies: &[Cookie], cookie_domain: &str) -> BTreeMap<String, String> {
    let want = cookie_domain.trim_start_matches('.').to_lowercase();
    cookies
        .iter()
        .filter(|cookie| !cookie.value.is_empty())
        .filter(|cookie| {
            let host = cookie
                .domain
                .as_deref()
                .unwrap_or("")
                .trim_start_matches('.')
                .to_lowercase();
            want.is_empty() || host == want || host.ends_with(&format!(".{want}"))
        })
        .map(|cookie| (cookie.name.clone(), cookie.value.clone()))
        .collect()
}

/// `cookieHeader` — the sorted `name=value; …` header the source serializes.
pub fn cookie_header(cookies: &[Cookie], cookie_domain: &str) -> String {
    let want = cookie_domain.trim_start_matches('.').to_lowercase();
    let mut matching: Vec<&Cookie> = cookies
        .iter()
        .filter(|cookie| !cookie.value.is_empty())
        .filter(|cookie| {
            let host = cookie
                .domain
                .as_deref()
                .unwrap_or("")
                .trim_start_matches('.')
                .to_lowercase();
            want.is_empty() || host == want || host.ends_with(&format!(".{want}"))
        })
        .collect();
    matching.sort_by(|a, b| a.name.cmp(&b.name));
    matching
        .iter()
        .map(|cookie| format!("{}={}", cookie.name, cookie.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The in-page script that reads the config's localStorage keys.
fn local_storage_script(names: &[String]) -> String {
    format!(
        r#"(() => {{
  const out = {{}};
  for (const name of {names}) {{
    const value = window.localStorage && window.localStorage.getItem(name);
    if (value) out[name] = value;
  }}
  return out;
}})()"#,
        names = serde_json::to_string(names).unwrap_or_else(|_| "[]".into()),
    )
}

/// Run one capture until it succeeds, times out, or is cancelled.
async fn run_login(
    manager: &Arc<LoginManager>,
    provider: &str,
    config: &config_core::WebLoginConfig,
    dir: &Path,
) -> Result<String, LoginError> {
    let _ = std::fs::create_dir_all(dir);
    clear_stale_singleton_locks(dir);

    if let Some(reason) = browser_cdp_core::browser_unavailable() {
        return Err(LoginError::Other(reason));
    }

    // A headed window is the whole point: the user signs in by hand.
    let browser = Browser::launch_with_profile(
        LaunchOptions {
            headless: false,
            user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like \
                         Gecko) Chrome/149.0.0.0 Safari/537.36"
                .into(),
            locale: "en-US".into(),
            timezone: "America/New_York".into(),
            viewport: (1280, 800),
        },
        Some(dir),
    )
    .await
    .map_err(|error| {
        if browser_cdp_core::is_missing_browser(&error) {
            LoginError::Other(
                "No Chrome/Chromium executable found — set CHROME_PATH or install Google Chrome"
                    .into(),
            )
        } else {
            LoginError::Other(error)
        }
    })?;

    let page = browser.page().clone();
    let _ = page.goto(config.login_url, Duration::from_secs(60)).await;

    let storage_names: Vec<String> = config
        .token_sources
        .iter()
        .filter(|source| source.kind == "localStorage")
        .map(|source| source.name.to_string())
        .collect();

    let deadline = Instant::now() + Duration::from_millis(LOGIN_TIMEOUT_MS);
    let outcome = loop {
        if Instant::now() >= deadline {
            break Err(LoginError::Timeout);
        }
        if manager
            .status(provider)
            .is_some_and(|session| session.cancelled)
        {
            break Err(LoginError::Cancelled);
        }
        tokio::time::sleep(Duration::from_millis(POLL_INTERVAL_MS)).await;

        let cookies = read_all_cookies(&page).await;
        let jar = harvest_cookies(&cookies, config.cookie_domain);

        let mut local_storage: BTreeMap<String, String> = BTreeMap::new();
        if !storage_names.is_empty() {
            if let Ok(Value::Object(found)) = page
                .evaluate(
                    &local_storage_script(&storage_names),
                    Duration::from_secs(10),
                )
                .await
            {
                for (key, value) in found {
                    if let Some(text) = value.as_str() {
                        if !text.is_empty() {
                            local_storage.insert(key, text.to_string());
                        }
                    }
                }
            }
        }

        if !config_core::web_login_config::is_source_ready(config, &jar, &local_storage) {
            continue;
        }
        let credential = if uses_local_storage(config) {
            let source = config.token_sources.first().map(|s| s.name).unwrap_or("");
            match local_storage.get(source) {
                Some(raw) => credential_from_local_storage(raw),
                None => continue,
            }
        } else {
            cookie_header(&cookies, config.cookie_domain)
        };
        break Ok(credential);
    };

    browser.shutdown().await;
    clear_stale_singleton_locks(dir);
    // Chrome's caches balloon past the session data we keep, and rebuilding
    // them is free while the profile is closed. Pruning here is what stops a
    // login profile from growing to hundreds of MB.
    let pruned = utils_core::browser_profile_cache::prune_profile_caches(dir);
    if pruned.freed_bytes > 0 {
        eprintln!(
            "[webLogin] pruned {} from profile {}",
            utils_core::browser_profile_cache::format_bytes(pruned.freed_bytes),
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("default")
        );
    }
    outcome
}

/// Every cookie the page's browser holds.
async fn read_all_cookies(page: &browser_cdp_core::PageSession) -> Vec<Cookie> {
    let Ok(value) = page.send("Network.getAllCookies", json!({})).await else {
        return Vec::new();
    };
    browser_cdp_core::cookies_from_json(&value.get("cookies").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(name: &str, value: &str, domain: &str) -> Cookie {
        Cookie {
            name: name.into(),
            value: value.into(),
            domain: Some(domain.into()),
            path: "/".into(),
            url: None,
            secure: true,
            http_only: false,
            expires: None,
        }
    }

    #[test]
    fn a_profile_name_is_sanitized_and_capped() {
        // Each offending character becomes one `-` (the source's `replace(/…/g, "-")`).
        assert_eq!(
            sanitize_profile_name("my profile/../etc"),
            "my-profile----etc"
        );
        assert_eq!(sanitize_profile_name(""), "default");
        assert_eq!(sanitize_profile_name("   "), "default");
        assert_eq!(sanitize_profile_name(&"a".repeat(60)).len(), 40);
    }

    #[test]
    fn a_traversal_attempt_cannot_leave_the_profile_root() {
        let dir = profile_dir("/data", "../../etc");
        assert!(dir.starts_with("/data/browser-profiles"));
        assert!(!dir.to_string_lossy().contains(".."));
    }

    #[test]
    fn cookies_are_filtered_by_domain_and_sorted_in_the_header() {
        let cookies = vec![
            cookie("zeta", "1", ".grok.com"),
            cookie("alpha", "2", "grok.com"),
            cookie("other", "3", ".example.com"),
        ];
        let header = cookie_header(&cookies, ".grok.com");
        assert_eq!(header, "alpha=2; zeta=1");
        let jar = harvest_cookies(&cookies, ".grok.com");
        assert_eq!(jar.len(), 2);
        assert!(!jar.contains_key("other"));
    }

    #[test]
    fn an_empty_cookie_value_is_dropped() {
        let cookies = vec![cookie("empty", "", ".grok.com")];
        assert!(cookie_header(&cookies, ".grok.com").is_empty());
        assert!(harvest_cookies(&cookies, ".grok.com").is_empty());
    }

    #[test]
    fn a_local_storage_credential_is_unwrapped_from_its_json_object() {
        assert_eq!(
            credential_from_local_storage("{\"value\":\"token-1\",\"__version\":\"0\"}"),
            "token-1"
        );
        // A bare token passes through untouched.
        assert_eq!(credential_from_local_storage("bare-token"), "bare-token");
        // A JSON value that is not an object keeps the raw text.
        assert_eq!(credential_from_local_storage("\"quoted\""), "\"quoted\"");
    }

    #[test]
    fn the_preview_never_shows_the_whole_credential() {
        let mut session = LoginSession {
            provider_id: "grok-web".into(),
            profile: "default".into(),
            status: LoginStatus::Success,
            started_at_ms: 0,
            credential: Some("abcdefghijklmnop".into()),
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        };
        assert_eq!(session.preview().as_deref(), Some("abcd…mnop"));
        session.credential = Some("short".into());
        assert_eq!(session.preview().as_deref(), Some("••••"));
        session.credential = None;
        assert_eq!(session.preview(), None);
    }

    #[test]
    fn a_second_login_on_a_busy_profile_is_refused() {
        let manager = Arc::new(LoginManager::default());
        manager.claim_profile("default", "grok-web").expect("first");
        let error = manager.claim_profile("default", "chatgpt-web").unwrap_err();
        assert!(error.contains("already open for grok-web"));
        manager.release_profile("default");
        assert!(manager.claim_profile("default", "chatgpt-web").is_ok());
    }

    #[test]
    fn cancelling_only_works_on_a_running_session() {
        let manager = LoginManager::default();
        assert!(!manager.cancel("grok-web"));
        manager.set(LoginSession {
            provider_id: "grok-web".into(),
            profile: "default".into(),
            status: LoginStatus::Running,
            started_at_ms: 0,
            credential: None,
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        });
        assert!(manager.cancel("grok-web"));
        manager.set(LoginSession {
            provider_id: "chatgpt-web".into(),
            profile: "default".into(),
            status: LoginStatus::Success,
            started_at_ms: 0,
            credential: Some("x".into()),
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        });
        assert!(!manager.cancel("chatgpt-web"));
    }

    #[test]
    fn only_a_finished_unsaved_login_is_offered_for_writing() {
        let manager = LoginManager::default();
        manager.set(LoginSession {
            provider_id: "grok-web".into(),
            profile: "default".into(),
            status: LoginStatus::Running,
            started_at_ms: 0,
            credential: None,
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        });
        assert!(manager.take_unsaved("grok-web").is_none());
        manager.set(LoginSession {
            provider_id: "grok-web".into(),
            profile: "default".into(),
            status: LoginStatus::Success,
            started_at_ms: 0,
            credential: Some("x".into()),
            error: None,
            saved_connection_id: None,
            account_email: None,
            cancelled: false,
        });
        assert!(manager.take_unsaved("grok-web").is_some());
        manager.mark_saved("grok-web", "conn-1", "a@b.c");
        assert!(manager.take_unsaved("grok-web").is_none());
    }
}
