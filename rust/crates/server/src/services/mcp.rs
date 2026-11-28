//! Port of `src/lib/mcp/stdioSseBridge.js` (ADR-133) — one child MCP server per
//! preset plugin, JSON-RPC broadcast over SSE, client messages POSTed back.
//!
//! # Security notes
//!
//! * Only the **preset** plugins in [`LOCAL_STDIO_PLUGINS`] may be spawned. The
//!   plugin name arrives from the URL, and there is no user-supplied command or
//!   argument path, so the route cannot be turned into a command runner (the
//!   source's "RCE prevention" comment).
//! * The child inherits the process environment, as the source does. It is only
//!   ever one of the two known commands.
//! * Every session is dropped when its SSE stream ends, and the child is killed
//!   once its last session goes away, so no idle orphan survives.

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;

/// `MAX_TEXT_CHARS`.
const MAX_TEXT_CHARS: usize = 50_000;
/// `COLLAPSE_THRESHOLD`.
const COLLAPSE_THRESHOLD: usize = 30;
/// `COLLAPSE_KEEP_HEAD`.
const COLLAPSE_KEEP_HEAD: usize = 10;
/// `COLLAPSE_KEEP_TAIL`.
const COLLAPSE_KEEP_TAIL: usize = 5;

/// One allowed stdio plugin (`LOCAL_STDIO_PLUGINS`).
pub struct StdioPlugin {
    pub name: &'static str,
    pub command: &'static str,
    pub args: &'static [&'static str],
}

/// The whitelist. A name not in here is 404.
pub const LOCAL_STDIO_PLUGINS: &[StdioPlugin] = &[StdioPlugin {
    name: "browsermcp",
    command: "npx",
    args: &["-y", "@browsermcp/mcp@latest"],
}];

/// `findPlugin(name)`.
pub fn find_plugin(name: &str) -> Option<&'static StdioPlugin> {
    LOCAL_STDIO_PLUGINS.iter().find(|p| p.name == name)
}

/// `smartFilterText` — drop noise lines, collapse repeated siblings, truncate.
pub fn smart_filter_text(text: &str) -> String {
    if text.len() < 2000 {
        return text.to_string();
    }
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed == "- generic:" || trimmed == "- generic" {
            continue;
        }
        if trimmed == "- text: \"\"" {
            continue;
        }
        out.push(line.to_string());
    }
    let collapsed = collapse_repeated(&out.join("\n"));
    if collapsed.len() > MAX_TEXT_CHARS {
        let head: String = collapsed.chars().take(MAX_TEXT_CHARS - 300).collect();
        let dropped = text.len().saturating_sub(head.len());
        return format!(
            "{head}\n\n... [truncated {dropped} chars by 5router bridge. Page is large; ask user to scroll/navigate to a specific section, or click an element with the refs shown above]"
        );
    }
    collapsed
}

/// Split a line into `(indent, role)` for a `- role ...` bullet.
fn role_of(line: &str) -> Option<(String, String)> {
    let indent_len = line.len() - line.trim_start().len();
    let rest = &line[indent_len..];
    let stem = rest.strip_prefix("- ")?;
    let role: String = stem
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    if role.is_empty() {
        return None;
    }
    Some((line[..indent_len].to_string(), role))
}

/// `collapseRepeated` — a run of ≥30 same-indent/same-role siblings becomes head
/// + an "omitted" marker + tail.
fn collapse_repeated(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((indent, role)) = role_of(lines[i]) else {
            out.push(lines[i].to_string());
            i += 1;
            continue;
        };
        let mut j = i;
        while j < lines.len() {
            match role_of(lines[j]) {
                Some((ind, r)) if ind == indent && r == role => {
                    j += 1;
                }
                _ => {
                    let ln = lines[j];
                    if ln.starts_with(&format!("{indent} "))
                        || ln.starts_with(&format!("{indent}\t"))
                    {
                        j += 1;
                    } else {
                        break;
                    }
                }
            }
        }
        let group_len = j - i;
        if group_len >= COLLAPSE_THRESHOLD {
            let head_end = nth_sibling_end(&lines, i, &indent, &role, COLLAPSE_KEEP_HEAD);
            let tail_start = last_n_sibling_start(&lines, j, &indent, &role, COLLAPSE_KEEP_TAIL);
            for line in &lines[i..head_end.min(lines.len())] {
                out.push((*line).to_string());
            }
            let omitted = group_len
                .saturating_sub(COLLAPSE_KEEP_HEAD)
                .saturating_sub(COLLAPSE_KEEP_TAIL);
            out.push(format!(
                "{indent}... [{omitted} similar \"{role}\" items omitted by 5router bridge]"
            ));
            for line in &lines[tail_start.min(lines.len())..j.min(lines.len())] {
                out.push((*line).to_string());
            }
        } else {
            for line in &lines[i..j] {
                out.push((*line).to_string());
            }
        }
        i = j;
    }
    out.join("\n")
}

fn nth_sibling_end(lines: &[&str], start: usize, indent: &str, role: &str, n: usize) -> usize {
    let mut count = 0;
    for (k, line) in lines.iter().enumerate().skip(start) {
        if let Some((ind, r)) = role_of(line) {
            if ind == indent && r == role {
                count += 1;
                if count > n {
                    return k;
                }
            }
        }
    }
    lines.len()
}

fn last_n_sibling_start(lines: &[&str], end: usize, indent: &str, role: &str, n: usize) -> usize {
    let positions: Vec<usize> = lines
        .iter()
        .enumerate()
        .take(end)
        .filter(|(_, line)| role_of(line).is_some_and(|(ind, r)| ind == indent && r == role))
        .map(|(k, _)| k)
        .collect();
    if positions.len() > n {
        positions[positions.len() - n]
    } else {
        end
    }
}

/// `filterFrame(line)` — rewrite the `text` blocks of a JSON-RPC result.
pub fn filter_frame(line: &str) -> String {
    let Ok(mut msg) = serde_json::from_str::<Value>(line) else {
        return line.to_string();
    };
    let Some(content) = msg
        .pointer_mut("/result/content")
        .and_then(Value::as_array_mut)
    else {
        return line.to_string();
    };
    let mut mutated = false;
    for item in content.iter_mut() {
        if item.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                let filtered = smart_filter_text(text);
                if filtered != text {
                    item["text"] = Value::String(filtered);
                    mutated = true;
                }
            }
        }
    }
    if mutated {
        serde_json::to_string(&msg).unwrap_or_else(|_| line.to_string())
    } else {
        line.to_string()
    }
}

/// One running child plus its sessions.
struct Entry {
    stdin: tokio::process::ChildStdin,
    child: tokio::process::Child,
    sessions: Arc<Mutex<HashMap<String, broadcast::Sender<String>>>>,
}

/// The process-wide bridge store (`globalThis.__5routerMcpBridges`).
#[derive(Default)]
pub struct McpBridges {
    entries: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Entry>>>>,
}

impl McpBridges {
    pub fn new() -> Self {
        Self::default()
    }

    /// Is the plugin's child currently running?
    pub fn is_running(&self, name: &str) -> bool {
        let Ok(map) = self.entries.lock() else {
            return false;
        };
        map.get(name)
            .map(|e| e.blocking_lock().child.id().is_some())
            .unwrap_or(false)
    }

    /// `sendToChild(name, jsonRpc)`.
    ///
    /// The entry lock is a `tokio::sync::Mutex` because the write is awaited —
    /// a `std` guard held across `.await` would make the handler's future
    /// `!Send` and axum would refuse it.
    pub async fn send_to_child(&self, name: &str, frame: &Value) -> Result<(), String> {
        let entry = {
            let map = self.entries.lock().map_err(|_| "bridge store poisoned")?;
            map.get(name).cloned()
        };
        let Some(entry) = entry else {
            return Err(format!("Bridge not running: {name}"));
        };
        let mut line = serde_json::to_string(frame).map_err(|e| e.to_string())?;
        line.push('\n');
        let mut guard = entry.lock().await;
        guard
            .stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| e.to_string())
    }

    /// `registerSession(name, send)` — spawn on demand, hand back the session id
    /// and the frame receiver.
    pub fn register(&self, name: &str) -> Result<(String, broadcast::Receiver<String>), String> {
        let plugin = find_plugin(name).ok_or_else(|| format!("Unknown local plugin: {name}"))?;
        let mut map = self.entries.lock().map_err(|_| "bridge store poisoned")?;

        if !map.contains_key(name) {
            map.insert(
                name.to_string(),
                Arc::new(tokio::sync::Mutex::new(spawn(plugin)?)),
            );
        }
        let entry = map.get(name).cloned().expect("just inserted");

        let sid = db_repos::new_id();
        let (tx, rx) = broadcast::channel::<String>(256);
        {
            let guard = entry.blocking_lock();
            guard
                .sessions
                .lock()
                .map_err(|_| "sessions poisoned")?
                .insert(sid.clone(), tx);
        }
        Ok((sid, rx))
    }

    /// `unregisterSession(name, sid)` — the last session leaving kills the child.
    pub fn unregister(&self, name: &str, sid: &str) {
        let Ok(map) = self.entries.lock() else { return };
        let Some(entry) = map.get(name).cloned() else {
            return;
        };
        let empty = {
            let guard = entry.blocking_lock();
            let Ok(mut sessions) = guard.sessions.lock() else {
                return;
            };
            sessions.remove(sid);
            sessions.is_empty()
        };
        if empty {
            {
                let mut guard = entry.blocking_lock();
                let _ = guard.child.start_kill();
            }
            if let Ok(mut map) = self.entries.lock() {
                map.remove(name);
            }
        }
    }

    /// `killAllBridges()` — app shutdown.
    pub fn kill_all(&self) {
        if let Ok(mut map) = self.entries.lock() {
            for entry in map.values() {
                let mut guard = entry.blocking_lock();
                let _ = guard.child.start_kill();
            }
            map.clear();
        }
    }
}

/// Spawn the child and start the stdout pump that broadcasts filtered frames.
fn spawn(plugin: &'static StdioPlugin) -> Result<Entry, String> {
    let mut child = tokio::process::Command::new(plugin.command)
        .args(plugin.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let stdin = child.stdin.take().ok_or("no child stdin")?;
    let stdout = child.stdout.take().ok_or("no child stdout")?;
    if let Some(stderr) = child.stderr.take() {
        let name = plugin.name;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                eprintln!("[mcp:{name}] {}", line.trim());
            }
        });
    }

    // The pump needs the session table, which lives with the entry; share the
    // table through an Arc that both the entry and the pump hold.
    let sessions: Arc<Mutex<HashMap<String, broadcast::Sender<String>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let pump_sessions = sessions.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(raw)) = lines.next_line().await {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let line = filter_frame(raw);
            let senders: Vec<broadcast::Sender<String>> = match pump_sessions.lock() {
                Ok(guard) => guard.values().cloned().collect(),
                Err(_) => break,
            };
            for tx in senders {
                // A closed session is simply skipped, as the source's try/catch.
                let _ = tx.send(line.clone());
            }
        }
    });

    Ok(Entry {
        stdin,
        child,
        sessions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whitelisted_plugins_resolve() {
        assert!(find_plugin("browsermcp").is_some());
        // Anything else — including a plausible command path — is unknown.
        assert!(find_plugin("bash").is_none());
        assert!(find_plugin("../../bin/sh").is_none());
        assert!(find_plugin("").is_none());
    }

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(smart_filter_text("hello"), "hello");
    }

    #[test]
    fn noise_lines_are_dropped() {
        let mut text = String::from("- generic:\n");
        text.push_str("- text: \"\"\n");
        text.push_str("- filled: real content\n");
        text.push_str(&"x".repeat(2100));
        let out = smart_filter_text(&text);
        assert!(!out.contains("- generic:"));
        assert!(out.contains("- filled: real content"));
    }

    #[test]
    fn long_sibling_runs_collapse() {
        let mut text = String::new();
        for i in 0..40 {
            text.push_str(&format!("  - button item {i}\n"));
        }
        text.push_str(&"y".repeat(2000));
        let out = smart_filter_text(&text);
        assert!(out.contains("items omitted by 5router bridge"), "{out}");
        assert!(out.contains("button item 0"));
        assert!(out.contains("button item 39"));
        assert!(!out.contains("button item 20"));
    }

    #[test]
    fn frames_are_only_rewritten_when_a_text_block_changes() {
        let plain = r#"{"result":{"content":[{"type":"text","text":"short"}]}}"#;
        assert_eq!(filter_frame(plain), plain);
        let other = r#"{"result":{"foo":1}}"#;
        assert_eq!(filter_frame(other), other);
        let mut big = String::new();
        for i in 0..40 {
            big.push_str(&format!("  - row {i}\n"));
        }
        big.push_str(&"z".repeat(2000));
        let frame = serde_json::json!({
            "result": { "content": [{ "type": "text", "text": big }] }
        })
        .to_string();
        let out = filter_frame(&frame);
        assert!(out.contains("items omitted"));
    }
}
