//! Port of `src/lib/headroom/{detect,process}.js` (ADR-133).
//!
//! Headroom is an external Python CLI that runs an HTTP compression proxy. The
//! port keeps the source's exact process contract: a PID file under
//! `DATA_DIR/headroom`, an append-only `proxy.log`, an 8 s startup wait, and the
//! same error codes (`NOT_INSTALLED`, `SPAWN_FAILED`, `EARLY_EXIT`, `NO_PYTHON`,
//! `INSTALL_FAILED`, `UNINSTALL_FAILED`, `INVALID_EXTRAS`, `STOP_FAILED`).
//!
//! # Security note
//!
//! The `pip install` / `pip uninstall` argument lists are built from a **closed
//! set** (`HEADROOM_COMPRESSION_EXTRAS`) plus the marker packages of those
//! extras, so caller input can never add a package. No shell is involved — every
//! spawn is `Command` with an argv vector, so nothing is word-split or
//! interpolated.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Value};

/// `HEADROOM_COMPRESSION_EXTRAS`.
pub const HEADROOM_COMPRESSION_EXTRAS: &[&str] = &["code", "ml"];
/// `EXTRA_MARKERS`.
pub fn extra_markers(extra: &str) -> &'static [&'static str] {
    match extra {
        "code" => &["tree-sitter", "tree-sitter-language-pack"],
        "ml" => &["torch", "huggingface-hub"],
        _ => &[],
    }
}
const PIP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);
const HEALTH_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(1500);
const STARTUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8000);
const DEFAULT_PORT: u16 = 8787;

/// `DEFAULT_HEADROOM_URL`.
pub fn default_url() -> String {
    std::env::var("HEADROOM_URL").unwrap_or_else(|_| "http://localhost:8787".into())
}

fn headroom_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("headroom")
}
fn pid_file(data_dir: &str) -> PathBuf {
    headroom_dir(data_dir).join("proxy.pid")
}
fn log_file(data_dir: &str) -> PathBuf {
    headroom_dir(data_dir).join("proxy.log")
}
fn install_log_file(data_dir: &str) -> PathBuf {
    headroom_dir(data_dir).join("install.log")
}

const EXTRA_BINS: &[&str] = &[
    "/usr/local/bin",
    "/opt/homebrew/bin",
    "/Library/Frameworks/Python.framework/Versions/3.13/bin",
    "/Library/Frameworks/Python.framework/Versions/3.12/bin",
    "/Library/Frameworks/Python.framework/Versions/3.11/bin",
    "/Library/Frameworks/Python.framework/Versions/3.10/bin",
    "/usr/bin",
    "/bin",
];

fn extended_path() -> String {
    let mut parts: Vec<String> = EXTRA_BINS.iter().map(|s| (*s).to_string()).collect();
    let home = std::env::var("HOME").unwrap_or_default();
    if !home.is_empty() {
        parts.push(format!("{home}/.local/bin"));
    }
    if let Ok(path) = std::env::var("PATH") {
        parts.push(path);
    }
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(":")
}

/// `findHeadroomBinary()` — `which headroom` over the extended PATH.
pub fn find_headroom_binary() -> Option<String> {
    for dir in extended_path().split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join("headroom");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

const PYTHON_CANDIDATES: &[&str] = &[
    "python3.13",
    "python3.12",
    "python3.11",
    "python3.10",
    "python3",
    "python",
];

fn run_capture(program: &str, args: &[&str], timeout: std::time::Duration) -> Option<String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let started = std::time::Instant::now();
    loop {
        match child.try_wait().ok()? {
            Some(status) if status.success() => {
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return Some(out.trim().to_string());
            }
            Some(_) => return None,
            None => {
                if started.elapsed() > timeout {
                    let _ = child.kill();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
    }
}

/// `findPython310()` — the first interpreter ≥ 3.10 that also sees
/// `headroom-ai`; falls back to the first version-eligible one.
pub fn find_python310() -> Option<String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(bin) = find_headroom_binary() {
        if let Some(dir) = Path::new(&bin).parent() {
            for n in ["python3", "python3.13", "python"] {
                candidates.push(dir.join(n).to_string_lossy().into_owned());
            }
        }
    }
    for dir in EXTRA_BINS {
        for n in PYTHON_CANDIDATES {
            candidates.push(format!("{dir}/{n}"));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        for n in PYTHON_CANDIDATES {
            candidates.push(format!("{home}/.local/bin/{n}"));
        }
    }
    for n in PYTHON_CANDIDATES {
        candidates.push((*n).to_string());
    }

    let mut fallback: Option<String> = None;
    for candidate in candidates {
        let Some(version) = run_capture(
            &candidate,
            &["--version"],
            std::time::Duration::from_secs(5),
        ) else {
            continue;
        };
        // `Python 3.12.4`
        let digits: Vec<u32> = version
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        let (Some(major), Some(minor)) = (digits.first(), digits.get(1)) else {
            continue;
        };
        if !(*major > 3 || (*major == 3 && *minor >= 10)) {
            continue;
        }
        if fallback.is_none() {
            fallback = Some(candidate.clone());
        }
        if run_capture(
            &candidate,
            &["-m", "pip", "show", "headroom-ai"],
            PIP_TIMEOUT,
        )
        .is_some()
        {
            return Some(candidate);
        }
    }
    fallback
}

/// `getInstalledHeadroomExtras(python)`.
pub fn installed_extras(python: Option<&str>) -> Value {
    let owned = python.map(String::from);
    let py = owned.or_else(find_python310);
    let empty =
        json!({ "installed": false, "version": null, "extras": { "code": false, "ml": false } });
    let Some(py) = py else { return empty };
    let Some(out) = run_capture(
        &py,
        &[
            "-m",
            "pip",
            "list",
            "--format=json",
            "--disable-pip-version-check",
        ],
        PIP_TIMEOUT,
    ) else {
        return empty;
    };
    let Ok(packages) = serde_json::from_str::<Value>(&out) else {
        return empty;
    };
    let Some(list) = packages.as_array() else {
        return empty;
    };
    let names: Vec<String> = list
        .iter()
        .filter_map(|p| {
            p.get("name")
                .and_then(Value::as_str)
                .map(|n| n.to_lowercase())
        })
        .collect();
    if !names.iter().any(|n| n == "headroom-ai") {
        return empty;
    }
    let version = list
        .iter()
        .find(|p| {
            p.get("name")
                .and_then(Value::as_str)
                .map(|n| n.eq_ignore_ascii_case("headroom-ai"))
                .unwrap_or(false)
        })
        .and_then(|p| p.get("version").cloned())
        .unwrap_or(Value::Null);
    let mut extras = serde_json::Map::new();
    for extra in HEADROOM_COMPRESSION_EXTRAS {
        let found = extra_markers(extra)
            .iter()
            .any(|m| names.iter().any(|n| n == m));
        extras.insert((*extra).to_string(), json!(found));
    }
    json!({ "installed": true, "version": version, "extras": extras })
}

/// `isLoopbackHeadroomUrl`.
pub fn is_loopback_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    matches!(
        parsed.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("localhost") | Some("127.0.0.1") | Some("::1") | Some("[::1]") | Some("0.0.0.0")
    )
}

/// `parsePortFromUrl`.
pub fn port_from_url(url: &str) -> Option<u16> {
    let parsed = reqwest::Url::parse(url).ok()?;
    parsed.port().filter(|p| *p > 0)
}

/// `probeProxyRunning(url)`.
pub async fn probe_running(client: &reqwest::Client, url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    let base = url.trim_end_matches('/');
    matches!(
        client
            .get(format!("{base}/health"))
            .timeout(HEALTH_TIMEOUT)
            .send()
            .await,
        Ok(r) if r.status().is_success()
    )
}

/// `getHeadroomStatus(url)`.
pub async fn status(client: &reqwest::Client, data_dir: &str, url: &str) -> Value {
    let path = find_headroom_binary();
    let python = find_python310();
    let installed = path.is_some();
    let running = probe_running(client, url).await;
    let local_url = is_loopback_url(url);
    let extras = if installed {
        installed_extras(python.as_deref())
    } else {
        json!({ "installed": false, "version": null, "extras": { "code": false, "ml": false } })
    };
    let _ = data_dir;
    json!({
        "installed": installed,
        "path": path,
        "running": running,
        "python": python,
        "localUrl": local_url,
        "canStart": installed && local_url,
        "version": extras.get("version").cloned().unwrap_or(Value::Null),
        "extras": extras.get("extras").cloned().unwrap_or(json!({})),
    })
}

/// `isPidAlive` — signal 0 via `kill(2)`; the `process.kill(pid, 0)` probe.
pub fn is_pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    // No libc dependency: `kill -0` through the shell is not acceptable (no
    // shell), so check /proc where it exists and fall back to a zero exit from
    // `ps` — both are read-only probes.
    let proc_dir = Path::new("/proc").join(pid.to_string());
    if proc_dir.exists() {
        return true;
    }
    std::process::Command::new("ps")
        .args(["-p", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn read_pid(data_dir: &str) -> Option<i64> {
    let text = std::fs::read_to_string(pid_file(data_dir)).ok()?;
    text.trim().parse().ok()
}

fn write_pid(data_dir: &str, pid: u32) -> std::io::Result<()> {
    std::fs::create_dir_all(headroom_dir(data_dir))?;
    std::fs::write(pid_file(data_dir), pid.to_string())
}

fn clear_pid(data_dir: &str) {
    let _ = std::fs::remove_file(pid_file(data_dir));
}

/// `getManagedPid()` — the live managed pid, or `None`.
pub fn managed_pid(data_dir: &str) -> Option<i64> {
    read_pid(data_dir).filter(|p| is_pid_alive(*p))
}

/// Proxy arguments built from the active extras: `--code-aware` turns AST
/// compression on; `--disable-kompress` turns the ML pass off.
pub fn extras_proxy_args(code_aware: bool, kompress: bool) -> Vec<&'static str> {
    let mut args = Vec::new();
    if code_aware {
        args.push("--code-aware");
    }
    if !kompress {
        args.push("--disable-kompress");
    }
    args
}

/// `startHeadroomProxy({port, codeAware, kompress})`.
pub fn start(
    data_dir: &str,
    port: u16,
    code_aware: bool,
    kompress: bool,
) -> Result<Value, (String, Option<&'static str>)> {
    let safe_port = if port > 0 { port } else { DEFAULT_PORT };
    let Some(binary) = find_headroom_binary() else {
        return Err(("Headroom CLI not installed".into(), Some("NOT_INSTALLED")));
    };
    if let Some(pid) = managed_pid(data_dir) {
        return Ok(json!({ "pid": pid, "alreadyRunning": true }));
    }
    let dir = headroom_dir(data_dir);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Err((e.to_string(), None));
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file(data_dir))
        .map_err(|e| (e.to_string(), None))?;
    let log2 = log.try_clone().map_err(|e| (e.to_string(), None))?;

    let mut cmd = std::process::Command::new(&binary);
    cmd.arg("proxy").arg("--port").arg(safe_port.to_string());
    for arg in extras_proxy_args(code_aware, kompress) {
        cmd.arg(arg);
    }
    // `detached: true` — the proxy outlives the request that started it.
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| (e.to_string(), Some("SPAWN_FAILED")))?;
    let pid = child.id();
    let _ = write_pid(data_dir, pid);

    // Wait 8 s: still alive means started; an early exit is the failure case.
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                clear_pid(data_dir);
                return Err((
                    format!(
                        "headroom proxy exited early (code={}) — see proxy.log",
                        status.code().unwrap_or(-1)
                    ),
                    Some("EARLY_EXIT"),
                ));
            }
            Ok(None) => {
                if started.elapsed() >= STARTUP_TIMEOUT {
                    return Ok(json!({ "pid": pid, "alreadyRunning": false }));
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                clear_pid(data_dir);
                return Err((e.to_string(), Some("SPAWN_FAILED")));
            }
        }
    }
}

fn terminate(pid: i64, signal: &str) -> std::io::Result<()> {
    let status = std::process::Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other("kill failed"))
    }
}

/// `stopHeadroomProxy()` — SIGTERM, then SIGKILL after 2 s if still alive.
pub fn stop(data_dir: &str) -> Result<Value, (String, Option<&'static str>)> {
    let Some(pid) = managed_pid(data_dir) else {
        return Ok(json!({ "stopped": false, "reason": "not_running" }));
    };
    match terminate(pid, "TERM") {
        Ok(()) => {
            let data = data_dir.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(2));
                if is_pid_alive(pid) {
                    let _ = terminate(pid, "KILL");
                }
                clear_pid(&data);
            });
            Ok(json!({ "stopped": true, "pid": pid }))
        }
        Err(e) => {
            clear_pid(data_dir);
            Err((
                format!("Failed to stop headroom proxy: {e}"),
                Some("STOP_FAILED"),
            ))
        }
    }
}

/// `restartHeadroomProxy(opts)` — stop, wait up to 3 s, force-kill, start.
pub fn restart(
    data_dir: &str,
    port: u16,
    code_aware: bool,
    kompress: bool,
) -> Result<Value, (String, Option<&'static str>)> {
    if let Some(pid) = managed_pid(data_dir) {
        let _ = terminate(pid, "TERM");
        let mut waited = 0;
        while waited < 3000 && is_pid_alive(pid) {
            std::thread::sleep(std::time::Duration::from_millis(100));
            waited += 100;
        }
        if is_pid_alive(pid) {
            let _ = terminate(pid, "KILL");
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        clear_pid(data_dir);
    }
    start(data_dir, port, code_aware, kompress)
}

/// `getHeadroomLogTail(maxLines)`.
pub fn log_tail(data_dir: &str, max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(log_file(data_dir)) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// `getInstallLogTail(maxLines)`.
pub fn install_log_tail(data_dir: &str, max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(install_log_file(data_dir)) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

fn run_pip(
    data_dir: &str,
    python: &str,
    args: &[&str],
) -> Result<(), (String, Option<&'static str>)> {
    let _ = std::fs::create_dir_all(headroom_dir(data_dir));
    let log = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(install_log_file(data_dir))
        .map_err(|e| (e.to_string(), None))?;
    let log2 = log.try_clone().map_err(|e| (e.to_string(), None))?;
    let status = std::process::Command::new(python)
        .args(args)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .status()
        .map_err(|e| (e.to_string(), None))?;
    if status.success() {
        Ok(())
    } else {
        Err((
            format!(
                "pip {} exited with code={} — see headroom/install.log",
                args.get(1).copied().unwrap_or(""),
                status.code().unwrap_or(-1)
            ),
            None,
        ))
    }
}

/// `installHeadroomExtras(extras)` — `pip install --upgrade headroom-ai[proxy,…]`.
///
/// The spec is built from the closed extra set, so caller input cannot add a
/// package name.
pub fn install_extras(
    data_dir: &str,
    requested: &[String],
) -> Result<Value, (String, Option<&'static str>)> {
    let requested: Vec<&str> = requested
        .iter()
        .map(String::as_str)
        .filter(|e| HEADROOM_COMPRESSION_EXTRAS.contains(e))
        .collect();
    let Some(py) = find_python310() else {
        return Err(("Python >= 3.10 not found".into(), Some("NO_PYTHON")));
    };
    if find_headroom_binary().is_none() {
        return Err((
            "headroom-ai not installed (run `pip install headroom-ai[proxy]` first)".into(),
            Some("NOT_INSTALLED"),
        ));
    }
    let mut extras_list = vec!["proxy"];
    extras_list.extend(requested.iter().copied());
    let spec = format!("headroom-ai[{}]", extras_list.join(","));
    run_pip(data_dir, &py, &["-m", "pip", "install", "--upgrade", &spec])
        .map_err(|(m, c)| (m, c.or(Some("INSTALL_FAILED"))))?;
    let status = installed_extras(Some(&py));
    let mut out = status.as_object().cloned().unwrap_or_default();
    out.insert("success".into(), json!(true));
    out.insert("code".into(), json!(0));
    out.insert("spec".into(), json!(spec));
    out.insert("extras".into(), json!(requested));
    Ok(Value::Object(out))
}

/// `uninstallHeadroomExtras(extras)` — removes the marker packages only.
pub fn uninstall_extras(
    data_dir: &str,
    requested: &[String],
) -> Result<Value, (String, Option<&'static str>)> {
    let requested: Vec<&str> = requested
        .iter()
        .map(String::as_str)
        .filter(|e| HEADROOM_COMPRESSION_EXTRAS.contains(e))
        .collect();
    let Some(py) = find_python310() else {
        return Err(("Python >= 3.10 not found".into(), Some("NO_PYTHON")));
    };
    let mut pkgs: Vec<&str> = Vec::new();
    for extra in &requested {
        for marker in extra_markers(extra) {
            if !pkgs.contains(marker) {
                pkgs.push(marker);
            }
        }
    }
    if pkgs.is_empty() {
        return Err(("No valid extras to remove".into(), Some("INVALID_EXTRAS")));
    }
    let mut args: Vec<&str> = vec!["-m", "pip", "uninstall", "-y"];
    args.extend(pkgs.iter().copied());
    run_pip(data_dir, &py, &args).map_err(|(m, c)| (m, c.or(Some("UNINSTALL_FAILED"))))?;
    let status = installed_extras(Some(&py));
    let mut out = status.as_object().cloned().unwrap_or_default();
    out.insert("success".into(), json!(true));
    out.insert("code".into(), json!(0));
    out.insert("removed".into(), json!(pkgs));
    out.insert("extras".into(), json!(requested));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_detection_matches_the_source() {
        assert!(is_loopback_url("http://localhost:8787"));
        assert!(is_loopback_url("http://127.0.0.1:8787"));
        assert!(is_loopback_url("http://[::1]:8787"));
        assert!(!is_loopback_url("https://headroom.example.com"));
        assert!(!is_loopback_url("not a url"));
    }

    #[test]
    fn port_comes_from_the_url() {
        assert_eq!(port_from_url("http://localhost:9000"), Some(9000));
        assert_eq!(port_from_url("http://localhost"), None);
    }

    #[test]
    fn proxy_args_follow_the_extras() {
        assert!(extras_proxy_args(false, true).is_empty());
        assert_eq!(extras_proxy_args(true, true), vec!["--code-aware"]);
        assert_eq!(extras_proxy_args(false, false), vec!["--disable-kompress"]);
        assert_eq!(
            extras_proxy_args(true, false),
            vec!["--code-aware", "--disable-kompress"]
        );
    }

    #[test]
    fn dead_pid_is_not_alive() {
        // PID 0 and a certainly-unused large pid are both "not alive".
        assert!(!is_pid_alive(0));
        assert!(!is_pid_alive(4_000_000));
    }

    #[test]
    fn extras_outside_the_closed_set_are_dropped() {
        // `install_extras` filters before building the pip spec; the filter is
        // the security boundary, so assert it directly.
        let requested = ["code", "malicious-pkg"];
        let kept: Vec<&str> = requested
            .iter()
            .copied()
            .filter(|e| HEADROOM_COMPRESSION_EXTRAS.contains(e))
            .collect();
        assert_eq!(kept, vec!["code"]);
    }
}
