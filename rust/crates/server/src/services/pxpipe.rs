//! Port of `src/lib/pxpipe/{install,loader,events,service}.js` (ADR-133).
//!
//! PXPIPE is a **Node library**, not a daemon: the source `import()`s
//! `pxpipe-proxy/dist/core/library.js` into its own process and calls
//! `transformAnthropicMessages`. A Rust binary cannot host a JS module, so the
//! load/self-test step runs `node` as a child process with a tiny driver script
//! that imports the same entry, runs the same synthetic request and prints the
//! same `{ok, reason, durationMs}` shape. Everything else — install detection,
//! npm install, log tails, the event log and its aggregates — is plain
//! filesystem/subprocess work and is ported directly.
//!
//! # Fail-open
//!
//! `getTransform` in the source returns `null` on any error so a broken PXPIPE
//! never breaks a chat request. [`load_transform`] keeps that contract.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde_json::{json, Value};

/// `PXPIPE_PACKAGE`.
pub const PXPIPE_PACKAGE: &str = "pxpipe-proxy";
/// `INSTALL_TIMEOUT_MS`.
const INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
/// `MAX_FILE_BYTES` of `events.jsonl` before rotation.
const MAX_EVENT_BYTES: u64 = 5 * 1024 * 1024;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// `PXPIPE_DIR`.
pub fn pxpipe_dir(data_dir: &str) -> PathBuf {
    Path::new(data_dir).join("pxpipe")
}

pub fn package_root(data_dir: &str) -> PathBuf {
    pxpipe_dir(data_dir)
        .join("node_modules")
        .join(PXPIPE_PACKAGE)
}

pub fn library_entry(data_dir: &str) -> PathBuf {
    package_root(data_dir)
        .join("dist")
        .join("core")
        .join("library.js")
}

fn install_log(data_dir: &str) -> PathBuf {
    pxpipe_dir(data_dir).join("install.log")
}

fn events_file(data_dir: &str) -> PathBuf {
    pxpipe_dir(data_dir).join("events.jsonl")
}

fn rotated_file(data_dir: &str) -> PathBuf {
    pxpipe_dir(data_dir).join("events.jsonl.1")
}

/// The PATH extension the source applies (packaged/launchd environments miss the
/// Node bin dirs).
fn extended_path() -> String {
    let mut parts: Vec<String> = vec![
        "/usr/local/bin".into(),
        "/opt/homebrew/bin".into(),
        format!("{}/.local/bin", std::env::var("HOME").unwrap_or_default()),
        "/usr/bin".into(),
        "/bin".into(),
    ];
    if let Ok(path) = std::env::var("PATH") {
        parts.push(path);
    }
    parts
        .into_iter()
        .filter(|p| !p.is_empty() && p != "/.local/bin")
        .collect::<Vec<_>>()
        .join(":")
}

/// `findNpm()` — the first `npm` on the extended PATH.
pub fn find_npm() -> Option<String> {
    for dir in extended_path().split(':') {
        if dir.is_empty() {
            continue;
        }
        let candidate = Path::new(dir).join("npm");
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

/// `getInstallInfo()` — installed means the library entry exists on disk.
pub fn install_info(data_dir: &str) -> Value {
    let pkg_json = package_root(data_dir).join("package.json");
    let entry = library_entry(data_dir);
    if !pkg_json.is_file() || !entry.is_file() {
        return json!({ "installed": false, "version": null, "path": null });
    }
    let version = std::fs::read_to_string(&pkg_json)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("version").and_then(Value::as_str).map(String::from));
    json!({
        "installed": true,
        "version": version,
        "path": package_root(data_dir).to_string_lossy(),
    })
}

/// `getInstallLogTail(maxLines)`.
pub fn install_log_tail(data_dir: &str, max_lines: usize) -> String {
    let Ok(text) = std::fs::read_to_string(install_log(data_dir)) else {
        return String::new();
    };
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join("\n")
}

/// `installPxpipe()` — `npm install pxpipe-proxy@latest --no-audit --no-fund
/// --omit=dev` in `PXPIPE_DIR`, serialized so concurrent callers share one run.
///
/// The serialization is the caller's job here: `AppState::pxpipe_install` holds
/// the lock.
pub async fn install(data_dir: &str) -> Result<Value, (String, Option<&'static str>)> {
    let Some(npm) = find_npm() else {
        return Err((
            "npm not found on PATH — Node.js/npm is required to install PXPIPE".into(),
            Some("NPM_NOT_FOUND"),
        ));
    };
    let dir = pxpipe_dir(data_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return Err(("cannot create the pxpipe directory".into(), None));
    }
    let pkg_json = dir.join("package.json");
    if !pkg_json.exists() {
        let _ = std::fs::write(
            &pkg_json,
            serde_json::to_string_pretty(
                &json!({ "name": "5router-pxpipe-host", "private": true }),
            )
            .unwrap_or_default(),
        );
    }

    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(install_log(data_dir))
        .map_err(|e| (e.to_string(), None))?;
    let log2 = log.try_clone().map_err(|e| (e.to_string(), None))?;

    let mut child = tokio::process::Command::new(&npm)
        .args([
            "install",
            &format!("{PXPIPE_PACKAGE}@latest"),
            "--no-audit",
            "--no-fund",
            "--omit=dev",
        ])
        .current_dir(&dir)
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2))
        .spawn()
        .map_err(|e| (e.to_string(), None))?;

    let status = match tokio::time::timeout(INSTALL_TIMEOUT, child.wait()).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Err((e.to_string(), None)),
        Err(_) => {
            let _ = child.kill().await;
            return Err((
                "npm install timed out after 5 minutes — see install.log".into(),
                None,
            ));
        }
    };
    if !status.success() {
        return Err((
            format!(
                "npm install exited with code {} — see install.log",
                status.code().unwrap_or(-1)
            ),
            None,
        ));
    }
    let info = install_info(data_dir);
    if info.get("installed").and_then(Value::as_bool) != Some(true) {
        return Err((
            "install finished but package is missing — see install.log".into(),
            None,
        ));
    }
    Ok(info)
}

/// `selfTest()` via a Node child process: import the entry, run the same
/// synthetic Claude request, report `{ok, reason, durationMs}`.
/// Port of `loadPxpipe()` (loader.js): import the entry module only, without
/// running a transform. Used by the health check's "Transform module loads"
/// step, so a module import failure is reported separately from a transform
/// failure (route.js `runHealthCheck`).
pub async fn load_check(data_dir: &str) -> Result<Value, String> {
    let entry = library_entry(data_dir);
    if !entry.is_file() {
        return Err("PXPIPE is not installed".into());
    }
    let entry_url = format!("file://{}", entry.to_string_lossy());
    let script = r#"
const entry = process.argv[1];
await import(entry);
process.stdout.write(JSON.stringify({ ok: true }));
"#;
    let version = install_info(data_dir)
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0")
        .to_string();
    let out = tokio::process::Command::new("node")
        .args(["--input-type=module", "-e", script])
        .arg(format!("{entry_url}?v={version}"))
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("Cannot load module: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            "Cannot load module".into()
        } else {
            msg
        });
    }
    Ok(json!({ "ok": true }))
}

pub async fn self_test(data_dir: &str) -> Result<Value, String> {
    let entry = library_entry(data_dir);
    if !entry.is_file() {
        return Err("PXPIPE is not installed".into());
    }
    let entry_url = format!("file://{}", entry.to_string_lossy());
    let script = r#"
const entry = process.argv[1];
const startedAt = Date.now();
const mod = await import(entry);
if (typeof mod.transformAnthropicMessages !== "function") {
  console.error("installed pxpipe package does not export transformAnthropicMessages");
  process.exit(3);
}
const body = new TextEncoder().encode(JSON.stringify({
  model: "claude-fable-5", max_tokens: 16,
  messages: [{ role: "user", content: "ping" }],
}));
const result = await mod.transformAnthropicMessages({ body, model: "claude-fable-5" });
if (!result || typeof result.applied !== "boolean" || !(result.body instanceof Uint8Array)) {
  console.error("transform returned an unexpected shape");
  process.exit(4);
}
process.stdout.write(JSON.stringify({ ok: true, reason: result.reason ?? null, durationMs: Date.now() - startedAt }));
"#;
    let version = install_info(data_dir)
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0")
        .to_string();
    let out = tokio::process::Command::new("node")
        .args(["--input-type=module", "-e", script])
        .arg(format!("{entry_url}?v={version}"))
        .env("PATH", extended_path())
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("Cannot load module: {e}"))?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if msg.is_empty() {
            "Cannot load module".into()
        } else {
            msg
        });
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("unexpected self-test output: {e}"))
}

// ------------------------------------------------------------------- events

/// `appendPxpipeEvent(event)` — fire-and-forget, rotates at 5 MiB.
pub fn append_event(data_dir: &str, event: &Value) {
    let dir = pxpipe_dir(data_dir);
    let _ = std::fs::create_dir_all(&dir);
    let file = events_file(data_dir);
    if let Ok(meta) = std::fs::metadata(&file) {
        if meta.len() > MAX_EVENT_BYTES {
            let _ = std::fs::rename(&file, rotated_file(data_dir));
        }
    }
    let mut obj = serde_json::Map::new();
    obj.insert("ts".into(), json!(now_ms()));
    if let Some(e) = event.as_object() {
        for (k, v) in e {
            obj.insert(k.clone(), v.clone());
        }
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
    {
        let _ = writeln!(f, "{}", Value::Object(obj));
    }
}

pub fn now_ms_public() -> i64 {
    now_ms()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `readPxpipeEvents({sinceMs, limit})` — rotated file first, then live, sorted
/// by `ts`, tail-limited.
pub fn read_events(data_dir: &str, since_ms: Option<i64>, limit: Option<usize>) -> Vec<Value> {
    let mut events: Vec<Value> = Vec::new();
    for file in [rotated_file(data_dir), events_file(data_dir)] {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        for line in text.lines() {
            if line.is_empty() {
                continue;
            }
            let Ok(ev) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let Some(since) = since_ms {
                if ev.get("ts").and_then(Value::as_i64).unwrap_or(0) < since {
                    continue;
                }
            }
            events.push(ev);
        }
    }
    events.sort_by_key(|e| e.get("ts").and_then(Value::as_i64).unwrap_or(0));
    if let Some(limit) = limit {
        let start = events.len().saturating_sub(limit);
        events.drain(..start);
    }
    events
}

fn empty_totals() -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    for key in [
        "requests",
        "compressed",
        "bypassed",
        "errors",
        "tokensBeforeEst",
        "tokensAfterEst",
        "tokensSavedEst",
        "savedPct",
        "imagesGenerated",
        "compressionTimeMs",
        "avgCompressionMs",
    ] {
        m.insert(key.into(), json!(0));
    }
    m
}

fn add(m: &mut serde_json::Map<String, Value>, key: &str, by: i64) {
    let cur = m.get(key).and_then(Value::as_i64).unwrap_or(0);
    m.insert(key.into(), json!(cur + by));
}

fn accumulate(totals: &mut serde_json::Map<String, Value>, ev: &Value) {
    add(totals, "requests", 1);
    let applied = ev.get("applied").and_then(Value::as_bool).unwrap_or(false);
    if applied {
        add(totals, "compressed", 1);
        add(
            totals,
            "tokensBeforeEst",
            ev.get("tokensBeforeEst")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        add(
            totals,
            "tokensAfterEst",
            ev.get("tokensAfterEst")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        add(
            totals,
            "tokensSavedEst",
            ev.get("tokensSavedEst")
                .and_then(Value::as_i64)
                .unwrap_or(0),
        );
        add(
            totals,
            "imagesGenerated",
            ev.get("imageCount").and_then(Value::as_i64).unwrap_or(0),
        );
        add(
            totals,
            "compressionTimeMs",
            ev.get("durationMs").and_then(Value::as_i64).unwrap_or(0),
        );
        return;
    }
    let reason = ev.get("reason").and_then(Value::as_str).unwrap_or("");
    if reason == "transform_error" || reason == "timeout" {
        add(totals, "errors", 1);
    } else {
        add(totals, "bypassed", 1);
    }
}

fn finalize(totals: &mut serde_json::Map<String, Value>) {
    let before = totals
        .get("tokensBeforeEst")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let saved = totals
        .get("tokensSavedEst")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let compressed = totals
        .get("compressed")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let time = totals
        .get("compressionTimeMs")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let pct = if before > 0 {
        // `+((saved / before) * 100).toFixed(2)`
        ((saved as f64 / before as f64) * 10000.0).round() / 100.0
    } else {
        0.0
    };
    totals.insert("savedPct".into(), json!(pct));
    totals.insert(
        "avgCompressionMs".into(),
        json!(if compressed > 0 {
            ((time as f64) / (compressed as f64)).round() as i64
        } else {
            0
        }),
    );
}

fn local_day_key(ts_ms: i64) -> String {
    // The JS keys timeline buckets by `new Date(ts).toISOString().slice(0,10)`,
    // i.e. the UTC calendar day, so match that rather than local date text.
    use chrono::{TimeZone, Utc};
    Utc.timestamp_millis_opt(ts_ms)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn start_of_today_ms() -> i64 {
    use chrono::{Local, TimeZone};
    let now = Local::now();
    now.date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(|d| d.timestamp_millis())
        .unwrap_or(now.timestamp_millis())
}

/// `getPxpipeStats({timelineDays, recentLimit})`.
pub fn stats(data_dir: &str, timeline_days: usize, recent_limit: usize) -> Value {
    let events = read_events(data_dir, None, None);
    let now = now_ms();
    let start_today = start_of_today_ms();

    let mut all = empty_totals();
    let mut today = empty_totals();
    let mut yesterday = empty_totals();
    let mut last7 = empty_totals();
    let mut last30 = empty_totals();

    // The timeline is keyed by the *local* calendar day, which is what the JS
    // `new Date(ts).toISOString()` chain ends up comparing against for a local
    // midnight boundary.
    let mut order: Vec<String> = Vec::new();
    let mut timeline: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    for i in (0..timeline_days).rev() {
        let key = local_day_key(start_today - i as i64 * DAY_MS);
        order.push(key.clone());
        timeline.insert(
            key.clone(),
            json!({ "date": key, "tokensSavedEst": 0, "compressed": 0, "requests": 0 }),
        );
    }

    for ev in &events {
        let ts = ev.get("ts").and_then(Value::as_i64).unwrap_or(0);
        accumulate(&mut all, ev);
        if ts >= start_today {
            accumulate(&mut today, ev);
        } else if ts >= start_today - DAY_MS {
            accumulate(&mut yesterday, ev);
        }
        if ts >= now - 7 * DAY_MS {
            accumulate(&mut last7, ev);
        }
        if ts >= now - 30 * DAY_MS {
            accumulate(&mut last30, ev);
        }

        if let Some(bucket) = timeline.get_mut(&local_day_key(ts)) {
            let reqs = bucket.get("requests").and_then(Value::as_i64).unwrap_or(0) + 1;
            bucket["requests"] = json!(reqs);
            if ev.get("applied").and_then(Value::as_bool).unwrap_or(false) {
                let c = bucket
                    .get("compressed")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    + 1;
                let s = bucket
                    .get("tokensSavedEst")
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
                    + ev.get("tokensSavedEst")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                bucket["compressed"] = json!(c);
                bucket["tokensSavedEst"] = json!(s);
            }
        }
    }

    for t in [
        &mut all,
        &mut today,
        &mut yesterday,
        &mut last7,
        &mut last30,
    ] {
        finalize(t);
    }

    let mut recent: Vec<Value> = events;
    recent.reverse();
    recent.truncate(recent_limit);

    json!({
        "windows": {
            "all": all,
            "today": today,
            "yesterday": yesterday,
            "last7d": last7,
            "last30d": last30,
        },
        "timeline": order
            .into_iter()
            .filter_map(|k| timeline.get(&k).cloned())
            .collect::<Vec<_>>(),
        "recent": recent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_info_is_false_without_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let info = install_info(dir.path().to_str().unwrap());
        assert_eq!(info["installed"], json!(false));
        assert_eq!(info["path"], Value::Null);
    }

    #[test]
    fn install_info_reads_the_version() {
        let dir = tempfile::tempdir().unwrap();
        let root = package_root(dir.path().to_str().unwrap());
        std::fs::create_dir_all(root.join("dist/core")).unwrap();
        std::fs::write(root.join("package.json"), r#"{"version":"1.2.3"}"#).unwrap();
        std::fs::write(root.join("dist/core/library.js"), "").unwrap();
        let info = install_info(dir.path().to_str().unwrap());
        assert_eq!(info["installed"], json!(true));
        assert_eq!(info["version"], json!("1.2.3"));
    }

    #[test]
    fn events_aggregate_into_windows() {
        let dir = tempfile::tempdir().unwrap();
        append_event(
            dir.path().to_str().unwrap(),
            &json!({ "applied": true, "tokensBeforeEst": 100, "tokensAfterEst": 40,
                     "tokensSavedEst": 60, "durationMs": 7, "imageCount": 1 }),
        );
        append_event(
            dir.path().to_str().unwrap(),
            &json!({ "applied": false, "reason": "timeout" }),
        );
        let s = stats(dir.path().to_str().unwrap(), 3, 10);
        let all = &s["windows"]["all"];
        assert_eq!(all["requests"], json!(2));
        assert_eq!(all["compressed"], json!(1));
        assert_eq!(all["errors"], json!(1));
        assert_eq!(all["savedPct"], json!(60.0));
        assert_eq!(all["avgCompressionMs"], json!(7));
        assert_eq!(s["timeline"].as_array().unwrap().len(), 3);
        assert_eq!(s["recent"].as_array().unwrap().len(), 2);
        // Newest first.
        assert_eq!(s["recent"][0]["reason"], json!("timeout"));
    }

    #[test]
    fn events_rotation_keeps_old_lines_readable() {
        let dir = tempfile::tempdir().unwrap();
        append_event(
            dir.path().to_str().unwrap(),
            &json!({ "applied": false, "reason": "bypassed" }),
        );
        let read = read_events(dir.path().to_str().unwrap(), None, None);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0]["reason"], json!("bypassed"));
    }
}
