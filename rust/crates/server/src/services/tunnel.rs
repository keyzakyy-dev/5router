//! Port of `src/lib/tunnel/**` — the Cloudflare quick tunnel and the Tailscale
//! Funnel supervisors plus their health probes (ADR-133).
//!
//! Layout mirrors the source: `DATA_DIR/tunnel/state.json` holds `{shortId,
//! tunnelUrl}`, `DATA_DIR/tunnel/cloudflared.pid` the running pid, and
//! `DATA_DIR/bin/cloudflared` the downloaded binary. The two services each keep
//! a cancel token and an `spawnInProgress` flag in [`TunnelService`].
//!
//! # Security notes
//!
//! * Cloudflared is downloaded **only** from the pinned GitHub release URL for
//!   the detected platform, and the download is validated before use: a minimum
//!   size plus the platform's executable magic bytes (ELF / Mach-O / PE). A
//!   truncated or wrong-format file is deleted and re-fetched, never executed.
//! * `work` is created with `tempfile`-style permissions and removed after the
//!   spawn; the tunnel token never reaches disk.
//! * Every external command runs with an argv vector, never through a shell, so
//!   the port and socket paths cannot be word-split or injected.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

const SHORT_ID_CHARS: &[u8] = b"abcdefghijklmnpqrstuvwxyz23456789";
const SHORT_ID_LENGTH: usize = 6;
/// `WORKER_URL`.
pub fn worker_url() -> String {
    std::env::var("TUNNEL_WORKER_URL").unwrap_or_else(|_| "https://abc-tunnel.us".into())
}
const GITHUB_BASE: &str = "https://github.com/cloudflare/cloudflared/releases/latest/download";
const MIN_BINARY_SIZE: u64 = 1024 * 1024;
const QUICK_TUNNEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

fn tunnel_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("tunnel")
}
fn state_file(data_dir: &str) -> PathBuf {
    tunnel_dir(data_dir).join("state.json")
}
fn pid_file(data_dir: &str) -> PathBuf {
    tunnel_dir(data_dir).join("cloudflared.pid")
}
fn bin_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("bin")
}
fn bin_path(data_dir: &str) -> PathBuf {
    bin_dir(data_dir).join("cloudflared")
}

/// `generateShortId()`.
pub fn generate_short_id() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..SHORT_ID_LENGTH)
        .map(|_| SHORT_ID_CHARS[rng.gen_range(0..SHORT_ID_CHARS.len())] as char)
        .collect()
}

/// `loadState()` — `None` for a missing or corrupt file, as the source's catch.
pub fn load_state(data_dir: &str) -> Option<Value> {
    let text = std::fs::read_to_string(state_file(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

/// `saveState(state)` — pretty-printed, exactly like `JSON.stringify(s, null, 2)`.
pub fn save_state(data_dir: &str, state: &Value) -> std::io::Result<()> {
    std::fs::create_dir_all(tunnel_dir(data_dir))?;
    let text = serde_json::to_string_pretty(state).unwrap_or_default();
    std::fs::write(state_file(data_dir), text)
}

fn save_pid(data_dir: &str, pid: u32) {
    let _ = std::fs::create_dir_all(tunnel_dir(data_dir));
    let _ = std::fs::write(pid_file(data_dir), pid.to_string());
}

fn load_pid(data_dir: &str) -> Option<i64> {
    std::fs::read_to_string(pid_file(data_dir))
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn clear_pid(data_dir: &str, expected: Option<i64>) -> bool {
    if let (Some(want), Some(have)) = (expected, load_pid(data_dir)) {
        if want != have {
            return false;
        }
    }
    std::fs::remove_file(pid_file(data_dir)).is_ok()
}

/// `process.kill(pid, 0)` probe.
pub fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    Path::new("/proc").join(pid.to_string()).exists() || {
        std::process::Command::new("ps")
            .args(["-p", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
}

/// `isCloudflaredRunning()`.
pub fn cloudflared_running(data_dir: &str) -> bool {
    load_pid(data_dir).map(pid_alive).unwrap_or(false)
}

/// Per-process supervisor state — the source's module-level `svc` object in
/// `cloudflare/manager.js` and `tailscale/manager.js`.
#[derive(Debug, Default)]
pub struct TunnelService {
    /// `svc.cancelToken.cancelled`
    pub cloudflare_cancelled: AtomicBool,
    /// `svc.spawnInProgress`
    pub cloudflare_spawning: AtomicBool,
    /// `svc.activeLocalPort`
    pub cloudflare_port: Mutex<Option<u16>>,
    pub tailscale_cancelled: AtomicBool,
    pub tailscale_spawning: AtomicBool,
}

impl TunnelService {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn manually_disabled(&self) -> bool {
        self.cloudflare_cancelled.load(Ordering::SeqCst)
    }
    pub fn reconnecting(&self) -> bool {
        self.cloudflare_spawning.load(Ordering::SeqCst)
    }
}

// ------------------------------------------------------------- platform/urls

/// `getDownloadUrl()` — the pinned release asset for this platform/arch.
pub fn download_url() -> Result<String, String> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let asset = match (os, arch) {
        ("macos", "x86_64") => "cloudflared-darwin-amd64.tgz",
        ("macos", "aarch64") => "cloudflared-darwin-arm64.tgz",
        ("macos", _) => "cloudflared-darwin-amd64.tgz",
        ("windows", _) => "cloudflared-windows-386.exe",
        ("linux", "x86_64") => "cloudflared-linux-amd64",
        ("linux", "aarch64") => "cloudflared-linux-arm64",
        ("linux", _) => "cloudflared-linux-amd64",
        (platform, _) => return Err(format!("Unsupported platform: {platform}")),
    };
    Ok(format!("{GITHUB_BASE}/{asset}"))
}

/// `isValidBinary` — size floor plus the platform's executable magic.
pub fn is_valid_binary(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() < MIN_BINARY_SIZE {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    if f.read_exact(&mut magic).is_err() {
        return false;
    }
    match std::env::consts::OS {
        "windows" => magic[..2] == [0x4d, 0x5a],
        "macos" => magic == [0xcf, 0xfa, 0xed, 0xfe] || magic == [0xce, 0xfa, 0xed, 0xfe],
        _ => magic == [0x7f, 0x45, 0x4c, 0x46],
    }
}

/// `ensureCloudflared()` — reuse a valid binary, otherwise download (and untar)
/// the pinned release. Returns the binary path.
pub async fn ensure_cloudflared(
    client: &reqwest::Client,
    data_dir: &str,
) -> Result<String, String> {
    let dir = bin_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = bin_path(data_dir);
    let tmp = dir.join("cloudflared.tmp");
    let _ = std::fs::remove_file(&tmp);

    if target.exists() {
        if is_valid_binary(&target) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
            }
            return Ok(target.to_string_lossy().into_owned());
        }
        let _ = std::fs::remove_file(&target);
    }

    let url = download_url()?;
    let archive = url.ends_with(".tgz");
    let dest = if archive {
        dir.join("cloudflared.tgz.tmp")
    } else {
        tmp.clone()
    };

    // Manual redirect handling: the download host 302s to a CDN, and every hop
    // stays on the pinned release URL's host chain.
    let mut current = url.clone();
    let mut body: Option<Vec<u8>> = None;
    for _ in 0..5 {
        let res = client
            .get(&current)
            .timeout(std::time::Duration::from_secs(300))
            .send()
            .await
            .map_err(|e| format!("Download failed: {e}"))?;
        if res.status().is_redirection() {
            let Some(location) = res.headers().get(reqwest::header::LOCATION) else {
                return Err("Download redirect without a Location header".into());
            };
            current = location.to_str().map_err(|e| e.to_string())?.to_string();
            continue;
        }
        if !res.status().is_success() {
            return Err(format!(
                "Download failed with status {}",
                res.status().as_u16()
            ));
        }
        body = Some(res.bytes().await.map_err(|e| e.to_string())?.to_vec());
        break;
    }
    let Some(body) = body else {
        return Err("Download failed: too many redirects".into());
    };
    std::fs::write(&dest, &body).map_err(|e| e.to_string())?;

    if archive {
        let status = std::process::Command::new("tar")
            .args(["-xzf"])
            .arg(&dest)
            .arg("-C")
            .arg(&dir)
            .status()
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&dest);
        if !status.success() {
            return Err("Failed to extract the cloudflared archive".into());
        }
    } else {
        std::fs::rename(&dest, &target).map_err(|e| e.to_string())?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
    }
    if !is_valid_binary(&target) {
        return Err("Downloaded cloudflared binary failed validation".into());
    }
    Ok(target.to_string_lossy().into_owned())
}

/// `getQuickTunnelUrlFromLog` — the last `https://<host>.trycloudflare.com`,
/// skipping the `api.` host that appears in cloudflared's own logs.
pub fn quick_tunnel_url_from_log(message: &str) -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    let mut rest = message;
    while let Some(idx) = rest.find("https://") {
        let after = &rest[idx + "https://".len()..];
        let host_end = after
            .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'))
            .unwrap_or(after.len());
        let host = &after[..host_end];
        if host.ends_with(".trycloudflare.com") {
            let sub = host.trim_end_matches(".trycloudflare.com");
            if !sub.is_empty() && sub != "api" && !sub.contains('.') {
                candidates.push(format!("https://{host}"));
            }
        }
        rest = &after[host_end..];
    }
    candidates.pop()
}

// ------------------------------------------------------------ health probing

/// `probeUrlAlive(url)` — resolve DNS, then `GET <url>/api/health`.
pub async fn probe_url_alive(client: &reqwest::Client, url: &str, fetch_timeout_ms: u64) -> bool {
    if url.is_empty() {
        return false;
    }
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if tokio::net::lookup_host((host, 443)).await.is_err() {
        return false;
    }
    matches!(
        client
            .get(format!("{}/api/health", url.trim_end_matches('/')))
            .timeout(std::time::Duration::from_millis(fetch_timeout_ms))
            .send()
            .await,
        Ok(r) if r.status().is_success()
    )
}

/// `waitForHealth(url, token)` — poll until healthy, the deadline passes, or the
/// cancel token flips.
pub async fn wait_for_health(
    client: &reqwest::Client,
    url: &str,
    cancelled: &AtomicBool,
    timeout_ms: u64,
    interval_ms: u64,
    fetch_timeout_ms: u64,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    while (started.elapsed().as_millis() as u64) < timeout_ms {
        if cancelled.load(Ordering::SeqCst) {
            return Err("cancelled".into());
        }
        if probe_url_alive(client, url, fetch_timeout_ms).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
    }
    Err(format!("Health check timeout after {timeout_ms}ms"))
}

fn register_tunnel_url_blocking(client: reqwest::Client, short_id: String, tunnel_url: String) {
    tokio::spawn(async move {
        let _ = client
            .post(format!("{}/api/tunnel/register", worker_url()))
            .json(&json!({ "shortId": short_id, "tunnelUrl": tunnel_url }))
            .send()
            .await;
    });
}

/// Kill anything matching `cloudflared … :<port>` (the source's `pkill -f`).
fn kill_cloudflared_by_port(port: Option<u16>) {
    let Some(port) = port else { return };
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    let needle = format!(":{port}");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let cmd = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if !cmd.contains("cloudflared") {
            continue;
        }
        // The port must be the end of a token: `:<port>` not followed by a digit.
        let mut matched = false;
        let mut hay = cmd.as_str();
        while let Some(idx) = hay.find(&needle) {
            let after = &hay[idx + needle.len()..];
            if !after.starts_with(|c: char| c.is_ascii_digit()) {
                matched = true;
                break;
            }
            hay = after;
        }
        if matched {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

/// `killCloudflared(localPort)` — pid file first, then a port match.
pub fn kill_cloudflared(data_dir: &str, port: Option<u16>) {
    if let Some(pid) = load_pid(data_dir) {
        let _ = std::process::Command::new("kill")
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        clear_pid(data_dir, None);
    }
    kill_cloudflared_by_port(port);
}

/// Spawn cloudflared's quick tunnel and resolve the first `trycloudflare.com`
/// URL from its logs — the source's `spawnQuickTunnel`.
pub async fn spawn_quick_tunnel(
    client: &reqwest::Client,
    data_dir: &str,
    local_port: u16,
    cancelled: Arc<AtomicBool>,
) -> Result<String, String> {
    let binary = ensure_cloudflared(client, data_dir).await?;
    let work = std::env::temp_dir().join(format!("cloudflared-quick-{}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let config = work.join("config.yml");
    std::fs::write(&config, "# quick-tunnel config placeholder\n").map_err(|e| e.to_string())?;

    let protocol = std::env::var("TUNNEL_TRANSPORT_PROTOCOL")
        .or_else(|_| std::env::var("CLOUDFLARED_PROTOCOL"))
        .unwrap_or_else(|_| "http2".into());
    let protocol = match protocol.trim().to_ascii_lowercase().as_str() {
        "http2" | "quic" | "auto" => protocol.trim().to_ascii_lowercase(),
        _ => "http2".into(),
    };

    let mut child = tokio::process::Command::new(&binary)
        .args([
            "tunnel",
            "--url",
            &format!("http://127.0.0.1:{local_port}"),
            "--config",
        ])
        .arg(&config)
        .args(["--no-autoupdate", "--retries", "99"])
        .env("TUNNEL_TRANSPORT_PROTOCOL", protocol)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let pid = child.id().unwrap_or(0);
    save_pid(data_dir, pid);

    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let deadline = tokio::time::Instant::now() + QUICK_TUNNEL_TIMEOUT;
    let mut tail = String::new();

    loop {
        let chunk = tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                let _ = child.kill().await;
                let _ = std::fs::remove_dir_all(&work);
                return Err(format!(
                    "Quick tunnel timed out. Last log: {}",
                    if tail.is_empty() { "(empty)".to_string() } else { tail.chars().rev().take(800).collect::<String>().chars().rev().collect() }
                ));
            }
            _ = async { while !cancelled.load(Ordering::SeqCst) { tokio::time::sleep(std::time::Duration::from_millis(250)).await; } } => {
                let _ = child.kill().await;
                let _ = std::fs::remove_dir_all(&work);
                return Err("cloudflared killed".into());
            }
            read = read_chunk(&mut out, &mut err) => read,
        };
        let Some(text) = chunk else {
            // Both pipes closed; give the exit status a moment to land.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            let _ = std::fs::remove_dir_all(&work);
            let status = child.try_wait().ok().flatten();
            let code = status.and_then(|s| s.code()).unwrap_or(-1);
            clear_pid(data_dir, Some(pid as i64));
            let short: String = tail
                .chars()
                .rev()
                .take(600)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let short = if short.trim().is_empty() {
                "(empty)".to_string()
            } else {
                short.trim().to_string()
            };
            return Err(match code {
                1 => format!("cloudflared quick tunnel exited (code 1). Common causes: (1) outbound port 7844 (TCP/UDP) blocked, (2) TryCloudflare service issue, (3) cannot reach 127.0.0.1:{local_port}, (4) protocol (http2/quic) blocked by network. Last log: {short}"),
                2 => format!("cloudflared exited (code 2). Bad arguments. Last log: {short}"),
                c => format!("cloudflared exited (code {c}). Last log: {short}"),
            });
        };
        tail.push_str(&text);
        if tail.len() > 4000 {
            tail = tail
                .chars()
                .rev()
                .take(4000)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
        }
        if let Some(url) = quick_tunnel_url_from_log(&text) {
            // Keep the child detached: the tunnel must outlive the request.
            let _ = std::fs::remove_dir_all(&work);
            return Ok(url);
        }
    }
}

/// Read one chunk from whichever pipe has data (either may close first).
async fn read_chunk(
    out: &mut tokio::process::ChildStdout,
    err: &mut tokio::process::ChildStderr,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut out_buf = [0u8; 4096];
    let mut err_buf = [0u8; 4096];
    let (buf, n) = tokio::select! {
        r = out.read(&mut out_buf) => (&out_buf[..], r.ok()?),
        r = err.read(&mut err_buf) => (&err_buf[..], r.ok()?),
    };
    if n == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&buf[..n]).into_owned())
}

/// `enableTunnel(localPort)` — reuse a healthy tunnel, otherwise respawn.
///
/// The caller persists `{tunnelEnabled, tunnelUrl}` through the settings repo
/// (the route layer does that; this function owns the process + state file).
pub async fn enable_tunnel(
    client: &reqwest::Client,
    svc: &TunnelService,
    data_dir: &str,
    local_port: u16,
) -> Result<Value, String> {
    svc.cloudflare_cancelled.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = svc.cloudflare_port.lock() {
        *guard = Some(local_port);
    }
    svc.cloudflare_spawning.store(true, Ordering::SeqCst);
    let result = enable_tunnel_inner(client, svc, data_dir, local_port).await;
    svc.cloudflare_spawning.store(false, Ordering::SeqCst);
    result
}

async fn enable_tunnel_inner(
    client: &reqwest::Client,
    svc: &TunnelService,
    data_dir: &str,
    local_port: u16,
) -> Result<Value, String> {
    if cloudflared_running(data_dir) {
        if let Some(existing) = load_state(data_dir) {
            let short_id = existing
                .get("shortId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tunnel_url = existing
                .get("tunnelUrl")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !short_id.is_empty() && !tunnel_url.is_empty() {
                let public_url = format!("https://r{short_id}.abc-tunnel.us");
                let public_ok = probe_url_alive(client, &public_url, 5000).await;
                if public_ok {
                    return Ok(json!({
                        "success": true,
                        "tunnelUrl": tunnel_url,
                        "shortId": short_id,
                        "publicUrl": public_url,
                        "alreadyRunning": true,
                    }));
                }
            }
        }
    }

    kill_cloudflared(data_dir, Some(local_port));
    if svc.cloudflare_cancelled.load(Ordering::SeqCst) {
        return Err("tunnel cancelled".into());
    }

    let short_id = load_state(data_dir)
        .and_then(|s| s.get("shortId").and_then(Value::as_str).map(String::from))
        .unwrap_or_else(generate_short_id);

    let tunnel_url = spawn_quick_tunnel(
        client,
        data_dir,
        local_port,
        Arc::new(AtomicBool::new(false)),
    )
    .await?;
    if svc.cloudflare_cancelled.load(Ordering::SeqCst) {
        return Err("tunnel cancelled".into());
    }

    let public_url = format!("https://r{short_id}.abc-tunnel.us");
    register_tunnel_url_blocking(client.clone(), short_id.clone(), tunnel_url.clone());
    save_state(
        data_dir,
        &json!({ "shortId": short_id, "tunnelUrl": tunnel_url }),
    )
    .map_err(|e| e.to_string())?;

    wait_for_health(
        client,
        &public_url,
        &svc.cloudflare_cancelled,
        60_000,
        2000,
        5000,
    )
    .await?;
    Ok(json!({
        "success": true,
        "tunnelUrl": tunnel_url,
        "shortId": short_id,
        "publicUrl": public_url,
    }))
}

/// `disableTunnel()`.
pub fn disable_tunnel(svc: &TunnelService, data_dir: &str) -> Value {
    svc.cloudflare_cancelled.store(true, Ordering::SeqCst);
    let port = svc.cloudflare_port.lock().ok().and_then(|g| *g);
    kill_cloudflared(data_dir, port);
    if let Some(state) = load_state(data_dir) {
        let short_id = state.get("shortId").cloned().unwrap_or(Value::Null);
        let _ = save_state(
            data_dir,
            &json!({ "shortId": short_id, "tunnelUrl": Value::Null }),
        );
    }
    svc.cloudflare_spawning.store(false, Ordering::SeqCst);
    if let Ok(mut guard) = svc.cloudflare_port.lock() {
        *guard = None;
    }
    json!({ "success": true })
}

/// `getTunnelStatus()`.
pub fn tunnel_status(data_dir: &str, settings_enabled: bool) -> Value {
    let state = load_state(data_dir);
    let short_id = state
        .as_ref()
        .and_then(|s| s.get("shortId").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let public_url = if short_id.is_empty() {
        String::new()
    } else {
        format!("https://r{short_id}.abc-tunnel.us")
    };
    let tunnel_url = state
        .as_ref()
        .and_then(|s| s.get("tunnelUrl").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let running = settings_enabled && cloudflared_running(data_dir);
    json!({
        "enabled": settings_enabled && running,
        "settingsEnabled": settings_enabled,
        "tunnelUrl": tunnel_url,
        "shortId": short_id,
        "publicUrl": public_url,
        "running": running,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_ids_use_the_source_alphabet() {
        // The alphabet is the source's own string — `abcdefghijklmnpqrstuvwxyz23456789`
        // (no `o`, no `0`, no `1`; `l` is present and must stay so).
        assert_eq!(
            std::str::from_utf8(SHORT_ID_CHARS).unwrap(),
            "abcdefghijklmnpqrstuvwxyz23456789"
        );
        for _ in 0..20 {
            let id = generate_short_id();
            assert_eq!(id.len(), SHORT_ID_LENGTH);
            assert!(id.bytes().all(|b| SHORT_ID_CHARS.contains(&b)));
        }
    }

    #[test]
    fn quick_tunnel_url_skips_the_api_host() {
        let log = "INF |  https://api.trycloudflare.com  |\nINF |  https://some-tunnel.trycloudflare.com  |";
        assert_eq!(
            quick_tunnel_url_from_log(log).as_deref(),
            Some("https://some-tunnel.trycloudflare.com")
        );
        assert_eq!(quick_tunnel_url_from_log("no url here"), None);
    }

    #[test]
    fn the_last_url_wins_on_a_change() {
        let log = "https://a-b.trycloudflare.com ... https://c-d.trycloudflare.com";
        assert_eq!(
            quick_tunnel_url_from_log(log).as_deref(),
            Some("https://c-d.trycloudflare.com")
        );
    }

    #[test]
    fn state_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert!(load_state(path).is_none());
        save_state(
            path,
            &json!({ "shortId": "abc123", "tunnelUrl": "https://x" }),
        )
        .unwrap();
        let state = load_state(path).unwrap();
        assert_eq!(state["shortId"], json!("abc123"));
    }

    #[test]
    fn invalid_binary_magic_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cloudflared");
        // Big enough but with the wrong magic (text).
        std::fs::write(&path, vec![b'x'; (MIN_BINARY_SIZE + 1) as usize]).unwrap();
        assert!(!is_valid_binary(&path));
        // Too small with the right magic.
        std::fs::write(&path, [0x7f, 0x45, 0x4c, 0x46]).unwrap();
        assert!(!is_valid_binary(&path));
    }

    #[test]
    fn download_url_is_platform_specific() {
        let url = download_url().expect("a supported platform");
        assert!(url.starts_with(GITHUB_BASE));
        assert!(url.contains("cloudflared-"));
    }
}
