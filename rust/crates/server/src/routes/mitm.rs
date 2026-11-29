//! `/api/cli-tools/antigravity-mitm` and its `/alias` sibling (ADR-133).
//!
//! The MITM manager itself (certificate authority, DNS interception, the proxy
//! server) is out of scope for this port — it is the same helper-process class as
//! the tunnel/tray pieces, and `MIGRATION_PLAN.md` keeps it as a JS helper. What
//! this module **does** own is the dashboard contract those routes expose:
//!
//! * `GET /antigravity-mitm` reports the manager's status shape, with `running:
//!   false` and every capability flag derived from what this process knows;
//! * `POST /antigravity-mitm` validates the api key, privilege and router base
//!   URL exactly as the source does, persists the base URL, then answers
//!   `501 mitm_manager_unavailable`, because starting the proxy requires the helper;
//! * `/alias` reads and writes the `mitmAlias` kv table, and — like the source —
//!   refuses writes while DNS is not enabled for that tool.
//!
//! Answering 501 for start/stop is deliberate: reporting `running: true` without a
//! proxy would make the dashboard claim traffic is being intercepted when it is
//! not.

use std::sync::{Arc, OnceLock};

use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

use crate::state::AppState;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/cli-tools/antigravity-mitm",
            get(status)
                .post(start)
                .delete(stop_with_body)
                .patch(toggle_dns),
        )
        .route(
            "/api/cli-tools/antigravity-mitm/alias",
            get(alias_get).put(alias_put),
        )
}

const DEFAULT_ROUTER_BASE: &str = "http://localhost:60606";

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn is_win() -> bool {
    cfg!(windows)
}

/// `checkIsAdmin()` — root on unix, an elevated shell on Windows.
///
/// Cached: the status endpoint is polled by the dashboard and each probe is a
/// process spawn.
fn is_admin() -> bool {
    static ADMIN: OnceLock<bool> = OnceLock::new();
    *ADMIN.get_or_init(|| {
        if is_win() {
            std::process::Command::new("cmd")
                .args(["/C", "net session >nul 2>&1"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        } else {
            std::process::Command::new("id")
                .arg("-u")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
                .unwrap_or(false)
        }
    })
}

/// `isSudoAvailable()` — `sudo` present in PATH. A minimal container without it
/// runs the hosts edit as the same user, so no password is ever needed
/// (`dnsConfig.js:50-63`).
fn is_sudo_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("sh")
            .args(["-c", "command -v sudo"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

/// `canRunSudoWithoutPassword()` — `sudo -n true` succeeds (passwordless sudo).
fn can_run_sudo_without_password() -> bool {
    std::process::Command::new("sudo")
        .args(["-n", "true"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// `isSudoPasswordRequired()` — `!IS_WIN && isSudoAvailable() && !canRunSudoWithoutPassword()`.
fn is_sudo_password_required() -> bool {
    !is_win() && is_sudo_available() && !can_run_sudo_without_password()
}

/// `TOOL_HOSTS` (`mitmToolHosts.js`) — the hosts each tool needs redirected.
const TOOL_HOSTS: &[(&str, &[&str])] = &[
    (
        "antigravity",
        &[
            "daily-cloudcode-pa.googleapis.com",
            "cloudcode-pa.googleapis.com",
        ],
    ),
    ("copilot", &["api.individual.githubcopilot.com"]),
    (
        "kiro",
        &[
            "runtime.us-east-1.kiro.dev",
            "q.us-east-1.amazonaws.com",
            "codewhisperer.us-east-1.amazonaws.com",
        ],
    ),
    ("cursor", &["api2.cursor.sh"]),
];

/// `HOSTS_FILE` (`dnsConfig.js:38`).
fn hosts_file() -> std::path::PathBuf {
    if is_win() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        std::path::Path::new(&root)
            .join("System32")
            .join("drivers")
            .join("etc")
            .join("hosts")
    } else {
        std::path::PathBuf::from("/etc/hosts")
    }
}

/// `checkAllDNSStatus()` — every tool's hosts all present in the hosts file.
///
/// Reads only; an unreadable file reports every tool `false`, as the source's
/// `catch` does. This is truthful even though this build cannot *write* the
/// entries: the user may have installed them with the helper or by hand.
fn check_all_dns_status() -> Value {
    match std::fs::read_to_string(hosts_file()) {
        Ok(content) => dns_status_from_hosts(&content),
        Err(_) => dns_status_from_hosts(""),
    }
}

/// The map half of `checkAllDNSStatus()`, split out so a test can drive it.
fn dns_status_from_hosts(content: &str) -> Value {
    let mut out = serde_json::Map::new();
    for (tool, hosts) in TOOL_HOSTS {
        out.insert(
            (*tool).to_string(),
            Value::Bool(hosts.iter().all(|h| content.contains(h))),
        );
    }
    Value::Object(out)
}

/// `requiresSudoPassword(pwd)` — an already-cached password counts as present;
/// this build keeps no password cache, so only an explicit body value can satisfy it.
fn requires_sudo_password(provided: Option<&str>) -> bool {
    if is_win() {
        return false;
    }
    provided.map(str::trim).unwrap_or("").is_empty() && is_sudo_password_required()
}

/// `checkPrivilege(pwd)`.
fn check_privilege(provided: Option<&str>) -> bool {
    if is_admin() {
        return true;
    }
    if is_win() {
        return false;
    }
    if !is_sudo_password_required() {
        return true;
    }
    !provided.map(str::trim).unwrap_or("").is_empty()
}

/// `normalizeMitmRouterBaseUrlInput(input)` — empty means the default; a
/// non-http(s) scheme is an error.
pub fn normalize_router_base(input: Option<&str>) -> Result<String, &'static str> {
    let Some(raw) = input else {
        return Ok(DEFAULT_ROUTER_BASE.to_string());
    };
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if trimmed.is_empty() {
        return Ok(DEFAULT_ROUTER_BASE.to_string());
    }
    let parsed = reqwest::Url::parse(&trimmed).map_err(|_| "Invalid MITM router URL")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("MITM router URL must use http or https");
    }
    Ok(trimmed)
}

async fn status(State(state): State<Arc<AppState>>) -> Response {
    let stored = db_repos::settings::get_settings(&state.db, None)
        .ok()
        .and_then(|s| {
            s.get("mitmRouterBaseUrl")
                .and_then(Value::as_str)
                .map(|v| v.trim().to_string())
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_ROUTER_BASE.to_string());

    // No MITM helper runs under this binary, so every capability is false and
    // there is no password cache.
    let has_cached_password = false;
    Json(json!({
        "running": false,
        "pid": Value::Null,
        "certExists": false,
        "certTrusted": false,
        // Computed from the hosts file, not faked: the panel gates each tool's
        // toggle and mapping editor on this map (`MitmPageClient.js:104`).
        "dnsStatus": check_all_dns_status(),
        "hasCachedPassword": has_cached_password,
        "isWin": is_win(),
        "needsSudoPassword": !is_win() && !has_cached_password && is_sudo_password_required(),
        "isAdmin": is_admin(),
        "mitmRouterBaseUrl": stored,
    }))
    .into_response()
}

async fn start(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let api_key = body
        .get("apiKey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let sudo = body.get("sudoPassword").and_then(Value::as_str);

    if api_key.is_empty() || requires_sudo_password(sudo) {
        let message = if api_key.is_empty() {
            "Missing apiKey"
        } else {
            "Missing sudoPassword"
        };
        return err_json(StatusCode::BAD_REQUEST, message);
    }

    if !check_privilege(sudo) {
        let message = if is_win() {
            "Administrator required — restart 5Router as Administrator"
        } else {
            "Root or sudo password required to start MITM"
        };
        return err_json(StatusCode::FORBIDDEN, message);
    }

    if let Some(raw) = body.get("mitmRouterBaseUrl").and_then(Value::as_str) {
        match normalize_router_base(Some(raw)) {
            Ok(normalized) => {
                let update = json!({ "mitmRouterBaseUrl": normalized });
                if let Err(e) = db_repos::settings::update_settings(&state.db, &update, None) {
                    eprintln!("Error saving MITM router base: {e}");
                    return err_json(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Failed to start MITM server",
                    );
                }
            }
            Err(message) => return err_json(StatusCode::BAD_REQUEST, message),
        }
    }

    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "code": "mitm_manager_unavailable",
            "error": "The MITM proxy runs as a helper process; this build has no manager to start it.",
            "running": false,
        })),
    )
        .into_response()
}

/// `DELETE /api/cli-tools/antigravity-mitm` — stop the MITM server.
///
/// Nothing was started in this build, so stopping is a truthful no-op: the
/// source's success shape with `running: false`.
async fn stop_with_body(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    if requires_sudo_password(body.get("sudoPassword").and_then(Value::as_str)) {
        return err_json(StatusCode::BAD_REQUEST, "Missing sudoPassword");
    }
    Json(json!({ "success": true, "running": false })).into_response()
}

/// `PATCH /api/cli-tools/antigravity-mitm` — toggle per-tool DNS or trust the CA.
///
/// The DNS edits and CA install are privileged helpers this build does not
/// ship, so the verbs are validated in the source's order (a malformed action is
/// a 400, a privileged action without privilege a 403) and then answered with the
/// source's "unavailable" shape rather than a fabricated success.
async fn toggle_dns(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or("");
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let sudo = body.get("sudoPassword").and_then(Value::as_str);
    if tool.is_empty() || action.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "tool and action required");
    }
    if requires_sudo_password(sudo) {
        return err_json(StatusCode::BAD_REQUEST, "Missing sudoPassword");
    }
    if !check_privilege(sudo) {
        let message = if is_win() {
            "Administrator required — restart 5Router as Administrator"
        } else {
            "Root or sudo password required to modify DNS"
        };
        return err_json(StatusCode::FORBIDDEN, message);
    }
    if !matches!(action, "enable" | "disable" | "trust-cert") {
        return err_json(
            StatusCode::BAD_REQUEST,
            "action must be enable, disable, or trust-cert",
        );
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "code": "mitm_manager_unavailable",
            "error": "The MITM DNS/CA helpers are not part of this build.",
            "success": false,
        })),
    )
        .into_response()
}

#[derive(serde::Deserialize, Default)]
struct AliasQuery {
    tool: Option<String>,
}

async fn alias_get(State(state): State<Arc<AppState>>, Query(q): Query<AliasQuery>) -> Response {
    let tool = q.tool.as_deref().filter(|t| !t.is_empty());
    match db_repos::alias::get_mitm_alias(&state.db, tool) {
        Ok(aliases) => Json(json!({ "aliases": aliases })).into_response(),
        Err(e) => {
            eprintln!("Error fetching MITM aliases: {e}");
            err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch aliases")
        }
    }
}

async fn alias_put(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let tool = body.get("tool").and_then(Value::as_str).unwrap_or("");
    if body.get("mappings").and_then(Value::as_object).is_none() {
        return err_json(StatusCode::BAD_REQUEST, "tool and mappings required");
    }
    if tool.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "tool and mappings required");
    }
    // The source gates edits on DNS being enabled for the tool
    // (`alias/route.js:35-41`). The status is read from the hosts file, so a
    // machine where the entries are installed can save mappings.
    let enabled = check_all_dns_status()
        .get(tool)
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !enabled {
        return err_json(
            StatusCode::FORBIDDEN,
            &format!("DNS must be enabled for {tool} before editing model mappings"),
        );
    }

    // `filtered`: blank values are dropped and the rest trimmed.
    let mut filtered = serde_json::Map::new();
    if let Some(mappings) = body.get("mappings").and_then(Value::as_object) {
        for (alias, model) in mappings {
            if let Some(text) = model.as_str() {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    filtered.insert(alias.clone(), Value::String(trimmed.to_string()));
                }
            }
        }
    }
    let filtered = Value::Object(filtered);
    if let Err(e) = db_repos::alias::set_mitm_alias_all(&state.db, tool, &filtered) {
        eprintln!("Error saving MITM aliases: {e}");
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to save aliases");
    }
    Json(json!({ "success": true, "aliases": filtered })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `checkAllDNSStatus()` reports one boolean per tool, not an empty object —
    /// the panel reads `dnsStatus[tool]` to draw each toggle
    /// (`MitmPageClient.js:104`).
    #[test]
    fn dns_status_reports_every_tool_from_the_hosts_text() {
        let empty = dns_status_from_hosts("");
        for tool in ["antigravity", "copilot", "kiro", "cursor"] {
            assert_eq!(empty.get(tool), Some(&Value::Bool(false)), "{tool}");
        }

        // Only `copilot`'s single host is present.
        let partial = dns_status_from_hosts("127.0.0.1 api.individual.githubcopilot.com\n");
        assert_eq!(partial.get("copilot"), Some(&Value::Bool(true)));
        assert_eq!(partial.get("cursor"), Some(&Value::Bool(false)));

        // A tool with several hosts needs all of them.
        let half_kiro = dns_status_from_hosts("127.0.0.1 runtime.us-east-1.kiro.dev\n");
        assert_eq!(half_kiro.get("kiro"), Some(&Value::Bool(false)));
        let full_kiro = dns_status_from_hosts(
            "127.0.0.1 runtime.us-east-1.kiro.dev\n127.0.0.1 q.us-east-1.amazonaws.com\n127.0.0.1 codewhisperer.us-east-1.amazonaws.com\n",
        );
        assert_eq!(full_kiro.get("kiro"), Some(&Value::Bool(true)));
        assert_eq!(full_kiro.get("antigravity"), Some(&Value::Bool(false)));
    }

    /// A tool whose hosts are missing must not be writable: the source rejects
    /// the PUT with 403 (`alias/route.js:35-41`).
    #[test]
    fn alias_write_is_gated_on_the_tools_dns_state() {
        let empty = dns_status_from_hosts("");
        assert!(!empty["antigravity"].as_bool().unwrap());
        let enabled = dns_status_from_hosts("api2.cursor.sh\n");
        assert!(enabled["cursor"].as_bool().unwrap());
    }

    #[test]
    fn router_base_normalization_matches_the_source() {
        assert_eq!(normalize_router_base(None).unwrap(), DEFAULT_ROUTER_BASE);
        assert_eq!(
            normalize_router_base(Some("   ")).unwrap(),
            DEFAULT_ROUTER_BASE
        );
        assert_eq!(
            normalize_router_base(Some("https://router.example.com/")).unwrap(),
            "https://router.example.com"
        );
        assert_eq!(
            normalize_router_base(Some("ftp://router")).unwrap_err(),
            "MITM router URL must use http or https"
        );
        assert_eq!(
            normalize_router_base(Some("not a url")).unwrap_err(),
            "Invalid MITM router URL"
        );
    }
}
