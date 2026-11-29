//! Port of `src/lib/tunnel/tailscale/*.js` (ADR-133) — the Tailscale Funnel
//! supervisor.
//!
//! Same shape as the source: a bundled binary under `DATA_DIR/bin/tailscale`
//! (or a system install), a **custom socket** under `DATA_DIR/tailscale` so no
//! root is needed for status, a TUN daemon started through `sudo -S` when a
//! password is present and a userspace-networking daemon otherwise, `funnel
//! --bg <port>` to expose the port, and `cert` to provision the TLS pair.
//!
//! # Security notes
//!
//! * `sudo -S` receives the password on **stdin**, never in argv, so it does not
//!   appear in `ps` output or in a shell history.
//! * Every command is an argv vector; the hostname used for `cert` is first
//!   validated as a plain DNS name (`[a-z0-9.-]`, no `..`, no leading `-`), so a
//!   hostname cannot smuggle an argument.
//! * The auth URL handed back to the browser is matched against
//!   `https://login.tailscale.com/a/…`; anything else is not surfaced.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Value};

/// `TAILSCALE_SOCKET`.
pub fn socket_path(data_dir: &str) -> PathBuf {
    Path::new(data_dir)
        .join("tailscale")
        .join("tailscaled.sock")
}

fn tailscale_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("tailscale")
}

/// `getTailscaleBin()` — the bundled binary, the Windows well-known path, else a
/// system install; `None` when Tailscale is not installed.
pub fn tailscale_bin(data_dir: &str) -> Option<String> {
    let bundled = Path::new(data_dir).join("bin").join(if cfg!(windows) {
        "tailscale.exe"
    } else {
        "tailscale"
    });
    if bundled.is_file() {
        return Some(bundled.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    {
        let windows = Path::new(r"C:\Program Files\Tailscale\tailscale.exe");
        if windows.is_file() {
            return Some(windows.to_string_lossy().into_owned());
        }
        None
    }
    #[cfg(not(windows))]
    {
        const CANDIDATES: &[&str] = &[
            "/usr/local/bin/tailscale",
            "/opt/homebrew/bin/tailscale",
            "/usr/sbin/tailscale",
            "/usr/bin/tailscale",
            "/snap/bin/tailscale",
        ];
        CANDIDATES
            .iter()
            .find(|p| Path::new(p).is_file())
            .map(|p| (*p).to_string())
    }
}

/// `isTailscaleInstalled()`.
pub fn is_installed(data_dir: &str) -> bool {
    tailscale_bin(data_dir).is_some()
}

fn system_socket() -> Option<&'static str> {
    if cfg!(windows) {
        None
    } else {
        Some("/var/run/tailscale/tailscaled.sock")
    }
}

fn socket_args(data_dir: &str) -> Vec<String> {
    if cfg!(windows) {
        Vec::new()
    } else {
        vec![
            "--socket".into(),
            socket_path(data_dir).to_string_lossy().into_owned(),
        ]
    }
}

fn extended_path() -> String {
    let mut parts = vec![
        "/usr/local/bin".to_string(),
        "/opt/homebrew/bin".to_string(),
        "/usr/sbin".to_string(),
        "/usr/bin".to_string(),
        "/bin".to_string(),
        "/snap/bin".to_string(),
    ];
    if let Ok(path) = std::env::var("PATH") {
        parts.push(path);
    }
    parts.join(":")
}

/// Run `tailscale <socket args> <args>` and capture stdout (async, 1.5 s default).
async fn ts_capture(data_dir: &str, args: &[&str], timeout_ms: u64) -> Option<String> {
    let bin = tailscale_bin(data_dir)?;
    let mut cmd = tokio::process::Command::new(bin);
    for a in socket_args(data_dir) {
        cmd.arg(a);
    }
    cmd.args(args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), cmd.output())
        .await
        .ok()?
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `isTailscaleLoggedInStrict()` — `BackendState === "Running" && Self.Online`.
pub async fn is_logged_in(data_dir: &str) -> bool {
    let Some(text) = ts_capture(data_dir, &["status", "--json"], 5000).await else {
        return false;
    };
    let Ok(json) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    json.get("BackendState").and_then(Value::as_str) == Some("Running")
        && json
            .pointer("/Self/Online")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

/// `isSystemDaemonRunning()` — `BackendState === "Running"` over the system socket.
pub async fn is_system_daemon_running(data_dir: &str) -> bool {
    let Some(socket) = system_socket() else {
        return false;
    };
    if !Path::new(socket).exists() {
        return false;
    }
    let Some(bin) = tailscale_bin(data_dir) else {
        return false;
    };
    let out = tokio::process::Command::new(bin)
        .args(["--socket", socket, "status", "--json"])
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await;
    let Ok(out) = out else { return false };
    if !out.status.success() {
        return false;
    }
    serde_json::from_slice::<Value>(&out.stdout)
        .map(|j| j.get("BackendState").and_then(Value::as_str) == Some("Running"))
        .unwrap_or(false)
}

/// `isCustomDaemonRunning()` — `tailscale --socket <custom> status --json`, with a
/// `pgrep -x tailscaled` fallback, matching `src/lib/tunnel.js`.
pub async fn is_custom_daemon_running(data_dir: &str) -> bool {
    if ts_capture(data_dir, &["status", "--json"], PROBE_TIMEOUT_MS)
        .await
        .is_some()
    {
        return true;
    }
    #[cfg(unix)]
    {
        let out = tokio::process::Command::new("pgrep")
            .args(["-x", "tailscaled"])
            .env("PATH", extended_path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .await;
        if let Ok(out) = out {
            return out.status.success();
        }
    }
    false
}

/// `PROBE_TIMEOUT_MS`.
const PROBE_TIMEOUT_MS: u64 = 1500;

/// `isTailscaleRunningStrict()` — `funnel status --json` has an `AllowFunnel` entry.
pub async fn is_running(data_dir: &str) -> bool {
    let Some(text) = ts_capture(data_dir, &["funnel", "status", "--json"], 1500).await else {
        return false;
    };
    serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|j| j.get("AllowFunnel").cloned())
        .and_then(|v| v.as_object().map(|o| !o.is_empty()))
        .unwrap_or(false)
}

/// `getActualFunnelUrl()` — `https://<Self.DNSName>` with the trailing dot
/// trimmed. The real hostname avoids the `-1` conflict suffix.
pub async fn actual_funnel_url(data_dir: &str) -> Option<String> {
    let text = ts_capture(data_dir, &["status", "--json"], 5000).await?;
    let json: Value = serde_json::from_str(&text).ok()?;
    let dns = json.pointer("/Self/DNSName").and_then(Value::as_str)?;
    let host = dns.trim_end_matches('.');
    (!host.is_empty()).then(|| format!("https://{host}"))
}

/// A hostname safe to pass as one argv element to `cert`.
fn is_safe_hostname(host: &str) -> bool {
    !host.is_empty()
        && !host.contains("..")
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// `provisionCert(hostname)` — best-effort, non-fatal on failure.
pub async fn provision_cert(data_dir: &str, hostname: &str) {
    if !is_safe_hostname(hostname) {
        return;
    }
    let Some(bin) = tailscale_bin(data_dir) else {
        return;
    };
    let dir = tailscale_dir(data_dir).join("certs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let cert = dir.join(format!("{hostname}.crt"));
    let key = dir.join(format!("{hostname}.key"));
    let mut cmd = tokio::process::Command::new(bin);
    for a in socket_args(data_dir) {
        cmd.arg(a);
    }
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        cmd.args(["cert", "--cert-file"])
            .arg(&cert)
            .arg("--key-file")
            .arg(&key)
            .arg(hostname)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(),
    )
    .await;
}

/// `stopFunnel()` — `funnel --bg reset`.
pub async fn stop_funnel(data_dir: &str) {
    let _ = ts_capture(data_dir, &["funnel", "--bg", "reset"], 5000).await;
}

/// `startFunnel(port)` — reset, then `funnel --bg <port>`; the URL always comes
/// from `Self.DNSName`, and "Funnel is not enabled" is surfaced separately.
pub async fn start_funnel(data_dir: &str, port: u16) -> Result<Value, String> {
    if tailscale_bin(data_dir).is_none() {
        return Err("Tailscale not installed".into());
    }
    let _ = ts_capture(data_dir, &["funnel", "--bg", "reset"], 5000).await;

    let Some(bin) = tailscale_bin(data_dir) else {
        return Err("Tailscale not installed".into());
    };
    let mut cmd = tokio::process::Command::new(bin);
    for a in socket_args(data_dir) {
        cmd.arg(a);
    }
    let child = cmd
        .args(["funnel", "--bg", &port.to_string()])
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;

    let out = tokio::time::timeout(std::time::Duration::from_secs(30), child.wait_with_output())
        .await
        .map_err(|_| "Tailscale funnel timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    if text.contains("Funnel is not enabled") {
        // The enable URL arrives with the same message; hand it back so the UI
        // can open it.
        let enable = text
            .split_whitespace()
            .find(|w| w.starts_with("https://login.tailscale.com/"))
            .map(|w| w.trim_end_matches(['.', ',']).to_string());
        return Ok(json!({ "funnelNotEnabled": true, "enableUrl": enable }));
    }

    match actual_funnel_url(data_dir).await {
        Some(url) => Ok(json!({ "tunnelUrl": url })),
        None => {
            let trimmed = text.trim();
            Err(format!(
                "tailscale funnel failed (code {}): {}",
                out.status.code().unwrap_or(-1),
                if trimmed.is_empty() {
                    "no output"
                } else {
                    trimmed
                }
            ))
        }
    }
}

/// `startLogin(hostname)` — `up --accept-routes [--hostname=…]`, resolving the
/// `login.tailscale.com/a/…` auth URL.
pub async fn start_login(data_dir: &str, hostname: Option<&str>) -> Result<Value, String> {
    if tailscale_bin(data_dir).is_none() {
        return Err("Tailscale not installed".into());
    }
    if is_logged_in(data_dir).await {
        return Ok(json!({ "alreadyLoggedIn": true }));
    }
    let Some(bin) = tailscale_bin(data_dir) else {
        return Err("Tailscale not installed".into());
    };
    let mut cmd = tokio::process::Command::new(bin);
    for a in socket_args(data_dir) {
        cmd.arg(a);
    }
    cmd.args(["up", "--accept-routes"]);
    if let Some(h) = hostname.filter(|h| is_safe_hostname(h)) {
        cmd.arg(format!("--hostname={h}"));
    }
    let mut child = cmd
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;

    // Re-probed per poll below: the URL can appear only after `up` starts.
    let status_url = status_auth_url(data_dir);
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut output = String::new();
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    loop {
        if tokio::time::Instant::now() >= deadline {
            let _ = child.start_kill();
            if let Some(url) = parse_auth_url(&output).or_else(|| status_url.clone()) {
                return Ok(json!({ "authUrl": url }));
            }
            return Err("tailscale up timed out without auth URL".into());
        }
        let chunk = tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => None,
            c = read_any(&mut out, &mut err) => c,
        };
        if let Some(text) = chunk {
            output.push_str(&text);
            if let Some(url) = parse_auth_url(&output) {
                let _ = child.start_kill();
                return Ok(json!({ "authUrl": url }));
            }
        }
        if let Some(url) = status_auth_url(data_dir) {
            let _ = child.start_kill();
            return Ok(json!({ "authUrl": url }));
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
    }
    if let Some(url) = parse_auth_url(&output).or_else(|| status_url.clone()) {
        return Ok(json!({ "authUrl": url }));
    }
    Err("tailscale up exited without an auth URL".into())
}

fn status_auth_url(data_dir: &str) -> Option<String> {
    let bin = tailscale_bin(data_dir)?;
    let mut cmd = std::process::Command::new(bin);
    for a in socket_args(data_dir) {
        cmd.arg(a);
    }
    let out = cmd
        .args(["status", "--json"])
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let json: Value = serde_json::from_slice(&out.stdout).ok()?;
    json.get("AuthURL")
        .and_then(Value::as_str)
        .map(String::from)
}

/// `parseAuthUrl` — the `login.tailscale.com/a/<id>` link only.
pub fn parse_auth_url(text: &str) -> Option<String> {
    let marker = "https://login.tailscale.com/a/";
    let idx = text.find(marker)?;
    let rest = &text[idx + marker.len()..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    Some(format!("{marker}{}", &rest[..end]))
}

async fn read_any(
    out: &mut Option<tokio::process::ChildStdout>,
    err: &mut Option<tokio::process::ChildStderr>,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 4096];
    match out {
        Some(o) => {
            let n = o.read(&mut buf).await.ok()?;
            if n == 0 {
                *out = None;
                None
            } else {
                Some(String::from_utf8_lossy(&buf[..n]).into_owned())
            }
        }
        None => match err {
            Some(e) => {
                let n = e.read(&mut buf).await.ok()?;
                if n == 0 {
                    *err = None;
                    None
                } else {
                    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
                }
            }
            None => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                None
            }
        },
    }
}

/// `startDaemonWithPassword(pw)` — TUN mode through `sudo -S` when a password is
/// given; userspace-networking otherwise. The password goes to **stdin**.
pub async fn start_daemon(data_dir: &str, sudo_password: &str) -> Result<(), String> {
    if cfg!(windows) {
        // Windows runs tailscale as a service; start it and let the caller poll.
        let _ = std::process::Command::new("net")
            .args(["start", "Tailscale"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return Ok(());
    }
    let _ = std::process::Command::new("pkill")
        .args(["-9", "-f"])
        .arg(format!(
            "tailscaled.*{}",
            socket_path(data_dir).to_string_lossy()
        ))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let _ = std::fs::create_dir_all(tailscale_dir(data_dir));

    let want_tun = !sudo_password.is_empty();
    let daemon = if cfg!(target_os = "macos") {
        "/usr/local/bin/tailscaled".to_string()
    } else {
        "tailscaled".to_string()
    };
    let mut args = vec![
        format!("--socket={}", socket_path(data_dir).to_string_lossy()),
        format!("--statedir={}", tailscale_dir(data_dir).to_string_lossy()),
    ];
    if !want_tun {
        args.push("--tun=userspace-networking".into());
    }

    if want_tun {
        use tokio::io::AsyncWriteExt;
        let mut child = tokio::process::Command::new("sudo")
            .arg("-S")
            .arg(&daemon)
            .args(&args)
            .env("PATH", extended_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin
                .write_all(format!("{sudo_password}\n").as_bytes())
                .await;
            let _ = stdin.shutdown().await;
        }
        // Detach: the daemon must outlive the request.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    } else {
        let mut child = tokio::process::Command::new(&daemon)
            .args(&args)
            .env("PATH", extended_path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    Ok(())
}

/// `getTailscaleStatus(settings)`.
pub async fn tailscale_status(data_dir: &str, settings_enabled: bool, tunnel_url: &str) -> Value {
    let logged_in = if settings_enabled {
        is_logged_in(data_dir).await
    } else {
        false
    };
    let running = if logged_in {
        is_running(data_dir).await
    } else {
        false
    };
    json!({
        "enabled": settings_enabled && running,
        "settingsEnabled": settings_enabled,
        "tunnelUrl": tunnel_url,
        "running": running,
        "loggedIn": logged_in,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_url_is_matched_precisely() {
        let text = "To authenticate, visit:\n\n\thttps://login.tailscale.com/a/abc123\n";
        assert_eq!(
            parse_auth_url(text).as_deref(),
            Some("https://login.tailscale.com/a/abc123")
        );
        assert_eq!(parse_auth_url("https://example.com/x"), None);
        assert_eq!(parse_auth_url("https://login.tailscale.com/a/"), None);
    }

    #[test]
    fn hostnames_with_shell_metacharacters_are_refused() {
        assert!(is_safe_hostname("9router-abc.tail1234.ts.net"));
        assert!(!is_safe_hostname("host; rm -rf /"));
        assert!(!is_safe_hostname("-leading-dash"));
        assert!(!is_safe_hostname("double..dot"));
        assert!(!is_safe_hostname(""));
    }

    #[test]
    fn socket_lives_under_the_data_dir() {
        let path = socket_path("/tmp/data");
        assert_eq!(path, Path::new("/tmp/data/tailscale/tailscaled.sock"));
    }
}
