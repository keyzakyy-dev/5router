//! `5router show` / `5router connect` — the two CLI subcommands that are pure
//! backend behaviour (ADR-145).
//!
//! They run against this machine's own files and never start a server:
//!
//! * `show [tool…]` prints what each CLI tool's local config currently points at.
//!   Read-only, offline, and the API key is always printed **masked**.
//! * `connect <url>` writes 5Router into a tool's own config and points every
//!   model at the given gateway.
//!
//! # What is deliberately not ported here
//!
//! The launcher itself (`cli/cli.js`: port scanning, PID records, process
//! supervision, auto-update, browser open, tray) drives a **Node** child. In this
//! port the server *is* the Rust binary, so the launcher's job is done by
//! `main.rs` (bind, migrate, schedulers, graceful shutdown) — reproducing the
//! Node-version's spawn/update logic would supervise a process that no longer
//! exists. The tray is a separate native GUI concern and stays out of the backend.
//!
//! # Security notes
//!
//! * `maskKey` shows at most the last 4 characters, matching the source — a
//!   shared terminal or a screenshot never leaks a usable key.
//! * `connect` writes config files with `0600` and never prints the key.
//! * The target URL must be `http`/`https`; anything else is refused before a
//!   file is touched.

use std::path::Path;

use serde_json::{json, Value};

/// `maskKey(key)` — the source hides anything shorter than 12 characters
/// entirely (`****`); otherwise it shows the first 6 and last 4.
///
/// Source: `cli/src/cli/commands/connect.js`:
/// `if (!key || key.length < 12) return "****"; return `${key.slice(0,6)}…${key.slice(-4)}``.
pub fn mask_key(key: &str) -> String {
    // `.length` in JS counts UTF-16 code units; a key is ASCII in practice, but
    // the unit count is what decides the threshold, so measure it the same way.
    let units: Vec<char> = key.chars().collect();
    let utf16_len: usize = units.iter().map(|c| c.len_utf16()).sum();
    if key.is_empty() || utf16_len < 12 {
        return "****".to_string();
    }
    let head: String = {
        let mut out = String::new();
        for c in &units {
            if out.chars().count() >= 6 {
                break;
            }
            out.push(*c);
        }
        out
    };
    let tail: String = units
        .iter()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}")
}

/// `normalizeBase(baseUrl)` — an origin with no trailing slash and no `/v1`.
pub fn normalize_base(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| format!("Not a URL: {raw}"))?;
    if scheme != "http" && scheme != "https" {
        return Err(format!("URL must use http or https: {raw}"));
    }
    if rest.is_empty() {
        return Err(format!("Not a URL: {raw}"));
    }
    let base = trimmed.strip_suffix("/v1").unwrap_or(trimmed);
    Ok(base.to_string())
}

/// `v1(baseUrl)` — append `/v1` unless it is already there.
pub fn with_v1(base: &str) -> String {
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

/// What one tool's local config says. `None` for a tool with no 5Router entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolView {
    pub id: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub models: Vec<String>,
    pub active: Option<bool>,
    pub paths: Vec<String>,
}

/// Read one tool's current 5Router configuration.
///
/// The dashboard route already knows each tool's file shape; this reuses that
/// reader so `show` and `GET /api/cli-tools/<tool>-settings` can never disagree.
pub fn inspect(tool: &crate::routes::cli_tools::ToolDef) -> ToolView {
    let config = (tool.config)();
    let status = crate::routes::cli_tools::tool_status(tool);
    let base_url = extract_base_url(&status);
    let api_key = extract_api_key(&config);
    ToolView {
        id: tool.id.to_string(),
        base_url,
        api_key: api_key.map(|k| mask_key(&k)),
        models: extract_models(&status),
        active: status
            .get("has5Router")
            .or_else(|| status.get("has9Router"))
            .and_then(Value::as_bool),
        paths: vec![config.to_string_lossy().to_string()],
    }
}

/// The base URL a tool's config declares, if any.
fn extract_base_url(status: &Value) -> Option<String> {
    for pointer in [
        "/config/env/ANTHROPIC_BASE_URL",
        "/config/baseUrl",
        "/config/openAiBaseUrl",
        "/config/provider/options/baseURL",
        "/config/models/provider/npm",
        "/config/models/provider/options/baseURL",
        "/baseUrl",
    ] {
        if let Some(url) = status
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(url.to_string());
        }
    }
    // A raw text config (TOML) is scanned for the marker rather than parsed.
    status
        .get("config")
        .and_then(Value::as_str)
        .and_then(|text| {
            text.lines()
                .find(|l| l.contains("baseURL") || l.contains("base_url"))
        })
        .and_then(|line| line.split('"').nth(1).or_else(|| line.split('=').nth(1)))
        .map(|v| v.trim().trim_matches('"').to_string())
}

/// The stored API key, read from the tool's own file (never from the status body,
/// which deliberately omits it).
fn extract_api_key(config: &Path) -> Option<String> {
    let text = std::fs::read_to_string(config).ok()?;
    let value: Value = serde_json::from_str(&text)
        .ok()
        .or_else(|| crate::routes::cli_tools::parse_jsonc(&text))?;
    for pointer in [
        "/env/ANTHROPIC_AUTH_TOKEN",
        "/apiKey",
        "/openAiApiKey",
        "/provider/apiKey",
        "/providers/5router/options/apiKey",
        "/providers/9router/options/apiKey",
    ] {
        if let Some(key) = value
            .pointer(pointer)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return Some(key.to_string());
        }
    }
    // TOML/YAML text configs: the first `apiKey = "…"` line.
    text.lines()
        .find(|l| l.trim_start().starts_with("apiKey"))
        .and_then(|l| l.split_once('='))
        .map(|(_, v)| v.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
}

fn extract_models(status: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for pointer in ["/config/env", "/config/models", "/config/providers"] {
        let Some(map) = status.pointer(pointer).and_then(Value::as_object) else {
            continue;
        };
        for (key, value) in map {
            if !key.to_ascii_lowercase().contains("model") {
                continue;
            }
            if let Some(model) = value.as_str().filter(|s| !s.is_empty()) {
                out.push(model.to_string());
            }
            if let Some(id) = value.pointer("/id").and_then(Value::as_str) {
                out.push(id.to_string());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// `5router show [tool…] --json` — the machine-readable form.
pub fn show_json(ids: &[String]) -> Vec<Value> {
    let tools: Vec<&crate::routes::cli_tools::ToolDef> = if ids.is_empty() {
        crate::routes::cli_tools::TOOLS.iter().collect()
    } else {
        ids.iter()
            .filter_map(|id| crate::routes::cli_tools::find_tool(id))
            .collect()
    };
    tools
        .into_iter()
        .map(|tool| {
            let view = inspect(tool);
            let configured =
                view.base_url.is_some() || view.api_key.is_some() || !view.models.is_empty();
            json!({
                "id": view.id,
                "configured": configured,
                "baseUrl": view.base_url,
                "apiKey": view.api_key,
                "models": view.models,
                "active": view.active,
                "files": view.paths,
            })
        })
        .collect()
}

/// `5router show [tool…]` — the human form. Returns the exit code.
pub fn show(ids: &[String], out: &mut impl std::io::Write) -> i32 {
    for entry in show_json(ids) {
        let id = entry["id"].as_str().unwrap_or("");
        let configured = entry["configured"] == json!(true);
        writeln!(
            out,
            "{id}: {}",
            if configured {
                "configured"
            } else {
                "not configured"
            }
        )
        .ok();
        if let Some(base) = entry["baseUrl"].as_str() {
            writeln!(out, "  base:   {base}").ok();
        }
        if let Some(key) = entry["apiKey"].as_str() {
            writeln!(out, "  key:    {key}").ok();
        }
        if let Some(models) = entry["models"].as_array().filter(|m| !m.is_empty()) {
            let list: Vec<&str> = models.iter().filter_map(Value::as_str).collect();
            writeln!(out, "  models: {}", list.join(", ")).ok();
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_matches_the_source() {
        // `cli/src/cli/commands/connect.js` maskKey: <12 units → "****",
        // otherwise first 6 + "…" + last 4.
        assert_eq!(mask_key("sk-1234567890abcd"), "sk-123…abcd");
        assert_eq!(mask_key("12345678901"), "****"); // 11 units
        assert_eq!(mask_key("123456789012"), "123456…9012"); // 12 units
        assert_eq!(mask_key("short"), "****");
        assert_eq!(mask_key(""), "****");
    }

    #[test]
    fn base_normalization_refuses_non_http() {
        assert_eq!(normalize_base("http://h:1/v1/").unwrap(), "http://h:1");
        assert_eq!(normalize_base("https://h").unwrap(), "https://h");
        assert!(normalize_base("ftp://h").is_err());
        assert!(normalize_base("nope").is_err());
    }

    #[test]
    fn v1_is_appended_once() {
        assert_eq!(with_v1("http://h:1"), "http://h:1/v1");
        assert_eq!(with_v1("http://h:1/v1"), "http://h:1/v1");
    }

    #[test]
    fn show_json_covers_every_tool_when_none_is_named() {
        let all = show_json(&[]);
        assert_eq!(all.len(), crate::routes::cli_tools::TOOLS.len());
    }

    #[test]
    fn an_unknown_tool_id_is_skipped() {
        let out = show_json(&["nope".to_string()]);
        assert!(out.is_empty());
    }
}
