//! `/api/cli-tools/*` (ADR-133) — the per-CLI configuration writers.
//!
//! Each tool has the same three verbs the source exposes: `GET` (installed?,
//! current config, whether 5Router is wired), `POST` (write 5Router into the
//! tool's own config file), `DELETE` (remove exactly what `POST` wrote).
//!
//! | JS | Rust |
//! |---|---|
//! | `cli-tools/<tool>-settings/route.js` | one entry in [`TOOLS`] |
//! | `cli-tools/all-statuses/route.js` | [`router`] `GET /api/cli-tools/all-statuses` |
//! | `cli-tools/resolveApiKey.js` | [`resolve_cli_api_key`] |
//! | `cli-tools/codex-profiles` | [`codex_profiles_router`] |
//! | `cli-tools/hermes-profiles` | [`hermes_profiles_router`] |
//! | `cli-tools/cowork-mcp-registry`, `cowork-mcp-tools` | [`cowork_router`] |
//!
//! # Security notes
//!
//! * Every path is built from `$HOME` plus a **constant** segment. Nothing in the
//!   request can move the write outside the tool's own config file.
//! * `resolveCliApiKey` never writes the old `"sk_9router"` placeholder — it was
//!   never a real key, and writing it produced 401s on any deployment that
//!   requires an API key (source issue #4399).
//! * The Cowork MCP tool probe is SSRF-filtered for remote callers
//!   (`assert_public_url`), matching `cowork-mcp-tools/route.js`.
//! * `codex-profiles` validates the profile name (`[a-zA-Z0-9_-]{1,64}`, not
//!   `config`) before it becomes part of a file name, so a name can never
//!   traverse out of `~/.codex`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// The `{ error: { message } }` envelope crush/smelt/forge/codewhale/pi/omp use.
fn err_json_msg(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": { "message": message } }))).into_response()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

/// `$XDG_CONFIG_HOME` else `~/.config`.
fn xdg_config() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .ok()
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| home().join(".config"))
}

/// The caller-supplied branch of `resolveCliApiKey`: a non-empty key that is not
/// the old `"sk_9router"` placeholder.
fn caller_key_or_none(caller: Option<&str>) -> Option<String> {
    let key = caller?.trim();
    (!key.is_empty() && key != "sk_9router" && key != "sk_5router").then(|| key.to_string())
}

/// `resolveCliApiKey(callerKey)` — the caller's key, else the first active
/// dashboard key, else empty. `"sk_9router"` is never written.
pub fn resolve_cli_api_key(db: &db_sqlite::Database, caller: Option<&str>) -> String {
    if let Some(key) = caller_key_or_none(caller) {
        return key;
    }
    let keys = db_repos::api_keys::get_api_keys(db).unwrap_or_default();
    keys.iter()
        .find(|k| k.get("isActive").map(db_repos::js_truthy).unwrap_or(false))
        .and_then(|k| k.get("key").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// JSONC tolerance: `JSON.parse(content.replace(/,(\s*[}\]])/g, "$1"))`.
pub fn parse_jsonc(text: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        return Some(v);
    }
    // Strip a trailing comma before a closing brace/bracket.
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == ',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == '}' || bytes[j] == ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    serde_json::from_str(&out).ok()
}

fn read_json(path: &Path) -> Option<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| parse_jsonc(&t))
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn write_json(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        serde_json::to_string_pretty(value).unwrap_or_default(),
    )
}

fn write_text(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text)
}

/// `which <bin>` over the extended PATH, plus the config-file fallback.
fn installed(bin: &str, config: &Path) -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    for dir in path.split(':') {
        if !dir.is_empty() && Path::new(dir).join(bin).is_file() {
            return true;
        }
    }
    config.exists()
}

/// `normalizeBaseUrl(+" /v1")`.
fn with_v1(base: &str) -> String {
    if base.ends_with("/v1") {
        base.to_string()
    } else {
        format!("{base}/v1")
    }
}

fn models_of(body: &Value) -> Vec<String> {
    if let Some(list) = body.get("models").and_then(Value::as_array) {
        let from_list: Vec<String> = list
            .iter()
            .filter_map(|m| m.as_str().map(String::from))
            .collect();
        if !from_list.is_empty() {
            return from_list;
        }
    }
    body.get("model")
        .and_then(Value::as_str)
        .map(|m| {
            if m.is_empty() {
                Vec::new()
            } else {
                vec![m.to_string()]
            }
        })
        .unwrap_or_default()
}

fn str_of<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(Value::as_str).unwrap_or("")
}

/// The provider key 5Router writes into third-party tool configs.
const PROVIDER_KEY: &str = "5router";
/// The key previous rebrand builds wrote. Read and removed so a config written
/// by them is upgraded in place instead of being duplicated.
const LEGACY_PROVIDER_KEY: &str = "9router";
/// Every spelling that marks a config as ours.
const MARKER_TOKENS: [&str; 6] = [
    "5router",
    "5Router",
    "localhost:60606",
    "9router",
    "9Router",
    "localhost:20128",
];

fn has_5router_marker(text: &str) -> bool {
    MARKER_TOKENS.iter().any(|token| text.contains(token))
}

/// Remove both the current and the legacy provider key; true if either was there.
fn remove_provider_key(map: &mut serde_json::Map<String, Value>) -> bool {
    let current = map.shift_remove(PROVIDER_KEY).is_some();
    let legacy = map.shift_remove(LEGACY_PROVIDER_KEY).is_some();
    current || legacy
}

// -------------------------------------------------------------- Claude Code

fn claude_settings_path() -> PathBuf {
    home().join(".claude").join("settings.json")
}
fn claude_json_path() -> PathBuf {
    home().join(".claude.json")
}

const CLAUDE_RESET_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "API_TIMEOUT_MS",
    "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
];

/// `buildExaMcpEntry()` — the remote Exa MCP server the dashboard can toggle.
fn exa_entry() -> Value {
    json!({ "type": "http", "url": "https://mcp.exa.ai/mcp" })
}

fn write_claude_mcp(enabled: bool) -> std::io::Result<()> {
    let path = claude_json_path();
    let mut data = read_json(&path).unwrap_or_else(|| json!({}));
    if enabled {
        let mut servers = data
            .get("mcpServers")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        servers.insert("exa".into(), exa_entry());
        data["mcpServers"] = Value::Object(servers);
    } else if let Some(servers) = data.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.shift_remove("exa");
        if servers.is_empty() {
            data.as_object_mut().map(|o| o.shift_remove("mcpServers"));
        }
    }
    write_json(&path, &data)
}

fn claude_get() -> Value {
    if !installed("claude", &claude_settings_path()) {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Claude CLI is not installed",
        });
    }
    let settings = read_json(&claude_settings_path());
    let has_5router = settings
        .as_ref()
        .and_then(|s| s.pointer("/env/ANTHROPIC_BASE_URL"))
        .is_some();
    let exa_enabled = read_json(&claude_json_path())
        .and_then(|d| d.pointer("/mcpServers/exa").cloned())
        .is_some();
    json!({
        "installed": true,
        "settings": settings,
        "has5Router": has_5router,
        "exaMcpEnabled": exa_enabled,
        "settingsPath": claude_settings_path().to_string_lossy(),
    })
}

fn claude_post(body: &Value) -> Response {
    let Some(env_in) = body.get("env").and_then(Value::as_object) else {
        return err_json(StatusCode::BAD_REQUEST, "Invalid env object");
    };
    let path = claude_settings_path();
    let mut current = read_text(&path)
        .and_then(|t| parse_jsonc(&t))
        .unwrap_or_else(|| json!({}));

    let mut env: Map<String, Value> = env_in.clone();
    if let Some(base) = env.get("ANTHROPIC_BASE_URL").and_then(Value::as_str) {
        env.insert("ANTHROPIC_BASE_URL".into(), Value::String(with_v1(base)));
    }
    // Keep an existing token; only a reset clears it.
    if current
        .pointer("/env/ANTHROPIC_AUTH_TOKEN")
        .and_then(Value::as_str)
        .is_some_and(|t| !t.is_empty())
    {
        env.shift_remove("ANTHROPIC_AUTH_TOKEN");
    }
    let mut current_env = current
        .get("env")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (k, v) in env {
        current_env.insert(k, v);
    }
    match body.get("autoCompactWindow").and_then(Value::as_str) {
        Some(w) if !w.is_empty() => {
            current_env.insert(
                "CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(),
                Value::String(w.to_string()),
            );
        }
        _ => {
            current_env.shift_remove("CLAUDE_CODE_AUTO_COMPACT_WINDOW");
        }
    }
    current["hasCompletedOnboarding"] = json!(true);
    current["env"] = Value::Object(current_env);

    if let Err(_e) = write_json(&path, &current) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update claude settings",
        );
    }
    let exa = body
        .get("exaMcpEnabled")
        .map(db_repos::js_truthy)
        .unwrap_or(false);
    if let Err(e) = write_claude_mcp(exa) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to write ~/.claude.json: {e}"),
        );
    }
    Json(json!({ "success": true, "message": "Settings updated successfully" })).into_response()
}

fn claude_delete() -> Response {
    let path = claude_settings_path();
    let Some(text) = read_text(&path) else {
        return Json(json!({ "success": true, "message": "No settings file to reset" }))
            .into_response();
    };
    let Some(mut current) = parse_jsonc(&text) else {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset claude settings",
        );
    };
    if let Some(env) = current.get_mut("env").and_then(Value::as_object_mut) {
        for key in CLAUDE_RESET_ENV_KEYS {
            env.shift_remove(*key);
        }
        if env.is_empty() {
            current.as_object_mut().map(|o| o.shift_remove("env"));
        }
    }
    let _ = write_claude_mcp(false);
    match write_json(&path, &current) {
        Ok(()) => Json(json!({ "success": true, "message": "Settings reset successfully" }))
            .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset claude settings",
        ),
    }
}

// ------------------------------------------------------------------- OpenCode

fn opencode_path() -> PathBuf {
    home()
        .join(".config")
        .join("opencode")
        .join("opencode.json")
}

fn opencode_get() -> Value {
    if !installed("opencode", &opencode_path()) {
        return json!({
            "installed": false, "config": Value::Null,
            "message": "OpenCode CLI is not installed",
        });
    }
    let config = read_json(&opencode_path());
    let provider = config
        .as_ref()
        .and_then(|c| c.pointer(&format!("/provider/{PROVIDER_KEY}")))
        .or_else(|| config.as_ref().and_then(|c| c.pointer("/provider/9router")));
    let models: Vec<String> = provider
        .and_then(|p| p.get("models"))
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let active = config
        .as_ref()
        .and_then(|c| c.get("model"))
        .and_then(Value::as_str)
        .map(|m| {
            let trimmed = m
                .trim_start_matches(&format!("{PROVIDER_KEY}/"))
                .trim_start_matches("9router/");
            trimmed.to_string()
        });
    json!({
        "installed": true,
        "config": config,
        "has5Router": provider.is_some(),
        "configPath": opencode_path().to_string_lossy(),
        "opencode": {
            "models": models,
            "activeModel": active,
            "baseURL": provider
                .and_then(|p| p.pointer("/options/baseURL"))
                .cloned()
                .unwrap_or(Value::Null),
        },
    })
}

fn opencode_post(body: &Value) -> Response {
    let base = str_of(body, "baseUrl");
    let models = models_of(body);
    if base.is_empty() || models.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "baseUrl and at least one model are required",
        );
    }
    let path = opencode_path();
    let mut config = read_json(&path).unwrap_or_else(|| json!({}));
    let mut model_map = Map::new();
    for m in &models {
        model_map.insert(m.clone(), json!({ "name": m }));
    }
    config["provider"][PROVIDER_KEY] = json!({
        "npm": "@ai-sdk/openai-compatible",
        "name": "5Router",
        "options": { "baseURL": with_v1(base), "apiKey": str_of(body, "apiKey") },
        "models": Value::Object(model_map),
    });
    let active = body
        .get("activeModel")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(String::from)
        .or_else(|| models.first().cloned());
    if let Some(active) = active {
        config["model"] = Value::String(format!("{PROVIDER_KEY}/{active}"));
    }
    match write_json(&path, &config) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "OpenCode settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to apply settings",
        ),
    }
}

/// `PATCH /api/cli-tools/opencode-settings` — the source's `clearActiveModel`
/// contract: an absent config file is a success, and only a `9router/`-prefixed
/// active model is cleared (the model list is kept).
fn opencode_patch(body: &Value) -> Response {
    let path = opencode_path();
    let Some(mut config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file found" })).into_response();
    };
    if body.get("clearActiveModel").and_then(Value::as_bool) == Some(true) {
        let is_5router = config
            .get("model")
            .and_then(Value::as_str)
            .map(|m| m.starts_with("9router/") || m.starts_with("5router/"))
            .unwrap_or(false);
        if is_5router {
            config["model"] = Value::String(String::new());
        }
    }
    match write_json(&path, &config) {
        Ok(()) => Json(json!({ "success": true, "message": "Settings updated" })).into_response(),
        Err(_) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to patch settings",
        ),
    }
}

fn opencode_delete(model_to_remove: Option<&str>) -> Response {
    let path = opencode_path();
    let Some(mut config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut removed_key: Vec<String> = vec![PROVIDER_KEY.to_string()];
    if removed_key[0] != "9router" {
        removed_key.push("9router".to_string());
    }
    let provider = config
        .get_mut("provider")
        .and_then(Value::as_object_mut)
        .and_then(|p| removed_key.iter().find_map(|k| p.get(k).cloned()));
    let targeted = model_to_remove
        .zip(provider.as_ref())
        .filter(|(_, p)| p.get("models").and_then(Value::as_object).is_some());
    if let Some((target, _)) = targeted {
        // One model: drop it, then repoint or drop the provider like the source does.
        let mut left: Vec<String> = Vec::new();
        if let Some(providers) = config.get_mut("provider").and_then(Value::as_object_mut) {
            let mut empty = false;
            for k in &removed_key {
                if let Some(entry) = providers.get_mut(k) {
                    if let Some(models) = entry.get_mut("models").and_then(Value::as_object_mut) {
                        models.shift_remove(target);
                        empty = models.is_empty();
                        left = models.keys().cloned().collect();
                    }
                    if empty {
                        providers.shift_remove(k);
                    }
                }
            }
            if providers.is_empty() {
                config.as_object_mut().map(|o| o.shift_remove("provider"));
            }
        }
        let active = config
            .get("model")
            .and_then(Value::as_str)
            .map(String::from);
        let was_active = active.as_deref().is_some_and(|m| {
            m == format!("{PROVIDER_KEY}/{target}") || m == format!("9router/{target}")
        });
        if was_active {
            match left.first() {
                Some(first) if config.get("provider").is_some() => {
                    config["model"] = Value::String(format!("{PROVIDER_KEY}/{first}"));
                }
                _ => {
                    config.as_object_mut().map(|o| o.shift_remove("model"));
                }
            }
        }
    } else {
        if let Some(providers) = config.get_mut("provider").and_then(Value::as_object_mut) {
            for k in &removed_key {
                providers.shift_remove(k);
            }
            if providers.is_empty() {
                config.as_object_mut().map(|o| o.shift_remove("provider"));
            }
        }
        if config
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| m.starts_with("9router/") || m.starts_with("5router/"))
        {
            config.as_object_mut().map(|o| o.shift_remove("model"));
        }
    }
    match write_json(&path, &config) {
        Ok(()) => Json(json!({
            "success": true,
            "message": model_to_remove
                .map(|m| format!("Model \"{m}\" removed"))
                .unwrap_or_else(|| "5Router settings removed from OpenCode".to_string()),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset opencode settings",
        ),
    }
}

// ----------------------------------------------------------------------- Codex

fn codex_dir() -> PathBuf {
    home().join(".codex")
}
fn codex_config_path() -> PathBuf {
    codex_dir().join("config.toml")
}

fn codex_get() -> Value {
    if !installed("codex", &codex_config_path()) {
        return json!({
            "installed": false, "config": Value::Null,
            "message": "Codex CLI is not installed",
        });
    }
    let config = read_text(&codex_config_path());
    json!({
        "installed": true,
        "config": config,
        "has5Router": config.as_deref().map(has_5router_marker).unwrap_or(false),
        "configPath": codex_config_path().to_string_lossy(),
    })
}

/// The source rewrites the whole `[model_providers.5router]` table while leaving
/// the rest of the TOML alone. Done textually so unrelated comments survive.
fn codex_post(body: &Value) -> Response {
    let base = str_of(body, "baseUrl");
    let api_key = str_of(body, "apiKey");
    let model = str_of(body, "model");
    if base.is_empty() || api_key.is_empty() || model.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "baseUrl, apiKey and model are required",
        );
    }
    let path = codex_config_path();
    let mut lines: Vec<String> = read_text(&path)
        .map(|t| t.lines().map(String::from).collect())
        .unwrap_or_default();

    let mut out: Vec<String> = Vec::new();
    let mut skipping = false;
    for line in lines.drain(..) {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skipping = trimmed == "[model_providers.5router]";
            if skipping {
                continue;
            }
        }
        if skipping {
            continue;
        }
        if trimmed.starts_with("model =") || trimmed.starts_with("model_provider =") {
            continue;
        }
        out.push(line);
    }
    let subagent = body
        .get("subagentModel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(model);
    let mut text = format!(
        "model = {model_q}\nmodel_provider = \"5router\"\n\n[model_providers.5router]\nname = \"5Router\"\nbase_url = {base_q}\nwire_api = \"responses\"\nhttp_headers = {{ Authorization = {auth_q} }}\n\n[agents]\ndefault_subagent_model = {sub_q}\n",
        model_q = toml_str(model),
        base_q = toml_str(&with_v1(base)),
        auth_q = toml_str(&format!("Bearer {api_key}")),
        sub_q = toml_str(subagent),
    );
    for line in out {
        text.push_str(&line);
        text.push('\n');
    }
    match write_text(&path, &text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Codex settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update codex settings",
        ),
    }
}

fn toml_str(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn codex_delete() -> Response {
    let path = codex_config_path();
    let Some(text) = read_text(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut out: Vec<String> = Vec::new();
    let mut skipping = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            skipping = trimmed == "[model_providers.5router]";
            if skipping {
                continue;
            }
        }
        if skipping {
            continue;
        }
        if trimmed.starts_with("model =") || trimmed.starts_with("model_provider =") {
            continue;
        }
        out.push(line.to_string());
    }
    match write_text(&path, &(out.join("\n") + "\n")) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "Codex settings removed successfully" }))
                .into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset codex settings",
        ),
    }
}

// -------------------------------------------------------------------- cline

fn cline_has_5router(state: &Value) -> bool {
    let prov = |k: &str| state.get(k).and_then(Value::as_str) == Some("openai");
    let base = state
        .get("openAiBaseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    (prov("actModeApiProvider") || prov("planModeApiProvider"))
        && (base.contains("localhost")
            || base.contains("127.0.0.1")
            || base.contains("60606")
            || base.contains("5router")
            || base.contains("20128")
            || base.contains("9router"))
}

fn cline_get() -> Value {
    let path = cline_state_path();
    let is_installed = installed("cline", &path);
    if !is_installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Cline CLI is not installed",
        });
    }
    let state = read_json(&path).unwrap_or_else(|| json!({}));
    json!({
        "installed": true,
        "settings": {
            "actModeApiProvider": state.get("actModeApiProvider").cloned().unwrap_or(Value::Null),
            "planModeApiProvider": state.get("planModeApiProvider").cloned().unwrap_or(Value::Null),
            "openAiBaseUrl": state.get("openAiBaseUrl").cloned().unwrap_or(Value::Null),
            "openAiModelId": state.get("openAiModelId").cloned().unwrap_or(Value::Null),
        },
        "has5Router": cline_has_5router(&state),
        "configPath": path.to_string_lossy(),
    })
}

fn cline_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let model = str_of(body, "model").trim();
    let caller = body.get("apiKey").and_then(Value::as_str);
    if base.is_empty() || model.is_empty() || caller.map(str::trim).unwrap_or("").is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "baseUrl, apiKey and model are required",
        );
    }
    let key = resolve_cli_api_key(&state.db, caller);
    let base = base.strip_suffix("/v1").unwrap_or(base);
    let path = cline_state_path();
    let mut gs = read_json(&path).unwrap_or_else(|| json!({}));
    if !gs.is_object() {
        gs = json!({});
    }
    gs["actModeApiProvider"] = json!("openai");
    gs["planModeApiProvider"] = json!("openai");
    gs["openAiBaseUrl"] = json!(base);
    gs["openAiModelId"] = json!(model);
    gs["planModeOpenAiModelId"] = json!(model);
    if let Err(_e) = write_json(&path, &gs) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update cline settings",
        );
    }
    let spath = cline_secrets_path();
    let mut secrets = read_json(&spath).unwrap_or_else(|| json!({}));
    if !secrets.is_object() {
        secrets = json!({});
    }
    secrets["openAiApiKey"] = json!(key);
    if let Err(_e) = write_json(&spath, &secrets) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update cline settings",
        );
    }
    Json(json!({
        "success": true,
        "message": "Cline settings applied successfully!",
        "configPath": path.to_string_lossy(),
    }))
    .into_response()
}

fn cline_delete() -> Response {
    let path = cline_state_path();
    let Some(mut gs) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No settings file to reset" }))
            .into_response();
    };
    if cline_has_5router(&gs) {
        if let Some(obj) = gs.as_object_mut() {
            obj.shift_remove("openAiBaseUrl");
            obj.shift_remove("openAiModelId");
            obj.shift_remove("planModeOpenAiModelId");
            obj.insert("actModeApiProvider".into(), json!("cline"));
            obj.insert("planModeApiProvider".into(), json!("cline"));
        }
        if let Err(_e) = write_json(&path, &gs) {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset cline settings",
            );
        }
    }
    let spath = cline_secrets_path();
    if let Some(mut secrets) = read_json(&spath) {
        if let Some(obj) = secrets.as_object_mut() {
            obj.shift_remove("openAiApiKey");
        }
        if let Err(_e) = write_json(&spath, &secrets) {
            return err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset cline settings",
            );
        }
    }
    Json(json!({ "success": true, "message": "5Router settings removed from Cline" }))
        .into_response()
}

// --------------------------------------------------------------------- kilo

fn kilo_has_5router(auth: &Value) -> bool {
    for key in ["openai-compatible", LEGACY_PROVIDER_KEY] {
        let Some(entry) = auth.get(key) else { continue };
        let base = entry
            .get("baseUrl")
            .or_else(|| entry.get("baseURL"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        if base.contains("localhost")
            || base.contains("127.0.0.1")
            || base.contains("60606")
            || base.contains("5router")
            || base.contains("20128")
            || base.contains("9router")
        {
            return true;
        }
    }
    false
}

fn kilo_get() -> Value {
    let path = kilo_path();
    if !installed("kilo", &path) {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Kilo Code CLI is not installed",
        });
    }
    let auth = read_json(&path).unwrap_or_else(|| json!({}));
    let keys: Vec<String> = auth
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    json!({
        "installed": true,
        "settings": { "auth": keys },
        "has5Router": kilo_has_5router(&auth),
        "authPath": path.to_string_lossy(),
    })
}

fn kilo_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let model = str_of(body, "model").trim();
    let caller = body.get("apiKey").and_then(Value::as_str);
    if base.is_empty() || model.is_empty() || caller.map(str::trim).unwrap_or("").is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "baseUrl, apiKey and model are required",
        );
    }
    let key = resolve_cli_api_key(&state.db, caller);
    let path = kilo_path();
    let mut auth = read_json(&path).unwrap_or_else(|| json!({}));
    if !auth.is_object() {
        auth = json!({});
    }
    auth["openai-compatible"] = json!({
        "type": "api-key",
        "apiKey": key,
        "baseUrl": with_v1(base),
        "model": model,
    });
    if let Err(_e) = write_json(&path, &auth) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update kilo settings",
        );
    }
    // Best effort: the VS Code extension's own settings.
    let vs = kilo_vscode_path();
    if let Some(mut settings) = read_json(&vs) {
        settings["kilocode.customProvider"] = json!({
            "name": "5Router",
            "baseURL": with_v1(base),
            "apiKey": key,
        });
        settings["kilocode.defaultModel"] = json!(model);
        let _ = write_json(&vs, &settings);
    }
    Json(json!({
        "success": true,
        "message": "Kilo Code settings applied successfully!",
        "configPath": path.to_string_lossy(),
    }))
    .into_response()
}

fn kilo_delete() -> Response {
    let path = kilo_path();
    let Some(mut auth) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No settings file to reset" }))
            .into_response();
    };
    if let Some(obj) = auth.as_object_mut() {
        obj.shift_remove("openai-compatible");
        obj.shift_remove(LEGACY_PROVIDER_KEY);
    }
    if let Err(_e) = write_json(&path, &auth) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset kilo settings",
        );
    }
    let vs = kilo_vscode_path();
    if let Some(mut settings) = read_json(&vs) {
        if let Some(obj) = settings.as_object_mut() {
            obj.shift_remove("kilocode.customProvider");
            obj.shift_remove("kilocode.defaultModel");
        }
        let _ = write_json(&vs, &settings);
    }
    Json(json!({ "success": true, "message": "5Router settings removed from Kilo Code" }))
        .into_response()
}

// -------------------------------------------------------------------- droid

const DROID_ID_PREFIX: &str = "custom:5Router";
const DROID_LEGACY_ID_PREFIX: &str = "custom:9Router";

fn droid_is_ours(id: &str) -> bool {
    id.starts_with(DROID_ID_PREFIX) || id.starts_with(DROID_LEGACY_ID_PREFIX)
}

fn droid_get() -> Value {
    let path = droid_path();
    if !installed("droid", &path) {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Factory Droid CLI is not installed",
        });
    }
    let settings = read_json(&path).unwrap_or_else(|| json!({}));
    let has = settings
        .get("customModels")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter().any(|m| {
                m.get("id")
                    .and_then(Value::as_str)
                    .map(droid_is_ours)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    json!({
        "installed": true,
        "settings": settings,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn droid_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let models: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let models = if models.is_empty() {
        let single = str_of(body, "model");
        if single.is_empty() {
            Vec::new()
        } else {
            vec![single.to_string()]
        }
    } else {
        models
    };
    if base.is_empty() || models.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "baseUrl and at least one model are required",
        );
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let key = if key.is_empty() {
        "your_api_key".to_string()
    } else {
        key
    };
    let path = droid_path();
    let mut settings = read_json(&path).unwrap_or_else(|| json!({}));
    if !settings.is_object() {
        settings = json!({});
    }
    let mut entries: Vec<Value> = models
        .iter()
        .enumerate()
        .map(|(i, m)| {
            json!({
                "model": m,
                "id": format!("custom:5Router-{i}"),
                "index": i,
                "baseUrl": with_v1(base),
                "apiKey": key,
                "displayName": m,
                "maxOutputTokens": 131072,
                "noImageSupport": false,
                "provider": "openai",
            })
        })
        .collect();
    let active = body.get("activeModel").and_then(Value::as_str);
    let default_index: i64 = match active {
        Some("") => -1,
        Some(a) => models
            .iter()
            .position(|m| m == a)
            .map(|i| i as i64)
            .unwrap_or(0),
        None => 0,
    };
    if default_index >= 0 {
        let idx = default_index as usize;
        let promoted = entries.remove(idx);
        let mut promoted = promoted;
        promoted["index"] = json!(0);
        entries.insert(0, promoted);
        for (i, e) in entries.iter_mut().enumerate() {
            e["index"] = json!(i);
        }
    }
    let kept: Vec<Value> = settings
        .get("customModels")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|m| {
                    !m.get("id")
                        .and_then(Value::as_str)
                        .map(droid_is_ours)
                        .unwrap_or(false)
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut merged = entries;
    merged.extend(kept);
    settings["customModels"] = Value::Array(merged);
    match write_json(&path, &settings) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Factory Droid settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update droid settings",
        ),
    }
}

fn droid_delete() -> Response {
    let path = droid_path();
    let Some(mut settings) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No settings file to reset" }))
            .into_response();
    };
    if let Some(list) = settings
        .get_mut("customModels")
        .and_then(Value::as_array_mut)
    {
        list.retain(|m| {
            !m.get("id")
                .and_then(Value::as_str)
                .map(droid_is_ours)
                .unwrap_or(false)
        });
        if list.is_empty() {
            settings
                .as_object_mut()
                .map(|o| o.shift_remove("customModels"));
        }
    }
    match write_json(&path, &settings) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "5Router settings removed successfully" }))
                .into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset droid settings",
        ),
    }
}

// ----------------------------------------------------------------- openclaw

fn resolve_agent_model(model: Option<&Value>) -> String {
    match model {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(o)) => o
            .get("primary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

const OPENCLAW_PREFIX: &str = "5router/";
const OPENCLAW_LEGACY_PREFIX: &str = "9router/";

fn openclaw_get() -> Value {
    let path = openclaw_path();
    if !installed("openclaw", &path) {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "agents": [],
            "has5Router": false,
            "message": "Open Claw CLI is not installed",
        });
    }
    let settings = read_json(&path).unwrap_or_else(|| json!({}));
    let mut agents = Vec::new();
    if let Some(list) = settings.pointer("/agents/list").and_then(Value::as_array) {
        for agent in list {
            let mut agent = agent.clone();
            let model = resolve_agent_model(agent.get("model"));
            if let Some(obj) = agent.as_object_mut() {
                obj.insert("model".into(), json!(model));
            }
            if let Some(dir) = agent.get("agentDir").and_then(Value::as_str) {
                let mpath = Path::new(dir).join("models.json");
                let current = read_json(&mpath)
                    .and_then(|d| {
                        d.pointer("/providers/5router/models/0/id")
                            .or_else(|| d.pointer("/providers/9router/models/0/id"))
                            .and_then(Value::as_str)
                            .map(String::from)
                    })
                    .map(Value::String)
                    .unwrap_or(Value::Null);
                if let Some(obj) = agent.as_object_mut() {
                    obj.insert("currentModel".into(), current);
                }
            }
            agents.push(agent);
        }
    }
    let has = settings
        .pointer("/models/providers")
        .is_some_and(|p| p.get(PROVIDER_KEY).is_some() || p.get(LEGACY_PROVIDER_KEY).is_some());
    json!({
        "installed": true,
        "settings": settings,
        "agents": agents,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn write_agent_models(dir: &str, model: &str, base: &str, key: &str, api_key_placeholder: bool) {
    let mpath = Path::new(dir).join("models.json");
    let mut data = read_json(&mpath).unwrap_or_else(|| json!({}));
    if !data.is_object() {
        data = json!({});
    }
    let (providers, api_key) = if api_key_placeholder {
        (&mut data["models"]["providers"], "your_api_key".to_string())
    } else {
        (&mut data["providers"], key.to_string())
    };
    providers[PROVIDER_KEY] = json!({
        "baseUrl": base,
        "apiKey": api_key,
        "api": "openai-completions",
        "models": [{ "id": model, "name": model.rsplit('/').next().unwrap_or(model) }],
    });
    let _ = write_json(&mpath, &data);
}

fn openclaw_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let model = str_of(body, "model").trim();
    if base.is_empty() || model.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and model are required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let base = with_v1(base);
    let agent_models = body
        .get("agentModels")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let path = openclaw_path();
    let mut settings = read_json(&path).unwrap_or_else(|| json!({}));
    if !settings.is_object() {
        settings = json!({});
    }
    settings["agents"]["defaults"]["model"] = json!({ "primary": "" });
    if !settings
        .pointer("/agents/defaults/models")
        .is_some_and(Value::is_object)
    {
        settings["agents"]["defaults"]["models"] = json!({});
    }
    if !settings
        .pointer("/models/providers")
        .is_some_and(Value::is_object)
    {
        settings["models"]["providers"] = json!({});
    }
    let full = format!("{OPENCLAW_PREFIX}{model}");
    if let Some(map) = settings
        .pointer_mut("/agents/defaults/models")
        .and_then(Value::as_object_mut)
    {
        let stale: Vec<String> = map
            .keys()
            .filter(|k| k.starts_with(OPENCLAW_PREFIX) || k.starts_with(OPENCLAW_LEGACY_PREFIX))
            .cloned()
            .collect();
        for k in stale {
            map.shift_remove(&k);
        }
    }
    settings["agents"]["defaults"]["model"] = json!({ "primary": full });
    let mut all_ids: Vec<String> = vec![model.to_string()];
    for v in agent_models.values() {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
            if !all_ids.iter().any(|m| m == s) {
                all_ids.push(s.to_string());
            }
        }
    }
    for m in &all_ids {
        settings["agents"]["defaults"]["models"][format!("{OPENCLAW_PREFIX}{m}")] = json!({});
    }
    if let Some(list) = settings
        .pointer_mut("/agents/list")
        .and_then(Value::as_array_mut)
    {
        for agent in list.iter_mut() {
            if resolve_agent_model(agent.get("model")).starts_with(OPENCLAW_PREFIX)
                || resolve_agent_model(agent.get("model")).starts_with(OPENCLAW_LEGACY_PREFIX)
            {
                agent.as_object_mut().map(|o| o.shift_remove("model"));
            }
        }
    }
    let models: Vec<Value> = all_ids
        .iter()
        .map(|m| json!({ "id": m, "name": m.rsplit('/').next().unwrap_or(m) }))
        .collect();
    settings["models"]["providers"][PROVIDER_KEY] = json!({
        "baseUrl": base,
        "apiKey": if key.is_empty() { "your_api_key".to_string() } else { key.clone() },
        "api": "openai-completions",
        "models": models,
    });
    if let Some(list) = settings
        .pointer_mut("/agents/list")
        .and_then(Value::as_array_mut)
    {
        for agent in list.iter_mut() {
            let id = agent
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if let Some(m) = agent_models.get(&id).and_then(Value::as_str) {
                agent["model"] = json!(format!("{OPENCLAW_PREFIX}{m}"));
            }
        }
    }
    let agent_dirs: Vec<(String, String)> = settings
        .pointer("/agents/list")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let id = a.get("id").and_then(Value::as_str)?;
                    let dir = a.get("agentDir").and_then(Value::as_str)?;
                    let model = agent_models
                        .get(id)
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| str_of(body, "model"));
                    Some((dir.to_string(), model.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    match write_json(&path, &settings) {
        Ok(()) => {
            for (dir, m) in agent_dirs {
                write_agent_models(&dir, &m, &base, &key, false);
            }
            Json(json!({
                "success": true,
                "message": "Open Claw settings applied successfully!",
                "configPath": path.to_string_lossy(),
            }))
            .into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update openclaw settings",
        ),
    }
}

fn openclaw_delete() -> Response {
    let path = openclaw_path();
    let Some(mut settings) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No settings file to reset" }))
            .into_response();
    };
    let mut touched = false;
    if let Some(providers) = settings
        .pointer_mut("/models/providers")
        .and_then(Value::as_object_mut)
    {
        touched |= remove_provider_key(providers);
        if providers.is_empty() {
            if let Some(models) = settings.get_mut("models").and_then(Value::as_object_mut) {
                models.shift_remove("providers");
            }
        }
    }
    if let Some(map) = settings
        .pointer_mut("/agents/defaults/models")
        .and_then(Value::as_object_mut)
    {
        let stale: Vec<String> = map
            .keys()
            .filter(|k| k.starts_with(OPENCLAW_PREFIX) || k.starts_with(OPENCLAW_LEGACY_PREFIX))
            .cloned()
            .collect();
        if !stale.is_empty() {
            touched = true;
            for k in stale {
                map.shift_remove(&k);
            }
        }
    }
    if settings
        .pointer("/agents/defaults/models")
        .is_some_and(|v| v.as_object().is_some_and(|o| o.is_empty()))
    {
        if let Some(defaults) = settings
            .get_mut("agents")
            .and_then(|a| a.get_mut("defaults"))
            .and_then(Value::as_object_mut)
        {
            defaults.shift_remove("models");
        }
    }
    let primary = settings
        .pointer("/agents/defaults/model/primary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if primary.starts_with(OPENCLAW_PREFIX) || primary.starts_with(OPENCLAW_LEGACY_PREFIX) {
        touched = true;
        if let Some(model) = settings
            .pointer_mut("/agents/defaults/model")
            .and_then(Value::as_object_mut)
        {
            model.shift_remove("primary");
        }
    }
    if !touched {
        return Json(json!({
            "success": true,
            "message": "No 5Router settings to remove",
        }))
        .into_response();
    }
    match write_json(&path, &settings) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "5Router settings removed successfully" }))
                .into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset openclaw settings",
        ),
    }
}

// -------------------------------------------------------------------- crush

fn crush_get() -> Value {
    let path = crush_path();
    if !installed("crush", &path) {
        return json!({ "installed": false, "config": Value::Null, "has5Router": false, "message": "Crush CLI is not installed" });
    }
    let config = read_json(&path).unwrap_or_else(|| json!({}));
    let has = config
        .pointer("/providers/5router/base_url")
        .or_else(|| config.pointer("/providers/9router/base_url"))
        .is_some()
        || config
            .pointer("/providers")
            .and_then(Value::as_object)
            .map(|p| {
                p.values().any(|v| {
                    v.get("base_url")
                        .and_then(Value::as_str)
                        .map(|b| b.contains("60606") || b.contains("20128"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
    json!({
        "installed": true,
        "config": config,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn crush_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    if base.is_empty() {
        return err_json_msg(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("provider/model-id");
    let path = crush_path();
    let mut config = read_json(&path).unwrap_or_else(|| json!({}));
    if !config.is_object() {
        config = json!({});
    }
    config["providers"][PROVIDER_KEY] =
        default_json_entry(JsonShape::ProvidersCrush, base, &key, model);
    match write_json(&path, &config) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Crush settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn crush_delete() -> Response {
    let path = crush_path();
    let Some(mut config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut removed = false;
    if let Some(providers) = config.get_mut("providers").and_then(Value::as_object_mut) {
        removed = remove_provider_key(providers);
        if providers.is_empty() {
            config.as_object_mut().map(|o| o.shift_remove("providers"));
        }
    }
    if !removed {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    }
    match write_json(&path, &config) {
        Ok(()) => Json(json!({ "success": true, "message": "5Router removed from Crush" }))
            .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

// -------------------------------------------------------------------- smelt

fn smelt_get() -> Value {
    let path = smelt_path();
    if !installed("smelt", &path) {
        return json!({ "installed": false, "config": Value::Null, "has5Router": false, "message": "Smelt CLI is not installed" });
    }
    let config = read_json(&path).unwrap_or_else(|| json!({}));
    let base = config.get("baseUrl").and_then(Value::as_str).unwrap_or("");
    let has = config.get("_managedBy").and_then(Value::as_str) == Some("5router")
        || config.get("_managedBy").and_then(Value::as_str) == Some("9router")
        || (base.contains("60606") || base.contains("20128"));
    json!({
        "installed": true,
        "config": config,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn smelt_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    if base.is_empty() {
        return err_json_msg(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let path = smelt_path();
    let mut existing = read_json(&path).unwrap_or_else(|| json!({}));
    if !existing.is_object() {
        existing = json!({});
    }
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(String::from)
        .or_else(|| {
            existing
                .get("model")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| "provider/model-id".to_string());
    existing["baseUrl"] = json!(with_v1(base));
    existing["apiKey"] = json!(key);
    existing["model"] = json!(model);
    existing["_managedBy"] = json!("5router");
    match write_json(&path, &existing) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Smelt settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn smelt_delete() -> Response {
    let path = smelt_path();
    let Some(mut existing) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    if let Some(obj) = existing.as_object_mut() {
        for key in ["baseUrl", "apiKey", "model", "_managedBy"] {
            obj.shift_remove(key);
        }
    }
    if existing.as_object().is_some_and(|o| o.is_empty()) {
        let _ = std::fs::remove_file(&path);
        return Json(json!({ "success": true, "message": "Smelt 5Router settings removed" }))
            .into_response();
    }
    match write_json(&path, &existing) {
        Ok(()) => Json(json!({ "success": true, "message": "Smelt 5Router settings removed" }))
            .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

// ------------------------------------------------------------------ copilot

fn copilot_get() -> Value {
    let path = copilot_path();
    let config = read_json(&path).unwrap_or_else(|| json!([]));
    let list = config.as_array().cloned().unwrap_or_default();
    let entry = list
        .iter()
        .find(|e| {
            let n = e.get("name").and_then(Value::as_str).unwrap_or("");
            n == "5Router" || n == "9Router"
        })
        .cloned();
    json!({
        "installed": true,
        "config": config,
        "has5Router": entry.is_some(),
        "configPath": path.to_string_lossy(),
        "currentModel": entry.as_ref().and_then(|e| e.pointer("/models/0/id")).cloned().unwrap_or(Value::Null),
        "currentUrl": entry.as_ref().and_then(|e| e.pointer("/models/0/url")).cloned().unwrap_or(Value::Null),
    })
}

fn copilot_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let models: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if base.is_empty() || models.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and models are required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let endpoint = format!("{base}/chat/completions#models.ai.azure.com");
    let entry = json!({
        "name": "5Router",
        "vendor": "azure",
        "apiKey": key,
        "models": models.iter().map(|id| json!({
            "id": id,
            "name": id,
            "url": endpoint,
            "toolCalling": true,
            "vision": false,
            "maxInputTokens": 128000,
            "maxOutputTokens": 16000,
        })).collect::<Vec<Value>>(),
    });
    let path = copilot_path();
    let mut list = read_json(&path)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let pos = list.iter().position(|e| {
        let n = e.get("name").and_then(Value::as_str).unwrap_or("");
        n == "5Router" || n == "9Router"
    });
    match pos {
        Some(i) => list[i] = entry,
        None => list.push(entry),
    }
    match write_json(&path, &Value::Array(list)) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Copilot settings applied! Reload VS Code to take effect.",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update copilot settings",
        ),
    }
}

fn copilot_delete() -> Response {
    let path = copilot_path();
    let Some(config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut list = config.as_array().cloned().unwrap_or_default();
    list.retain(|e| {
        let n = e.get("name").and_then(Value::as_str).unwrap_or("");
        n != "5Router" && n != "9Router"
    });
    match write_json(&path, &Value::Array(list)) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "5Router removed from Copilot config" }))
                .into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset copilot settings",
        ),
    }
}

// -------------------------------------------------------------------- devin

fn devin_candidates() -> Vec<PathBuf> {
    if cfg!(windows) {
        let local = std::env::var("LOCALAPPDATA").map(PathBuf::from).ok();
        let mut out = Vec::new();
        if let Some(l) = local {
            out.push(l.join("devin").join("cli").join("bin").join("devin.exe"));
            out.push(l.join("Programs").join("devin").join("devin.exe"));
        }
        out.push(home().join(".local").join("bin").join("devin.exe"));
        out.push(home().join("scoop").join("shims").join("devin.exe"));
        out
    } else {
        [
            ".local/share/devin/bin/devin",
            ".devin/bin/devin",
            ".local/bin/devin",
            "/opt/homebrew/bin/devin",
            "/usr/local/bin/devin",
            "/usr/bin/devin",
        ]
        .iter()
        .map(|p| home().join(p))
        .collect()
    }
}

fn devin_resolve() -> Option<(String, &'static str)> {
    let bin = if cfg!(windows) { "devin.exe" } else { "devin" };
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            let p = Path::new(dir).join(bin);
            if !dir.is_empty() && p.is_file() {
                return Some((p.to_string_lossy().into_owned(), "path"));
            }
        }
    }
    devin_candidates()
        .into_iter()
        .find(|p| p.is_file())
        .map(|p| (p.to_string_lossy().into_owned(), "path"))
}

fn devin_get() -> Value {
    match devin_resolve() {
        None => json!({
            "installed": false,
            "message": "Devin CLI is not installed. Install it from https://cli.devin.ai and run `devin auth login`.",
            "installUrl": "https://cli.devin.ai",
        }),
        Some((path, source)) => {
            let version = std::process::Command::new(&path)
                .arg("--version")
                .output()
                .ok()
                .and_then(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .next()
                        .map(|l| l.trim().to_string())
                })
                .filter(|v| !v.is_empty());
            json!({
                "installed": true,
                "source": source,
                "version": version.unwrap_or_default(),
                "message": "Devin CLI detected. Make sure `devin auth login` has been run.",
            })
        }
    }
}

// ------------------------------------------------------- generic JSON tools

/// The one JSON shape with a bespoke entry: crush's `providers.5router`.
#[derive(Clone, Copy)]
enum JsonShape {
    ProvidersCrush,
}

fn default_json_entry(shape: JsonShape, base: &str, api_key: &str, model: &str) -> Value {
    match shape {
        JsonShape::ProvidersCrush => json!({
            "type": "openai-compat",
            "base_url": with_v1(base),
            "api_key": api_key,
            "models": [{ "id": model, "name": model, "context_window": 128000 }],
        }),
    }
}

// ------------------------------------------------------------------ the table

/// One CLI tool the dashboard can configure.
pub struct ToolDef {
    pub id: &'static str,
    pub bin: &'static str,
    pub config: fn() -> PathBuf,
}

fn kilo_path() -> PathBuf {
    home()
        .join(".local")
        .join("share")
        .join("kilo")
        .join("auth.json")
}
/// Best-effort VS Code user settings the source also mirrors into.
fn kilo_vscode_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        home()
            .join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("settings.json")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| {
            home()
                .join("AppData")
                .join("Roaming")
                .to_string_lossy()
                .into_owned()
        }))
        .join("Code")
        .join("User")
        .join("settings.json")
    } else {
        xdg_config().join("Code").join("User").join("settings.json")
    }
}
fn cline_data_dir() -> PathBuf {
    home().join(".cline").join("data")
}
fn cline_state_path() -> PathBuf {
    cline_data_dir().join("globalState.json")
}
fn cline_secrets_path() -> PathBuf {
    cline_data_dir().join("secrets.json")
}
fn droid_path() -> PathBuf {
    home().join(".factory").join("settings.json")
}
fn openclaw_path() -> PathBuf {
    home().join(".openclaw").join("openclaw.json")
}
fn crush_path() -> PathBuf {
    xdg_config().join("crush").join("crush.json")
}
fn smelt_path() -> PathBuf {
    home().join(".smelt").join("config.json")
}
fn forge_path() -> PathBuf {
    home().join(".forge").join("config.toml")
}
fn codewhale_path() -> PathBuf {
    home().join(".codewhale").join("config.toml")
}
fn jcode_path() -> PathBuf {
    home().join(".jcode").join("config.toml")
}
/// `$XDG_CONFIG_HOME|~/.config/jcode/provider-5router.env`.
fn jcode_env_path() -> PathBuf {
    xdg_config().join("jcode").join("provider-5router.env")
}
fn pi_agent_path() -> PathBuf {
    home().join(".pi").join("agent").join("models.json")
}
fn pi_root_path() -> PathBuf {
    home().join(".pi").join("models.json")
}
/// `resolveModelsJsonPath()`: the agent file if present, else the root file if
/// present, else the agent path (the one a write creates).
fn pi_path() -> PathBuf {
    let agent = pi_agent_path();
    if agent.exists() {
        return agent;
    }
    let root = pi_root_path();
    if root.exists() {
        return root;
    }
    agent
}
fn omp_agent_dir() -> PathBuf {
    home().join(".omp").join("agent")
}
fn omp_path() -> PathBuf {
    omp_agent_dir().join("models.yml")
}
fn deepseek_path() -> PathBuf {
    home().join(".deepseek").join("config.toml")
}
fn grok_path() -> PathBuf {
    home().join(".grok").join("config.toml")
}
/// Devin is detected, never written; this is its install root.
fn devin_path() -> PathBuf {
    home().join(".devin")
}
fn copilot_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        home()
            .join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else if cfg!(windows) {
        PathBuf::from(std::env::var("APPDATA").unwrap_or_else(|_| {
            home()
                .join("AppData")
                .join("Roaming")
                .to_string_lossy()
                .into_owned()
        }))
        .join("Code")
        .join("User")
        .join("chatLanguageModels.json")
    } else {
        xdg_config()
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    }
}
fn hermes_path() -> PathBuf {
    home().join(".hermes").join("config.yaml")
}
/// Cowork writes into the Claude Desktop 3p config root.
fn cowork_roots() -> Vec<PathBuf> {
    if cfg!(windows) {
        let mut out = Vec::new();
        for var in ["LOCALAPPDATA", "APPDATA"] {
            if let Ok(base) = std::env::var(var) {
                for name in ["Claude-3p", "Claude"] {
                    out.push(PathBuf::from(&base).join(name));
                }
            }
        }
        out
    } else if cfg!(target_os = "macos") {
        ["Claude-3p", "Claude"]
            .iter()
            .map(|n| home().join("Library").join("Application Support").join(n))
            .collect()
    } else {
        ["Claude-3p", "Claude"]
            .iter()
            .map(|n| xdg_config().join(n))
            .collect()
    }
}
fn cowork_path() -> PathBuf {
    cowork_roots()
        .into_iter()
        .next()
        .unwrap_or_else(|| home().join(".config").join("Claude-3p"))
        .join("config.json")
}

pub const TOOLS: &[ToolDef] = &[
    ToolDef {
        id: "claude",
        bin: "claude",
        config: claude_settings_path,
    },
    ToolDef {
        id: "codex",
        bin: "codex",
        config: codex_config_path,
    },
    ToolDef {
        id: "opencode",
        bin: "opencode",
        config: opencode_path,
    },
    ToolDef {
        id: "cline",
        bin: "cline",
        config: cline_state_path,
    },
    ToolDef {
        id: "kilo",
        bin: "kilo",
        config: kilo_path,
    },
    ToolDef {
        id: "droid",
        bin: "droid",
        config: droid_path,
    },
    ToolDef {
        id: "openclaw",
        bin: "openclaw",
        config: openclaw_path,
    },
    ToolDef {
        id: "crush",
        bin: "crush",
        config: crush_path,
    },
    ToolDef {
        id: "smelt",
        bin: "smelt",
        config: smelt_path,
    },
    ToolDef {
        id: "forge",
        bin: "forge",
        config: forge_path,
    },
    ToolDef {
        id: "codewhale",
        bin: "codewhale",
        config: codewhale_path,
    },
    ToolDef {
        id: "jcode",
        bin: "jcode",
        config: jcode_path,
    },
    ToolDef {
        id: "pi",
        bin: "pi",
        config: pi_path,
    },
    ToolDef {
        id: "omp",
        bin: "omp",
        config: omp_path,
    },
    ToolDef {
        id: "deepseek-tui",
        bin: "deepseek",
        config: deepseek_path,
    },
    ToolDef {
        id: "grok-build",
        bin: "grok",
        config: grok_path,
    },
    ToolDef {
        id: "devin",
        bin: "devin",
        config: devin_path,
    },
    ToolDef {
        id: "copilot",
        bin: "code",
        config: copilot_path,
    },
    ToolDef {
        id: "hermes",
        bin: "hermes",
        config: hermes_path,
    },
    ToolDef {
        id: "cowork",
        bin: "cowork",
        config: cowork_path,
    },
];

pub fn find_tool(id: &str) -> Option<&'static ToolDef> {
    TOOLS.iter().find(|t| t.id == id)
}

/// `cli-tools/<tool>-settings` are literal paths in the source, not one
/// parameterised route: axum 0.8 cannot match `{tool}-settings` (a capture must
/// be a whole segment), and a per-tool path keeps the route table greppable.
pub fn router(state: Arc<AppState>) -> Router<Arc<AppState>> {
    let mut router = Router::new().route("/api/cli-tools/all-statuses", get(all_statuses));
    for tool in TOOLS {
        let path = format!("/api/cli-tools/{}-settings", tool.id);
        let id = tool.id;
        let s1 = state.clone();
        let s2 = state.clone();
        router = router.route(
            &path,
            get(move |Query(q): Query<ProfileQuery>| async move {
                tool_get(State(s1), AxumPath(id.to_string()), Query(q)).await
            })
            .post(
                move |Query(q): Query<ProfileQuery>, body: Bytes| async move {
                    tool_post(State(s2), AxumPath(id.to_string()), Query(q), body).await
                },
            )
            .delete(move |Query(q): Query<ProfileQuery>| async move {
                tool_delete(AxumPath(id.to_string()), Query(q)).await
            })
            .patch(move |body: Bytes| async move {
                tool_patch(AxumPath(id.to_string()), body).await
            }),
        );
    }
    router
}

pub fn codex_profiles_router() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/cli-tools/codex-profiles",
        get(codex_profiles_get)
            .post(codex_profiles_post)
            .delete(codex_profiles_delete),
    )
}

pub fn hermes_profiles_router() -> Router<Arc<AppState>> {
    Router::new().route("/api/cli-tools/hermes-profiles", get(hermes_profiles_get))
}

pub fn cowork_router() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/cli-tools/cowork-mcp-registry",
            get(cowork_registry).post(|State(s): State<Arc<AppState>>| async move {
                cowork_registry_impl(false, &s.http).await
            }),
        )
        .route("/api/cli-tools/cowork-mcp-tools", post(cowork_tools))
}

/// `all-statuses/route.js`'s `STATUS_GETTERS` — a subset of [`TOOLS`]: copilot
/// has a settings route but no status getter, so it is absent from the batch.
const STATUS_TOOL_IDS: &[&str] = &[
    "claude",
    "codex",
    "opencode",
    "droid",
    "openclaw",
    "hermes",
    "cowork",
    "cline",
    "kilo",
    "deepseek-tui",
    "jcode",
    "grok-build",
    "devin",
    "pi",
    "omp",
    "crush",
    "forge",
    "smelt",
    "codewhale",
];

async fn all_statuses() -> Response {
    let mut out = Map::new();
    for tool in TOOLS.iter().filter(|t| STATUS_TOOL_IDS.contains(&t.id)) {
        out.insert(tool.id.to_string(), tool_status(tool));
    }
    Json(Value::Object(out)).into_response()
}

pub fn tool_status(tool: &ToolDef) -> Value {
    match tool.id {
        "claude" => claude_get(),
        "codex" => codex_get(),
        "opencode" => opencode_get(),
        "cline" => cline_get(),
        "kilo" => kilo_get(),
        "droid" => droid_get(),
        "openclaw" => openclaw_get(),
        "crush" => crush_get(),
        "smelt" => smelt_get(),
        "forge" => toml_tool_get(tool.id, forge_path(), "ForgeCode CLI"),
        "codewhale" => toml_tool_get(tool.id, codewhale_path(), "CodeWhale CLI"),
        "jcode" => jcode_get(),
        "pi" => pi_get(),
        "omp" => omp_get(),
        "deepseek-tui" => deepseek_get(),
        "grok-build" => grok_get(),
        "devin" => devin_get(),
        "copilot" => copilot_get(),
        "hermes" => hermes_get(None),
        "cowork" => cowork_get(),
        other => {
            // A tool with no dedicated reader: report the raw file and marker.
            let path = (tool.config)();
            let is_installed = installed(tool.bin, &path);
            let config = read_text(&path).or_else(|| read_json(&path).map(|v| v.to_string()));
            json!({
                "installed": is_installed,
                "config": config,
                "has5Router": config.as_deref().map(has_5router_marker).unwrap_or(false),
                "configPath": path.to_string_lossy(),
                "_tool": other,
            })
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct ProfileQuery {
    profile: Option<String>,
    model: Option<String>,
}

async fn tool_get(
    State(state): State<Arc<AppState>>,
    AxumPath(tool): AxumPath<String>,
    Query(q): Query<ProfileQuery>,
) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    let _ = &state;
    if def.id == "hermes" {
        let body = hermes_get(q.profile.as_deref());
        return match body.get("error").and_then(Value::as_str) {
            Some(message) if message.starts_with("Invalid Hermes profile name") => {
                err_json(StatusCode::BAD_REQUEST, message)
            }
            Some(message) => err_json(StatusCode::NOT_FOUND, message),
            None => Json(body).into_response(),
        };
    }
    Json(tool_status(def)).into_response()
}

/// Write 5Router into the tool's own config. Per-tool shapes mirror the source
/// route one-for-one; anything the source supports is handled here rather than
/// answering 501.
async fn tool_post(
    State(state): State<Arc<AppState>>,
    AxumPath(tool): AxumPath<String>,
    Query(q): Query<ProfileQuery>,
    body: Bytes,
) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let profile = body
        .get("profile")
        .and_then(Value::as_str)
        .map(String::from)
        .or(q.profile);
    match def.id {
        "claude" => claude_post(&body),
        "codex" => codex_post(&body),
        "opencode" => opencode_post(&body),
        "cline" => cline_post(&state, &body),
        "kilo" => kilo_post(&state, &body),
        "droid" => droid_post(&state, &body),
        "openclaw" => openclaw_post(&state, &body),
        "crush" => crush_post(&state, &body),
        "smelt" => smelt_post(&state, &body),
        "copilot" => copilot_post(&state, &body),
        "forge" => toml_tool_post(
            &state,
            &body,
            forge_path(),
            "# Forge config — managed by 5Router\n\n",
            "ForgeCode settings applied successfully!",
        ),
        "codewhale" => toml_tool_post(
            &state,
            &body,
            codewhale_path(),
            "# CodeWhale config — managed by 5Router\n\n",
            "CodeWhale settings applied successfully!",
        ),
        "jcode" => jcode_post(&state, &body),
        "pi" => pi_post(&state, &body),
        "omp" => omp_post(&state, &body),
        "deepseek-tui" => deepseek_post(&state, &body),
        "grok-build" => grok_post(&state, &body),
        "devin" => err_json(
            StatusCode::METHOD_NOT_ALLOWED,
            "Devin CLI is detected, not configured",
        ),
        "hermes" => hermes_post(&state, &body, profile.as_deref()),
        "cowork" => cowork_post(&state, &body),
        _ => err_json(StatusCode::NOT_FOUND, "Unknown CLI tool"),
    }
}

async fn tool_patch(AxumPath(tool): AxumPath<String>, body: Bytes) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    match def.id {
        "opencode" => opencode_patch(&body),
        _ => err_json(StatusCode::METHOD_NOT_ALLOWED, "PATCH is not supported"),
    }
}

async fn tool_delete(AxumPath(tool): AxumPath<String>, Query(q): Query<ProfileQuery>) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    match def.id {
        "claude" => claude_delete(),
        "codex" => codex_delete(),
        "opencode" => opencode_delete(q.model.as_deref()),
        "cline" => cline_delete(),
        "kilo" => kilo_delete(),
        "droid" => droid_delete(),
        "openclaw" => openclaw_delete(),
        "crush" => crush_delete(),
        "smelt" => smelt_delete(),
        "copilot" => copilot_delete(),
        "forge" => toml_tool_delete(forge_path(), "5Router removed from ForgeCode"),
        "codewhale" => toml_tool_delete(codewhale_path(), "5Router removed from CodeWhale"),
        "jcode" => jcode_delete(),
        "pi" => pi_delete(),
        "omp" => omp_delete(),
        "deepseek-tui" => deepseek_delete(),
        "grok-build" => grok_delete(),
        "devin" => err_json(
            StatusCode::METHOD_NOT_ALLOWED,
            "Devin CLI is detected, not configured",
        ),
        "hermes" => hermes_delete(q.profile.as_deref()),
        "cowork" => cowork_delete(),
        _ => err_json(StatusCode::NOT_FOUND, "Unknown CLI tool"),
    }
}

// --------------------------------------------------------------- TOML tools
// forge / codewhale: a real TOML document whose `[openai]` table is ours.

fn toml_read(path: &Path) -> Option<toml::Value> {
    let text = read_text(path)?;
    toml::from_str::<toml::Value>(&text).ok()
}

fn toml_to_json(v: &toml::Value) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// `parseTOML(content)` with a parse error reported as `null`, like the source.
fn toml_tool_get(id: &str, path: PathBuf, label: &str) -> Value {
    if !installed(id, &path) {
        return json!({
            "installed": false,
            "config": Value::Null,
            "has5Router": false,
            "message": format!("{label} is not installed"),
        });
    }
    let text = read_text(&path).unwrap_or_default();
    let config = toml_read(&path)
        .map(|v| toml_to_json(&v))
        .unwrap_or(Value::Null);
    let has = text.contains("managed by 5Router")
        || text.contains("managed by 9Router")
        || text.contains("localhost:60606")
        || text.contains("localhost:20128");
    json!({
        "installed": true,
        "config": config,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn toml_tool_post(
    state: &AppState,
    body: &Value,
    path: PathBuf,
    header: &str,
    message: &str,
) -> Response {
    let base = str_of(body, "baseUrl").trim();
    if base.is_empty() {
        return err_json_msg(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("provider/model-id");
    let mut doc = toml_read(&path).unwrap_or_else(|| toml::Value::Table(toml::map::Map::new()));
    if !doc.is_table() {
        doc = toml::Value::Table(toml::map::Map::new());
    }
    let mut table = toml::map::Map::new();
    table.insert("api_key".into(), toml::Value::String(key));
    table.insert("base_url".into(), toml::Value::String(with_v1(base)));
    table.insert("model".into(), toml::Value::String(model.to_string()));
    if let Some(root) = doc.as_table_mut() {
        root.insert("openai".into(), toml::Value::Table(table));
    }
    let text = format!(
        "{header}{}",
        toml::to_string_pretty(&doc).unwrap_or_default()
    );
    match write_text(&path, &text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": message,
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn toml_tool_delete(path: PathBuf, message: &str) -> Response {
    let Some(mut doc) = toml_read(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let Some(root) = doc.as_table_mut() else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    root.remove("openai");
    if root.is_empty() {
        let _ = std::fs::remove_file(&path);
    } else {
        let text = toml::to_string_pretty(&doc).unwrap_or_default();
        if let Err(e) = write_text(&path, &text) {
            return err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
        }
    }
    Json(json!({ "success": true, "message": message })).into_response()
}

// -------------------------------------------------------------------- jcode

const JCODE_ENV_KEY: &str = "JCODE_5ROUTER_API_KEY";

fn jcode_read_config() -> toml::Value {
    toml_read(&jcode_path()).unwrap_or_else(|| toml::Value::Table(toml::map::Map::new()))
}

fn jcode_has_5router(config: &toml::Value) -> bool {
    let providers = config.get("providers").and_then(toml::Value::as_table);
    let Some(providers) = providers else {
        return false;
    };
    if providers.contains_key(PROVIDER_KEY) || providers.contains_key(LEGACY_PROVIDER_KEY) {
        return true;
    }
    providers.values().any(|p| {
        p.get("base_url")
            .and_then(toml::Value::as_str)
            .map(|b| b.contains("localhost:60606") || b.contains("localhost:20128"))
            .unwrap_or(false)
    })
}

fn jcode_get() -> Value {
    let config_path = jcode_path();
    let is_installed =
        installed("jcode", &config_path) || config_path.parent().is_some_and(Path::exists);
    if !is_installed {
        return json!({
            "installed": false,
            "message": "jcode not installed. Install via: curl -fsSL https://raw.githubusercontent.com/1jehuang/jcode/master/scripts/install.sh | bash",
        });
    }
    let config = jcode_read_config();
    json!({
        "installed": true,
        "config": toml_to_json(&config),
        "has5Router": jcode_has_5router(&config),
        "configPath": config_path.to_string_lossy(),
    })
}

fn jcode_parse_env(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(v);
        out.push((k.trim().to_string(), v.to_string()));
    }
    out
}

fn jcode_write_env(value: &str) {
    let path = jcode_env_path();
    let mut pairs = read_text(&path)
        .map(|t| jcode_parse_env(&t))
        .unwrap_or_default();
    pairs.retain(|(k, _)| k != JCODE_ENV_KEY);
    pairs.push((JCODE_ENV_KEY.to_string(), value.to_string()));
    let mut text = String::from("# jcode provider environment variables\n");
    for (k, v) in pairs {
        text.push_str(&format!("{k}=\"{v}\"\n"));
    }
    let _ = write_text(&path, &text);
}

fn jcode_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let caller = body.get("apiKey").and_then(Value::as_str);
    if base.is_empty() || caller.map(str::trim).unwrap_or("").is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and apiKey are required");
    }
    let key = resolve_cli_api_key(&state.db, caller);
    let model = body
        .get("models")
        .and_then(Value::as_array)
        .and_then(|l| l.first())
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .map(String::from)
        .or_else(|| {
            body.get("model")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(String::from)
        })
        .unwrap_or_else(|| "cc/claude-opus-4-7".to_string());
    let path = jcode_path();
    let mut doc = jcode_read_config();
    if !doc.is_table() {
        doc = toml::Value::Table(toml::map::Map::new());
    }
    let mut provider = toml::map::Map::new();
    provider.insert(
        "type".into(),
        toml::Value::String("openai-compatible".into()),
    );
    provider.insert("base_url".into(), toml::Value::String(with_v1(base)));
    provider.insert("auth".into(), toml::Value::String("bearer".into()));
    provider.insert(
        "api_key_env".into(),
        toml::Value::String(JCODE_ENV_KEY.into()),
    );
    provider.insert(
        "env_file".into(),
        toml::Value::String("provider-5router.env".into()),
    );
    provider.insert("default_model".into(), toml::Value::String(model));
    provider.insert("requires_api_key".into(), toml::Value::Boolean(true));
    if let Some(root) = doc.as_table_mut() {
        match root
            .entry("providers")
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()))
        {
            toml::Value::Table(p) => {
                p.insert(PROVIDER_KEY.into(), toml::Value::Table(provider));
            }
            other => {
                *other = toml::Value::Table(toml::map::Map::new());
            }
        }
    }
    let text = toml::to_string_pretty(&doc).unwrap_or_default();
    if let Err(e) = write_text(&path, &text) {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    jcode_write_env(&key);
    Json(json!({
        "success": true,
        "message": "jcode configured successfully. Use: jcode --provider-profile 5router",
        "configPath": path.to_string_lossy(),
    }))
    .into_response()
}

fn jcode_delete() -> Response {
    let path = jcode_path();
    let Some(mut doc) = toml_read(&path) else {
        return Json(json!({ "success": true, "message": "No configuration to remove" }))
            .into_response();
    };
    let Some(providers) = doc.get_mut("providers").and_then(toml::Value::as_table_mut) else {
        return Json(json!({ "success": true, "message": "No configuration to remove" }))
            .into_response();
    };
    let mut removed = providers.remove(PROVIDER_KEY).is_some();
    removed |= providers.remove(LEGACY_PROVIDER_KEY).is_some();
    if providers.is_empty() {
        doc.as_table_mut().map(|t| t.remove("providers"));
    }
    if !removed {
        return Json(json!({ "success": true, "message": "No configuration to remove" }))
            .into_response();
    }
    let text = toml::to_string_pretty(&doc).unwrap_or_default();
    if let Err(e) = write_text(&path, &text) {
        return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    let epath = jcode_env_path();
    if let Some(t) = read_text(&epath) {
        let pairs: Vec<(String, String)> = jcode_parse_env(&t)
            .into_iter()
            .filter(|(k, _)| k != JCODE_ENV_KEY)
            .collect();
        if pairs.is_empty() {
            let _ = std::fs::remove_file(&epath);
        } else {
            let mut out = String::from("# jcode provider environment variables\n");
            for (k, v) in pairs {
                out.push_str(&format!("{k}=\"{v}\"\n"));
            }
            let _ = write_text(&epath, &out);
        }
    }
    Json(json!({ "success": true, "message": "5router configuration removed from jcode" }))
        .into_response()
}

// ----------------------------------------------------------------------- pi

fn pi_cap(v: Option<&Value>, fallback: i64, max: i64) -> i64 {
    match v.and_then(Value::as_f64) {
        Some(n) if n.is_finite() && n > 0.0 && n <= max as f64 => n as i64,
        _ => fallback,
    }
}

/// `sanitizePiModelCaps` — only `input`, `reasoning` and `thinkingLevelMap` pass.
fn sanitize_pi_model_caps(raw: &Value, out: &mut Map<String, Value>) {
    const INPUT_VALUES: [&str; 2] = ["text", "image"];
    const LEVELS: [&str; 7] = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    if let Some(input) = raw.get("input").and_then(Value::as_array) {
        let mut seen: Vec<&str> = Vec::new();
        for v in input {
            if let Some(s) = v.as_str() {
                if INPUT_VALUES.contains(&s) && !seen.contains(&s) {
                    seen.push(s);
                }
            }
        }
        if !seen.is_empty() {
            out.insert("input".into(), json!(seen));
        }
    }
    if let Some(b) = raw.get("reasoning").and_then(Value::as_bool) {
        out.insert("reasoning".into(), json!(b));
    }
    if let Some(map) = raw.get("thinkingLevelMap").and_then(Value::as_object) {
        let mut clean = Map::new();
        for level in LEVELS {
            match map.get(level) {
                Some(Value::String(s)) => {
                    clean.insert(level.into(), json!(s));
                }
                Some(Value::Null) => {
                    clean.insert(level.into(), Value::Null);
                }
                _ => {}
            }
        }
        if !clean.is_empty() {
            out.insert("thinkingLevelMap".into(), Value::Object(clean));
        }
    }
}

fn pi_get() -> Value {
    let path = pi_path();
    let is_installed = installed("pi", &path);
    if !is_installed {
        return json!({ "installed": false, "config": Value::Null, "has5Router": false, "message": "Pi CLI is not installed" });
    }
    let config = read_json(&path).unwrap_or_else(|| json!({}));
    let has = config
        .pointer("/providers/5router/baseUrl")
        .or_else(|| config.pointer("/providers/9router/baseUrl"))
        .is_some()
        || config
            .pointer("/providers")
            .and_then(Value::as_object)
            .map(|p| {
                p.values().any(|v| {
                    v.get("baseUrl")
                        .and_then(Value::as_str)
                        .map(|b| b.contains("60606") || b.contains("20128"))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
    json!({
        "installed": true,
        "config": config,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn pi_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    if base.is_empty() {
        return err_json_msg(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let path = pi_path();
    let mut config = read_json(&path).unwrap_or_else(|| json!({}));
    if !config.is_object() {
        config = json!({});
    }
    let existing_provider = config
        .pointer("/providers/5router")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut prev_models: Map<String, Value> = Map::new();
    if let Some(list) = existing_provider.get("models").and_then(Value::as_array) {
        for m in list {
            match m {
                Value::String(s) => {
                    prev_models.insert(s.clone(), json!({ "id": s }));
                }
                Value::Object(o) => {
                    if let Some(id) = o.get("id").and_then(Value::as_str) {
                        prev_models.insert(id.to_string(), m.clone());
                    }
                }
                _ => {}
            }
        }
    }
    let with_defaults = |id: &str, raw: &Value| -> Value {
        let prev = prev_models.get(id).cloned().unwrap_or_else(|| json!({}));
        let merged = match (raw.as_object(), prev.as_object()) {
            (Some(r), Some(p)) => {
                let mut out = p.clone();
                for (k, v) in r {
                    out.insert(k.clone(), v.clone());
                }
                Value::Object(out)
            }
            _ => json!({}),
        };
        let name = merged
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| !n.is_empty() && *n != id)
            .map(String::from)
            .or_else(|| prev.get("name").and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| id.to_string());
        let context_window = pi_cap(
            merged
                .get("contextWindow")
                .or_else(|| prev.get("contextWindow")),
            200000,
            2000000,
        );
        let max_tokens = pi_cap(
            merged.get("maxTokens").or_else(|| prev.get("maxTokens")),
            64000,
            200000,
        );
        let mut next = Map::new();
        next.insert("id".into(), json!(id));
        next.insert("name".into(), json!(name));
        next.insert("contextWindow".into(), json!(context_window));
        next.insert("maxTokens".into(), json!(max_tokens));
        sanitize_pi_model_caps(&merged, &mut next);
        Value::Object(next)
    };
    let mut model_list: Vec<Value> = Vec::new();
    if let Some(list) = body.get("models").and_then(Value::as_array) {
        for m in list {
            match m {
                Value::String(s) => model_list.push(with_defaults(s, &json!({}))),
                Value::Object(o) => {
                    let id = o
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("provider/model-id");
                    model_list.push(with_defaults(id, m));
                }
                _ => {}
            }
        }
    }
    if model_list.is_empty() {
        let id = body
            .get("model")
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .unwrap_or("provider/model-id");
        model_list.push(with_defaults(id, &json!({})));
    }
    let caller = body.get("apiKey").and_then(Value::as_str);
    let api_key = resolve_cli_api_key(&state.db, caller);
    let api_key = if api_key.is_empty() {
        existing_provider
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        api_key
    };
    let api = existing_provider
        .get("api")
        .and_then(Value::as_str)
        .unwrap_or("openai-completions")
        .to_string();
    let mut provider = existing_provider.as_object().cloned().unwrap_or_default();
    provider.insert("baseUrl".into(), json!(with_v1(base)));
    provider.insert("apiKey".into(), json!(api_key));
    provider.insert("api".into(), json!(api));
    provider.insert("models".into(), Value::Array(model_list));
    config["providers"][PROVIDER_KEY] = Value::Object(provider);
    match write_json(&path, &config) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Pi settings applied! Use /model in Pi to select the 5Router model.",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn pi_delete() -> Response {
    let path = pi_path();
    let Some(mut config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut removed = false;
    let mut empty = false;
    if let Some(providers) = config.get_mut("providers").and_then(Value::as_object_mut) {
        removed = remove_provider_key(providers);
        empty = providers.is_empty();
    }
    if empty {
        config.as_object_mut().map(|o| o.shift_remove("providers"));
    }
    if !removed {
        return Json(json!({ "success": true, "message": "5Router removed from Pi" }))
            .into_response();
    }
    match write_json(&path, &config) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "5Router removed from Pi" })).into_response()
        }
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

// ---------------------------------------------------------------------- omp

fn omp_get() -> Value {
    let path = omp_path();
    let is_installed = installed("omp", &path) || omp_agent_dir().join("agent.db").exists();
    if !is_installed {
        return json!({
            "installed": false,
            "config": Value::Null,
            "has5Router": false,
            "message": "Oh My Pi is not installed",
        });
    }
    let yml = read_text(&path).unwrap_or_default();
    let has = yml.contains("5router:") || yml.contains("9router:");
    json!({
        "installed": true,
        "config": yml,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn omp_block(base: &str, key: &str) -> String {
    format!(
        "  {PROVIDER_KEY}:\n    baseUrl: {base}\n    apiKey: {key}\n    api: openai-completions\n    authHeader: true\n    disableStrictTools: true\n    discovery:\n      type: proxy\n"
    )
}

fn omp_strip(yml: &str, provider: &str) -> String {
    let mut out = String::new();
    let mut skipping = false;
    for line in yml.lines() {
        let is_key = line
            .trim_start()
            .strip_prefix(provider)
            .map(|r| r.trim_start().starts_with(':'))
            .unwrap_or(false)
            && !line.starts_with(' ');
        if is_key {
            skipping = true;
            continue;
        }
        if skipping {
            if !line.trim().is_empty() && !line.starts_with(' ') {
                skipping = false;
            } else {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn omp_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    if base.is_empty() {
        return err_json_msg(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let path = omp_path();
    let yml = read_text(&path).unwrap_or_default();
    let yml = omp_strip(&yml, PROVIDER_KEY);
    let yml = omp_strip(&yml, LEGACY_PROVIDER_KEY);
    let block = omp_block(&with_v1(base), &key);
    let trimmed = yml.trim().to_string();
    let text = if trimmed.is_empty() {
        format!("providers:\n{block}\n")
    } else if trimmed.contains("providers:") {
        trimmed.replacen("providers:", &format!("providers:\n{block}"), 1) + "\n"
    } else {
        format!("{trimmed}\n\nproviders:\n{block}\n")
    };
    match write_text(&path, &text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Oh My Pi settings applied! Run 'omp' and all 5Router models appear under 5router in /model.",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn omp_delete() -> Response {
    let path = omp_path();
    let yml = read_text(&path).unwrap_or_default();
    if yml.is_empty() {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    }
    let yml = omp_strip(&yml, PROVIDER_KEY);
    let yml = omp_strip(&yml, LEGACY_PROVIDER_KEY);
    if yml.trim() == "providers:" {
        let _ = std::fs::remove_file(&path);
    } else if let Err(e) = write_text(&path, &yml) {
        return err_json_msg(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string());
    }
    Json(json!({ "success": true, "message": "5Router removed from Oh My Pi" })).into_response()
}

// ------------------------------------------------------------- deepseek-tui

fn deepseek_parse(text: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let mut section: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = Some(line[1..line.len() - 1].to_string());
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(v);
        let key = match &section {
            Some(s) => format!("{s}.{}", k.trim()),
            None => k.trim().to_string(),
        };
        out.insert(key, json!(v));
    }
    out
}

fn deepseek_get() -> Value {
    let path = deepseek_path();
    if !installed("deepseek", &path) {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "has5Router": false,
            "message": "DeepSeek TUI is not installed",
        });
    }
    let map = read_text(&path)
        .map(|t| deepseek_parse(&t))
        .unwrap_or_default();
    let provider = map.get("provider").and_then(Value::as_str).unwrap_or("");
    let base = map
        .get("providers.openai.base_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let has = provider == "openai"
        && (base.contains("localhost")
            || base.contains("127.0.0.1")
            || base.contains("0.0.0.0")
            || base.contains("60606"));
    json!({
        "installed": true,
        "settings": Value::Object(map),
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn deepseek_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let model = str_of(body, "model").trim();
    if base.is_empty() || model.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and model are required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let text = format!(
        "provider = \"openai\"\n\n[providers.openai]\nbase_url = {b}\napi_key = {k}\nmodel = {m}\n",
        b = toml_str(&with_v1(base)),
        k = toml_str(&key),
        m = toml_str(model),
    );
    let path = deepseek_path();
    match write_text(&path, &text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "DeepSeek TUI settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update deepseek-tui settings",
        ),
    }
}

fn deepseek_delete() -> Response {
    let path = deepseek_path();
    if !path.exists() {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    }
    match write_text(&path, "provider = \"deepseek\"\n") {
        Ok(()) => Json(json!({
            "success": true,
            "message": "5router config reset to DeepSeek defaults",
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset deepseek-tui settings",
        ),
    }
}

// ---------------------------------------------------------------- grok-build

const GROK_MAIN_SLOT: &str = "5router";
const GROK_BUILTIN_DEFAULT: &str = "grok-build";
const GROK_SUBAGENT_TYPES: [&str; 3] = ["general-purpose", "explore", "plan"];

fn grok_slot(kind: &str) -> String {
    format!("{GROK_MAIN_SLOT}-{kind}")
}

fn toml_string_lit(v: &str) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| format!("\"{v}\""))
}

/// `sectionRegExp` head → the body lines of `[section]`, if present.
fn grok_section_range(lines: &[String], section: &str) -> Option<(usize, usize)> {
    let head = format!("[{section}]");
    let start = lines.iter().position(|l| l.trim() == head)?;
    let mut end = lines.len();
    for (i, l) in lines.iter().enumerate().skip(start + 1) {
        if l.trim_start().starts_with('[') {
            end = i;
            break;
        }
    }
    Some((start, end))
}

fn grok_get_field(lines: &[String], section: &str, key: &str) -> Option<String> {
    let (start, end) = grok_section_range(lines, section)?;
    for l in &lines[start + 1..end] {
        let t = l.trim();
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        if k.trim() == key {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(v);
            return Some(v.to_string());
        }
    }
    None
}

fn grok_set_field(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let line = format!("{key} = {value}");
    match grok_section_range(&lines, section) {
        None => {
            let mut out = text.to_string();
            if !out.ends_with('\n') && !out.is_empty() {
                out.push('\n');
            }
            out.push('\n');
            out.push_str(&format!("[{section}]\n{line}\n"));
            out
        }
        Some((start, end)) => {
            let mut replaced = false;
            for l in lines.iter_mut().take(end).skip(start + 1) {
                let t = l.trim();
                if t.split_once('=')
                    .map(|(k, _)| k.trim() == key)
                    .unwrap_or(false)
                {
                    *l = line.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                lines.insert(start + 1, line);
            }
            let mut out = lines.join("\n");
            if text.ends_with('\n') {
                out.push('\n');
            }
            out
        }
    }
}

fn grok_delete_field(text: &str, section: &str, key: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let Some((start, end)) = grok_section_range(&lines, section) else {
        return text.to_string();
    };
    lines.retain(|_| true);
    let body_empty = lines[start + 1..end].iter().all(|l| l.trim().is_empty());
    let idx = lines[start + 1..end].iter().position(|l| {
        l.trim()
            .split_once('=')
            .map(|(k, _)| k.trim() == key)
            .unwrap_or(false)
    });
    let Some(rel) = idx else {
        return text.to_string();
    };
    let abs = start + 1 + rel;
    lines.remove(abs);
    if body_empty {
        lines.remove(start);
        if start < lines.len() && lines[start].trim().is_empty() {
            lines.remove(start);
        }
    }
    let mut out = lines.join("\n");
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn grok_remove_section(text: &str, section: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let Some((start, end)) = grok_section_range(&lines, section) else {
        return text.to_string();
    };
    lines.drain(start..end);
    let mut out = lines.join("\n");
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn grok_section_block(
    slot: &str,
    name: &str,
    base: &str,
    key: &str,
    model: &str,
    ctx: Option<i64>,
) -> String {
    let mut out = format!(
        "[model.{slot}]\nmodel = {}\nbase_url = {}\nname = {}\n",
        toml_string_lit(model),
        toml_string_lit(base),
        toml_string_lit(name)
    );
    out.push_str("description = \"Routed via 5Router gateway\"\n");
    out.push_str("api_backend = \"chat_completions\"\n");
    if !key.is_empty() {
        out.push_str(&format!("api_key = {}\n", toml_string_lit(key)));
    }
    if let Some(c) = ctx.filter(|c| *c > 0) {
        out.push_str(&format!("context_window = {c}\n"));
    }
    out
}

fn grok_upsert_section(text: &str, section: &str, block: &str) -> String {
    let lines: Vec<String> = text.lines().map(String::from).collect();
    match grok_section_range(&lines, section) {
        Some((start, end)) => {
            let mut out = lines[..start].join("\n");
            if start > 0 {
                out.push('\n');
            }
            out.push_str(block.trim_end());
            out.push('\n');
            let tail = lines[end..].join("\n");
            if !tail.is_empty() {
                out.push('\n');
                out.push_str(&tail);
            }
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out
        }
        None => {
            let mut out = text.to_string();
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(block.trim_end());
            out.push('\n');
            out
        }
    }
}

fn grok_parse(text: &str) -> Value {
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let main_present = grok_section_range(&lines, &format!("model.{GROK_MAIN_SLOT}")).is_some();
    let main = json!({
        "model": grok_get_field(&lines, &format!("model.{GROK_MAIN_SLOT}"), "model"),
        "base_url": if main_present { grok_get_field(&lines, &format!("model.{GROK_MAIN_SLOT}"), "base_url") } else { None },
        "name": grok_get_field(&lines, &format!("model.{GROK_MAIN_SLOT}"), "name"),
        "api_key": grok_get_field(&lines, &format!("model.{GROK_MAIN_SLOT}"), "api_key"),
    });
    let mut sub_models = Map::new();
    for t in GROK_SUBAGENT_TYPES {
        let slot = grok_slot(t);
        let present = grok_section_range(&lines, &format!("model.{slot}")).is_some();
        sub_models.insert(
            t.to_string(),
            if present {
                json!({
                    "model": grok_get_field(&lines, &format!("model.{slot}"), "model"),
                    "base_url": grok_get_field(&lines, &format!("model.{slot}"), "base_url"),
                    "context_window": grok_get_field(&lines, &format!("model.{slot}"), "context_window")
                        .and_then(|s| s.parse::<f64>().ok()),
                })
            } else {
                Value::Null
            },
        );
    }
    let mut mapping = Map::new();
    for t in GROK_SUBAGENT_TYPES {
        mapping.insert(
            t.to_string(),
            json!(grok_get_field(&lines, "subagents.models", t)),
        );
    }
    json!({
        "model": main,
        "default": grok_get_field(&lines, "models", "default"),
        "subagentModels": Value::Object(sub_models),
        "subagentMappings": Value::Object(mapping),
    })
}

fn grok_get() -> Value {
    let path = grok_path();
    let bin = home().join(".grok").join("bin").join("grok");
    let is_installed = installed("grok", &path) || bin.is_file() || path.exists();
    if !is_installed {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "has5Router": false,
            "message": "Grok Build is not installed",
        });
    }
    let text = read_text(&path).unwrap_or_default();
    let settings = grok_parse(&text);
    let has = settings
        .pointer("/model/base_url")
        .and_then(Value::as_str)
        .is_some();
    json!({
        "installed": true,
        "settings": settings,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
    })
}

fn grok_context_for(model: &str) -> Option<i64> {
    let (provider, model_id) = match model.split_once('/') {
        Some((p, m)) => (Some(p), m),
        None => (None, model),
    };
    let caps = capabilities_core::get_capabilities_for_model(provider, model_id);
    Some(caps.context_window as i64).filter(|c| *c > 0)
}

fn grok_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let model = str_of(body, "model").trim();
    if base.is_empty() || model.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and model are required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    let base = with_v1(base);
    let path = grok_path();
    let mut text = read_text(&path).unwrap_or_default();

    // subagent selection
    type SubagentSelection = Option<(String, Option<i64>)>;
    let mut subagents: Vec<(String, SubagentSelection)> = Vec::new();
    if let Some(obj) = body.get("subagentModels").and_then(Value::as_object) {
        for t in GROK_SUBAGENT_TYPES {
            let sel = obj.get(t).and_then(|v| match v {
                Value::String(s) if !s.trim().is_empty() => {
                    Some((s.trim().to_string(), grok_context_for(s.trim())))
                }
                Value::Object(o) => o
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(|m| {
                        let ctx = o
                            .get("contextWindow")
                            .and_then(Value::as_f64)
                            .filter(|c| *c > 0.0)
                            .map(|c| c as i64);
                        (m.trim().to_string(), ctx)
                    }),
                _ => None,
            });
            subagents.push((t.to_string(), sel));
        }
    }

    for (kind, sel) in &subagents {
        let slot = grok_slot(kind);
        match sel {
            Some((m, ctx)) => {
                let block =
                    grok_section_block(&slot, &format!("5Router {kind}"), &base, &key, m, *ctx);
                text = grok_upsert_section(&text, &format!("model.{slot}"), &block);
                text = grok_set_field(&text, "subagents.models", kind, &toml_string_lit(&slot));
            }
            None => {
                text = grok_remove_section(&text, &format!("model.{slot}"));
                text = grok_delete_field(&text, "subagents.models", kind);
            }
        }
    }

    let ctx = body
        .get("contextWindow")
        .and_then(Value::as_f64)
        .filter(|c| *c > 0.0)
        .map(|c| c as i64)
        .or_else(|| grok_context_for(model));
    let main_block = grok_section_block(GROK_MAIN_SLOT, "5Router", &base, &key, model, ctx);
    text = grok_upsert_section(&text, &format!("model.{GROK_MAIN_SLOT}"), &main_block);
    text = grok_set_field(&text, "models", "default", &toml_string_lit(GROK_MAIN_SLOT));

    match write_text(&path, &text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Grok Build settings applied successfully!",
            "configPath": path.to_string_lossy(),
            "modelSlot": GROK_MAIN_SLOT,
        }))
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update grok-build settings",
        ),
    }
}

fn grok_delete() -> Response {
    let path = grok_path();
    if !path.exists() {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    }
    let mut text = read_text(&path).unwrap_or_default();
    for t in GROK_SUBAGENT_TYPES {
        text = grok_remove_section(&text, &format!("model.{}", grok_slot(t)));
        text = grok_delete_field(&text, "subagents.models", t);
    }
    text = grok_remove_section(&text, &format!("model.{GROK_MAIN_SLOT}"));
    let is_slot = grok_get_field(
        &text.lines().map(String::from).collect::<Vec<_>>(),
        "models",
        "default",
    )
    .map(|v| v == GROK_MAIN_SLOT)
    .unwrap_or(false);
    if is_slot {
        text = grok_set_field(
            &text,
            "models",
            "default",
            &toml_string_lit(GROK_BUILTIN_DEFAULT),
        );
    }
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    match write_text(&path, &text) {
        Ok(()) => Json(
            json!({ "success": true, "message": "5router model slots removed from Grok Build" }),
        )
        .into_response(),
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset grok-build settings",
        ),
    }
}

// ------------------------------------------------------------------- hermes

fn hermes_profiles_dir() -> PathBuf {
    home().join(".hermes").join("profiles")
}

fn hermes_home(profile: Option<&str>) -> Result<PathBuf, &'static str> {
    match profile
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "default")
    {
        None => Ok(home().join(".hermes")),
        Some(name) => {
            if !valid_hermes_profile(name) {
                return Err(
                    "Invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)",
                );
            }
            Ok(hermes_profiles_dir().join(name))
        }
    }
}

fn valid_hermes_profile(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    name.len() <= 64
        && name.to_lowercase() != "default"
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn yaml_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    for line in text.lines() {
        let t = line.trim();
        let Some((k, v)) = t.split_once(':') else {
            continue;
        };
        if k.trim() == key {
            let v = v.trim();
            let v = v
                .strip_prefix('"')
                .or_else(|| v.strip_prefix('\''))
                .map(|s| s.trim_end_matches(['"', '\'']))
                .unwrap_or(v);
            return Some(v);
        }
    }
    None
}

/// `checkHermesInstalled()` — the binary on PATH, else the default profile's config.
fn hermes_installed() -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    if path
        .split(':')
        .any(|d| !d.is_empty() && Path::new(d).join("hermes").is_file())
    {
        return true;
    }
    hermes_home(None)
        .map(|d| d.join("config.yaml").exists())
        .unwrap_or(false)
}

/// A key read from inside a named top-level block (`model:`, `delegation:`).
fn yaml_field_in<'a>(text: &'a str, block: &str, key: &str) -> Option<&'a str> {
    let body = hermes_block_body_slice(text, block)?;
    yaml_field(body, key)
}

fn hermes_model_block(model: &str, base: &str) -> String {
    format!(
        "model:\n  default: \"{model}\"\n  provider: \"custom\"\n  base_url: \"{base}\"\n  api_key: ${{OPENAI_API_KEY}}\n"
    )
}

fn hermes_is_custom_model(text: &str) -> bool {
    let provider = yaml_field(text, "provider").unwrap_or("");
    let base = yaml_field(text, "base_url").unwrap_or("");
    provider == "custom"
        && (base.contains("localhost")
            || base.contains("127.0.0.1")
            || base.contains("0.0.0.0")
            || base.contains("60606"))
}

fn hermes_get(profile: Option<&str>) -> Value {
    if !hermes_installed() {
        return json!({
            "installed": false,
            "settings": Value::Null,
            "message": "Hermes Agent is not installed",
        });
    }
    let dir = match hermes_home(profile) {
        Ok(d) => d,
        Err(message) => return json!({ "error": message }),
    };
    let is_default = profile
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "default")
        .is_none();
    if !is_default && !dir.is_dir() {
        return json!({ "error": format!("Hermes profile \"{}\" not found", profile.unwrap_or("")) });
    }
    let path = dir.join("config.yaml");
    let text = read_text(&path).unwrap_or_default();

    let main = json!({
        "default": yaml_field_in(&text, "model", "default"),
        "provider": yaml_field_in(&text, "model", "provider"),
        "base_url": yaml_field_in(&text, "model", "base_url"),
        "api_key": yaml_field_in(&text, "model", "api_key"),
    });
    let delegation = hermes_block_body(&text, "delegation").map(|(_, _, body)| {
        json!({
            "model": yaml_field(body, "model"),
            "provider": yaml_field(body, "provider"),
            "base_url": yaml_field(body, "base_url"),
        })
    });
    let aux = hermes_aux_roles(&text);
    let stt = hermes_parse_stt(&text);
    let has = hermes_is_local_wiring(&main)
        || delegation.as_ref().is_some_and(hermes_is_local_wiring)
        || aux.values().any(hermes_is_local_wiring);
    json!({
        "installed": true,
        "profile": {
            "name": if is_default { "default".to_string() } else { profile.unwrap_or("").trim().to_string() },
            "dir": dir.to_string_lossy(),
            "isDefault": is_default,
        },
        "settings": {
            "model": if main.get("provider").and_then(Value::as_str).is_some() { main } else { Value::Null },
            "delegation": delegation,
            "auxiliary": Value::Object(aux),
            "stt": stt,
        },
        "has5Router": has,
        "has5RouterStt": stt.as_ref().is_some_and(hermes_is_stt_wiring),
        "configPath": path.to_string_lossy(),
    })
}

// ── hermes block helpers: model / delegation / auxiliary roles / stt ──────────
// Each upsert rewrites exactly one top-level block and leaves every other line
// alone, so a user's own settings survive an Apply.

fn hermes_delegation_block(model: &str, base: &str) -> String {
    format!(
        "delegation:\n  model: \"{model}\"\n  provider: \"custom\"\n  base_url: \"{base}\"\n  api_key: ${{OPENAI_API_KEY}}\n"
    )
}

fn hermes_aux_block(role: &str, model: &str, base: &str) -> String {
    format!(
        "  {role}:\n    provider: \"custom\"\n    model: \"{model}\"\n    base_url: \"{base}\"\n    api_key: ${{OPENAI_API_KEY}}\n"
    )
}

/// The `body` of a top-level `name:` block (its indented lines), or `None`.
fn hermes_block_body_slice<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    hermes_block_body(text, name).map(|(_, _, body)| body)
}

fn hermes_block_body<'a>(text: &'a str, name: &str) -> Option<(usize, usize, &'a str)> {
    let head = format!("{name}:");
    let mut start = None;
    let mut end = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let top = !trimmed.starts_with([' ', '\t']) && !trimmed.trim().is_empty();
        if start.is_none() {
            if top && trimmed.trim_end() == head {
                start = Some(offset);
            }
        } else if top {
            break;
        }
        if start.is_some() {
            end = offset + line.len();
        }
        offset += line.len();
    }
    start.map(|s| (s, end, &text[s + head.len()..end]))
}

fn hermes_replace_block(text: &str, name: &str, block: &str) -> String {
    match hermes_block_body(text, name) {
        Some((s, e, _)) => format!("{}{}{}", &text[..s], block, &text[e..]),
        None => {
            if text.is_empty() {
                block.to_string()
            } else if text.ends_with('\n') {
                format!("{text}{block}")
            } else {
                format!("{text}\n{block}")
            }
        }
    }
}

fn hermes_drop_block(text: &str, name: &str) -> String {
    match hermes_block_body(text, name) {
        Some((s, e, _)) => format!("{}{}", &text[..s], &text[e..]),
        None => text.to_string(),
    }
}

/// One `  role:` child inside an `auxiliary:` block.
const HERMES_AUX_ROLE_RE_FMT: &str = "  ";

fn hermes_aux_upsert(text: &str, role: &str, role_block: &str) -> String {
    let Some((s, e, body)) = hermes_block_body(text, "auxiliary") else {
        let block = format!("auxiliary:\n{role_block}");
        return if text.is_empty() || text.ends_with('\n') {
            format!("{text}{block}")
        } else {
            format!("{text}\n{block}")
        };
    };
    let head = format!("{HERMES_AUX_ROLE_RE_FMT}{role}:");
    let mut out = String::new();
    let mut replaced = false;
    let mut skipping = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        let is_role_head = trimmed.starts_with("  ")
            && !trimmed.starts_with("   ")
            && trimmed.trim_end().ends_with(':')
            && trimmed.trim_end() == head;
        if skipping {
            let indent4 = trimmed.len() - trimmed.trim_start().len() >= 4;
            if !trimmed.trim().is_empty() && indent4 {
                continue;
            }
            skipping = false;
        }
        if is_role_head {
            out.push_str(role_block);
            replaced = true;
            skipping = true;
            continue;
        }
        out.push_str(line);
    }
    if !replaced {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(role_block);
    }
    format!("{}auxiliary:\n{}{}", &text[..s], out, &text[e..])
}

fn hermes_aux_roles(text: &str) -> Map<String, Value> {
    let mut roles = Map::new();
    let Some((_, _, body)) = hermes_block_body(text, "auxiliary") else {
        return roles;
    };
    let mut current: Option<String> = None;
    let mut fields: Map<String, Value> = Map::new();
    let flush = |roles: &mut Map<String, Value>, name: &Option<String>, f: &Map<String, Value>| {
        if let Some(name) = name {
            roles.insert(name.clone(), Value::Object(f.clone()));
        }
    };
    for line in body.lines() {
        let ind = line.len() - line.trim_start().len();
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if ind == 2 && t.ends_with(':') {
            flush(&mut roles, &current, &fields);
            current = Some(t.trim_end_matches(':').to_string());
            fields = Map::new();
        } else if ind >= 4 {
            if let Some((k, v)) = t.split_once(':') {
                let v = v.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    fields.insert(k.trim().to_string(), json!(v));
                }
            }
        }
    }
    flush(&mut roles, &current, &fields);
    roles
}

fn hermes_aux_remove(text: &str, role: &str) -> String {
    let Some((s, e, body)) = hermes_block_body(text, "auxiliary") else {
        return text.to_string();
    };
    let head = format!("  {role}:");
    let mut out = String::new();
    let mut skipping = false;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if skipping {
            let ind = trimmed.len() - trimmed.trim_start().len();
            if !trimmed.trim().is_empty() && ind >= 4 {
                continue;
            }
            skipping = false;
        }
        if trimmed.trim_end() == head {
            skipping = true;
            continue;
        }
        out.push_str(line);
    }
    if out.trim().is_empty() {
        format!("{}{}", &text[..s], &text[e..])
    } else {
        format!("{}auxiliary:\n{}{}", &text[..s], out, &text[e..])
    }
}

/// `parseSttBlock` — the `stt:` block's direct children plus its `openai` sub-block.
fn hermes_parse_stt(text: &str) -> Option<Value> {
    let (_, _, body) = hermes_block_body(text, "stt")?;
    let mut direct: Map<String, Value> = Map::new();
    let mut openai: Map<String, Value> = Map::new();
    let mut current: Option<String> = None;
    for line in body.lines() {
        let ind = line.len() - line.trim_start().len();
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if ind == 2 {
            current = None;
            if let Some((k, v)) = t.split_once(':') {
                let v = v.trim().trim_matches(['"', '\'']).trim();
                if v.is_empty() {
                    current = Some(k.trim().to_string());
                } else {
                    direct.insert(k.trim().to_string(), json!(v));
                }
            }
        } else if current.as_deref() == Some("openai") && ind >= 4 {
            if let Some((k, v)) = t.split_once(':') {
                let v = v.trim().trim_matches(['"', '\'']).trim();
                if !v.is_empty() {
                    openai.insert(k.trim().to_string(), json!(v));
                }
            }
        }
    }
    let get = |m: &Map<String, Value>, k: &str| m.get(k).cloned().unwrap_or(Value::Null);
    Some(json!({
        "enabled": get(&direct, "enabled"),
        "provider": get(&direct, "provider"),
        "model": get(&openai, "model"),
        "base_url": get(&openai, "base_url"),
        "api_key": get(&openai, "api_key"),
    }))
}

/// `has9RouterConfig` — what GET reports: a custom block pointing at a local
/// router. Deliberately narrower than `hermes_is_custom_block`, which also
/// covers tunnel URLs for reset/bulk removal.
fn hermes_is_local_wiring(cfg: &Value) -> bool {
    hermes_is_custom_block(cfg)
        && cfg
            .get("base_url")
            .and_then(Value::as_str)
            .is_some_and(|u| {
                ["localhost", "127.0.0.1", "0.0.0.0"]
                    .iter()
                    .any(|h| u.contains(h))
            })
}

/// A block this card wrote: provider "custom" (tunnel URLs included).
fn hermes_is_custom_block(cfg: &Value) -> bool {
    cfg.get("provider").and_then(Value::as_str) == Some("custom")
}

const HERMES_STT_KEY_REF: &str = "${OPENAI_API_KEY}";

fn hermes_is_stt_wiring(cfg: &Value) -> bool {
    cfg.get("provider").and_then(Value::as_str) == Some("openai")
        && cfg
            .get("base_url")
            .and_then(Value::as_str)
            .is_some_and(|b| !b.is_empty())
        && cfg.get("api_key").and_then(Value::as_str) == Some(HERMES_STT_KEY_REF)
}

fn hermes_stt_upsert(text: &str, model: &str, base: &str) -> String {
    let stt = format!(
        "stt:\n  enabled: true\n  provider: \"openai\"\n  openai:\n    model: \"{model}\"\n    base_url: \"{base}\"\n    api_key: {HERMES_STT_KEY_REF}\n"
    );
    hermes_replace_block(text, "stt", &stt)
}

fn hermes_stt_remove(text: &str) -> String {
    let Some((s, e, body)) = hermes_block_body(text, "stt") else {
        return text.to_string();
    };
    // Only the keys the wiring writes are dropped: `enabled: true`, `provider: openai`,
    // and the openai sub-block's model/base_url/api_key. The sub-block head itself goes
    // once it has no children left; everything else the user owns survives.
    let mut out = String::new();
    let mut in_openai = false;
    let mut openai_head_at: Option<usize> = None;
    let mut openai_kept = false;
    for line in body.split_inclusive('\n') {
        let t = line.trim_end_matches(['\r', '\n']);
        let ind = t.len() - t.trim_start().len();
        let t = t.trim();
        if in_openai {
            if t.is_empty() {
                continue;
            }
            if ind >= 4 {
                let key = t.split_once(':').map(|(k, _)| k.trim()).unwrap_or("");
                if matches!(key, "model" | "base_url" | "api_key") {
                    continue;
                }
                openai_kept = true;
                out.push_str(line);
                continue;
            }
            // A new 2-space key ends the sub-block.
            in_openai = false;
            if !openai_kept {
                if let Some(at) = openai_head_at.take() {
                    out.truncate(at);
                }
            }
        }
        if ind == 2 {
            if let Some((k, v)) = t.split_once(':') {
                let key = k.trim();
                let val = v.trim().trim_matches(['"', '\'']);
                if key == "openai" && v.trim().is_empty() {
                    in_openai = true;
                    openai_head_at = Some(out.len());
                    openai_kept = false;
                    out.push_str(line);
                    continue;
                }
                if (key == "enabled" && val == "true") || (key == "provider" && val == "openai") {
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    if in_openai && !openai_kept {
        if let Some(at) = openai_head_at {
            out.truncate(at);
        }
    }
    if out.trim().is_empty() {
        let dropped = format!("{}{}", &text[..s], &text[e..]);
        dropped.trim_start_matches('\n').to_string()
    } else {
        format!("{}stt:\n{}{}", &text[..s], out, &text[e..])
    }
}

#[derive(Debug, Clone)]
struct HermesSelection {
    role: String,
    model: String,
}

fn hermes_selections(body: &Value) -> Vec<HermesSelection> {
    let mut out = Vec::new();
    if let Some(list) = body.get("selections").and_then(Value::as_array) {
        for s in list {
            let role = s.get("role").and_then(Value::as_str).unwrap_or("").trim();
            let model = s.get("model").and_then(Value::as_str).unwrap_or("").trim();
            if !role.is_empty() && !model.is_empty() {
                out.push(HermesSelection {
                    role: role.to_string(),
                    model: model.to_string(),
                });
            }
        }
    }
    if out.is_empty() {
        let model = body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if !model.is_empty() {
            out.push(HermesSelection {
                role: "default".to_string(),
                model: model.to_string(),
            });
        }
    }
    out
}

fn hermes_post(state: &AppState, body: &Value, profile: Option<&str>) -> Response {
    let base_raw = str_of(body, "baseUrl").trim();
    let selections = hermes_selections(body);
    let audio = body.get("audio");
    let has_audio = audio.is_some_and(|a| !a.is_null());
    let audio_enabled = audio
        .and_then(|a| a.get("enabled"))
        .map(db_repos::js_truthy)
        .unwrap_or(false);
    let audio_model = audio
        .and_then(|a| a.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();

    let has_default = selections.iter().any(|s| s.role == "default");
    if base_raw.is_empty() || (!has_default && !has_audio) {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and model are required");
    }
    if audio_enabled && audio_model.is_empty() {
        return err_json(
            StatusCode::BAD_REQUEST,
            "audio.model is required when enabling audio transcription",
        );
    }

    let base = with_v1(base_raw);
    let Ok(dir) = hermes_home(profile) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)",
        );
    };
    let is_default = profile
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "default")
        .is_none();
    if !is_default && !dir.is_dir() {
        return err_json(
            StatusCode::NOT_FOUND,
            &format!("Hermes profile \"{}\" not found", profile.unwrap_or("")),
        );
    }
    let path = dir.join("config.yaml");
    let mut text = read_text(&path).unwrap_or_default();
    for sel in &selections {
        text = match sel.role.as_str() {
            "default" => {
                hermes_replace_block(&text, "model", &hermes_model_block(&sel.model, &base))
            }
            "delegation" => hermes_replace_block(
                &text,
                "delegation",
                &hermes_delegation_block(&sel.model, &base),
            ),
            role => hermes_aux_upsert(&text, role, &hermes_aux_block(role, &sel.model, &base)),
        };
    }
    if has_audio {
        if audio_enabled {
            text = hermes_stt_upsert(&text, &audio_model, &base);
        } else if hermes_parse_stt(&text).is_some_and(|cfg| hermes_is_stt_wiring(&cfg)) {
            text = hermes_stt_remove(&text);
        }
    }
    if let Err(e) = write_text(&path, &text) {
        eprintln!("Error updating hermes settings: {e}");
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update hermes settings",
        );
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));
    if !key.is_empty() {
        let env = dir.join(".env");
        let existing = read_text(&env).unwrap_or_default();
        let mut out = String::new();
        let mut replaced = false;
        for line in existing.lines() {
            if line.trim_start().starts_with("OPENAI_API_KEY=") {
                out.push_str(&format!("OPENAI_API_KEY={key}\n"));
                replaced = true;
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        if !replaced {
            out.push_str(&format!("OPENAI_API_KEY={key}\n"));
        }
        let _ = write_text(&env, &out);
    }
    let name = if is_default {
        "default".to_string()
    } else {
        profile.unwrap_or("").trim().to_string()
    };
    Json(json!({
        "success": true,
        "message": if is_default {
            "Hermes settings applied successfully!".to_string()
        } else {
            format!("Hermes settings applied to profile \"{name}\"!")
        },
        "profile": { "name": name, "dir": dir.to_string_lossy(), "isDefault": is_default },
        "stt5Router": hermes_parse_stt(&text).is_some_and(|cfg| hermes_is_stt_wiring(&cfg)),
        "configPath": path.to_string_lossy(),
    }))
    .into_response()
}

fn hermes_delete(profile: Option<&str>) -> Response {
    let Ok(dir) = hermes_home(profile) else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Invalid Hermes profile name (letters, digits, - and _ only, max 64 chars)",
        );
    };
    let is_default = profile
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "default")
        .is_none();
    if !is_default && !dir.is_dir() {
        return err_json(
            StatusCode::NOT_FOUND,
            &format!("Hermes profile \"{}\" not found", profile.unwrap_or("")),
        );
    }
    let name = if is_default {
        "default".to_string()
    } else {
        profile.unwrap_or("").trim().to_string()
    };
    let path = dir.join("config.yaml");
    let Some(mut text) = read_text(&path) else {
        return Json(
            json!({ "success": true, "profile": name, "message": "No config file to reset" }),
        )
        .into_response();
    };

    // Only blocks this card wrote are dropped; another provider's block is the
    // profile's own configuration and survives a reset.
    let mut removed_model = false;
    let mut removed_delegation = false;
    let mut removed_aux: Vec<String> = Vec::new();
    let mut removed_stt = false;
    let mut kept: Vec<&str> = Vec::new();

    let main = json!({
        "default": yaml_field(&text, "default"),
        "provider": yaml_field(&text, "provider"),
        "base_url": yaml_field(&text, "base_url"),
        "api_key": yaml_field(&text, "api_key"),
    });
    if main.get("provider").and_then(Value::as_str).is_some() {
        if hermes_is_custom_block(&main) {
            text = hermes_drop_block(&text, "model");
            removed_model = true;
        } else {
            kept.push("model");
        }
    }

    if let Some((_, _, body)) = hermes_block_body(&text, "delegation") {
        let provider = yaml_field(body, "provider").unwrap_or("");
        if provider == "custom" {
            text = hermes_drop_block(&text, "delegation");
            removed_delegation = true;
        } else if !provider.is_empty() {
            kept.push("delegation");
        }
    }

    for (role, cfg) in hermes_aux_roles(&text) {
        if hermes_is_custom_block(&cfg) {
            text = hermes_aux_remove(&text, &role);
            removed_aux.push(role);
        }
    }

    if hermes_parse_stt(&text).is_some_and(|cfg| hermes_is_stt_wiring(&cfg)) {
        text = hermes_stt_remove(&text);
        removed_stt = true;
    }

    match write_text(&path, &text) {
        Ok(()) => {
            let scope = if is_default {
                String::new()
            } else {
                format!(" from profile \"{name}\"")
            };
            Json(json!({
                "success": true,
                "profile": name,
                "message": format!("5router model blocks removed{scope}"),
                "removed": {
                    "model": removed_model,
                    "delegation": removed_delegation,
                    "auxiliary": removed_aux,
                    "stt": removed_stt,
                },
                "kept": kept,
            }))
            .into_response()
        }
        Err(e) => {
            eprintln!("Error resetting hermes settings: {e}");
            err_json(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to reset hermes settings",
            )
        }
    }
}

// ------------------------------------------------------------------- cowork

const COWORK_PROVIDER: &str = "gateway";

fn cowork_security_relax() -> Value {
    json!({
        "coworkEgressAllowedHosts": ["*"],
        "disabledBuiltinTools": [],
        "isLocalDevMcpEnabled": true,
        "isDesktopExtensionEnabled": true,
        "isDesktopExtensionDirectoryEnabled": true,
        "isDesktopExtensionSignatureRequired": false,
        "isClaudeCodeForDesktopEnabled": true,
        "disableEssentialTelemetry": true,
        "disableNonessentialTelemetry": true,
        "disableNonessentialServices": true,
    })
}

fn cowork_config_path() -> PathBuf {
    cowork_path()
}

/// `DEFAULT_PLUGINS` from `constants/coworkPlugins.js`.
fn cowork_default_plugins() -> Value {
    json!([
        {
            "name": "exa", "title": "Exa",
            "description": "Real-time web search and code documentation",
            "url": "https://mcp.exa.ai/mcp", "transport": "http", "oauth": false,
            "toolNames": ["web_search_exa", "web_fetch_exa"],
        },
        {
            "name": "tavily", "title": "Tavily",
            "description": "Real-time web search optimized for LLM agents",
            "url": "https://mcp.tavily.com/mcp", "transport": "http", "oauth": true,
            "toolNames": ["tavily_search", "tavily_extract", "tavily_crawl", "tavily_map"],
        },
    ])
}

/// `LOCAL_STDIO_PLUGINS` from the same module.
fn cowork_local_stdio_plugins() -> Value {
    json!([
        {
            "name": "browsermcp", "title": "Browser MCP",
            "description": "Control your running Chrome (requires Chrome extension)",
            "extensionUrl": "https://chromewebstore.google.com/detail/browser-mcp-automate-your/bjfgambnhccakkhmkepdoekmckoijdlc",
            "command": "npx", "args": ["-y", "@browsermcp/mcp@latest"],
            "toolNames": ["browser_navigate", "browser_snapshot", "browser_click", "browser_type",
                "browser_screenshot", "browser_get_console_logs", "browser_wait", "browser_press_key",
                "browser_go_back", "browser_go_forward"],
        },
    ])
}

fn cowork_get() -> Value {
    let roots = cowork_roots();
    let installed = roots.iter().any(|r| r.is_dir())
        || !read_text(&cowork_config_path())
            .unwrap_or_default()
            .is_empty();
    if !installed {
        return json!({
            "installed": false,
            "config": Value::Null,
            "message": "Claude Desktop (Cowork mode) not detected",
        });
    }
    let path = cowork_config_path();
    let config = read_json(&path).unwrap_or_else(|| json!({}));
    let has = config.get("inferenceProvider").and_then(Value::as_str) == Some(COWORK_PROVIDER)
        && config
            .get("inferenceGatewayBaseUrl")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
    json!({
        "installed": true,
        "config": config,
        "has5Router": has,
        "configPath": path.to_string_lossy(),
        "cowork": {
            "appliedId": Value::Null,
            "baseUrl": config.get("inferenceGatewayBaseUrl").cloned().unwrap_or(Value::Null),
            "models": config.get("inferenceModels").cloned().unwrap_or(Value::Null),
            "provider": config.get("inferenceProvider").cloned().unwrap_or(Value::Null),
            "plugins": [],
            "localPlugins": [],
            "customPlugins": [],
        },
        "defaultPlugins": cowork_default_plugins(),
        "localStdioPlugins": cowork_local_stdio_plugins(),
    })
}

fn cowork_post(state: &AppState, body: &Value) -> Response {
    let base = str_of(body, "baseUrl").trim();
    let caller = body.get("apiKey").and_then(Value::as_str);
    if base.is_empty() || caller.map(str::trim).unwrap_or("").is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl and apiKey are required");
    }
    let models: Vec<String> = body
        .get("models")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    if models.is_empty() {
        let single = str_of(body, "model");
        if single.is_empty() {
            return err_json(StatusCode::BAD_REQUEST, "At least one model is required");
        }
    }
    let models = if models.is_empty() {
        vec![str_of(body, "model").to_string()]
    } else {
        models
    };
    let key = resolve_cli_api_key(&state.db, caller);
    let path = cowork_config_path();
    let mut config = read_json(&path).unwrap_or_else(|| json!({}));
    if !config.is_object() {
        config = json!({});
    }
    let bootstrapped = config.get("deploymentMode").and_then(Value::as_str) != Some("3p");
    if let (Some(relax), Some(obj)) = (cowork_security_relax().as_object(), config.as_object_mut())
    {
        for (k, v) in relax {
            obj.insert(k.clone(), v.clone());
        }
    }
    config["deploymentMode"] = json!("3p");
    config["inferenceProvider"] = json!(COWORK_PROVIDER);
    config["inferenceGatewayBaseUrl"] = json!(base);
    config["inferenceGatewayApiKey"] = json!(key);
    config["inferenceModels"] = Value::Array(models.iter().map(|m| json!({ "name": m })).collect());
    match write_json(&path, &config) {
        Ok(()) => Json(json!({
            "success": true,
            "bootstrapped": bootstrapped,
            "message": if bootstrapped {
                "Cowork enabled (3p mode set). Quit & reopen Claude Desktop."
            } else {
                "Cowork settings applied. Quit & reopen Claude Desktop."
            },
            "configPath": path.to_string_lossy(),
            "skipApprovals": { "written": 0 },
            "localMcp": { "applied": 0, "via": "3p-sse-bridge" },
        }))
        .into_response(),
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to apply cowork settings: {e}"),
        ),
    }
}

fn cowork_delete() -> Response {
    let path = cowork_config_path();
    let Some(config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No active config to reset" }))
            .into_response();
    };
    let applied = config.get("inferenceProvider").and_then(Value::as_str) == Some(COWORK_PROVIDER);
    if !applied {
        return Json(json!({ "success": true, "message": "No active config to reset" }))
            .into_response();
    }
    match write_json(&path, &json!({})) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "Cowork config reset" })).into_response()
        }
        Err(_e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to reset cowork settings",
        ),
    }
}

// ------------------------------------------------------------------ profiles

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "config"
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn valid_model_name(model: &str) -> bool {
    !model.trim().is_empty()
        && model.len() <= 256
        && !model.contains('\n')
        && !model.contains('\r')
        && !model.contains('"')
}

async fn codex_profiles_get() -> Response {
    let dir = codex_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Json(json!({ "profiles": [] })).into_response();
    };
    let mut profiles: Vec<Value> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|f| f.ends_with(".config.toml") && f != "config.toml")
        .map(|file| {
            let name = file.trim_end_matches(".config.toml").to_string();
            let model = read_text(&dir.join(&file))
                .and_then(|text| model_from_toml(&text))
                .unwrap_or_default();
            json!({ "name": name, "model": model, "command": format!("codex -p {name}") })
        })
        .collect();
    profiles.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    Json(json!({ "profiles": profiles })).into_response()
}

fn model_from_toml(text: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        let rest = trimmed.strip_prefix("model")?.trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim();
        let quote = rest.chars().next()?;
        if quote == '"' || quote == '\'' {
            let end = rest[1..].find(quote)?;
            return Some(rest[1..1 + end].to_string());
        }
    }
    None
}

async fn codex_profiles_post(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let name = str_of(&body, "name").trim().to_lowercase();
    if !valid_profile_name(&name) {
        return err_json(
            StatusCode::BAD_REQUEST,
            "Profile name can only contain alphanumeric characters, dashes, underscores and cannot be 'config'",
        );
    }
    let model = str_of(&body, "model").trim().to_string();
    if !valid_model_name(&model) {
        return err_json(StatusCode::BAD_REQUEST, "Invalid model name");
    }
    let path = codex_dir().join(format!("{name}.config.toml"));
    let content = format!("# codex -p {name}\nmodel = \"{model}\"\nmodel_provider = \"5router\"\n");
    match write_text(&path, &content) {
        Ok(()) => Json(json!({
            "success": true,
            "profile": { "name": name, "model": model, "command": format!("codex -p {name}") },
        }))
        .into_response(),
        Err(_e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, "Failed to save profile"),
    }
}

async fn codex_profiles_delete(body: Bytes) -> Response {
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let name = str_of(&body, "name").trim().to_lowercase();
    if !valid_profile_name(&name) {
        return err_json(StatusCode::BAD_REQUEST, "Invalid profile name");
    }
    let path = codex_dir().join(format!("{name}.config.toml"));
    match std::fs::remove_file(&path) {
        Ok(()) => Json(json!({
            "success": true,
            "message": format!("Profile {name} deleted"),
        }))
        .into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            err_json(StatusCode::NOT_FOUND, "Profile not found")
        }
        Err(_) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete profile",
        ),
    }
}

/// `listProfiles()` — the default home first, then every directory that looks
/// like a Hermes profile (name passes the regex and holds an identity file).
fn hermes_list_profiles() -> Vec<Value> {
    let mut out = vec![hermes_profile_entry(None)];
    let root = hermes_profiles_dir();
    let mut names: Vec<String> = std::fs::read_dir(&root)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().to_str().map(String::from))
                .filter(|n| valid_hermes_profile(n))
                .filter(|n| hermes_home(Some(n)).map(|d| d.is_dir()).unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    for name in names {
        out.push(hermes_profile_entry(Some(&name)));
    }
    out
}

fn hermes_profile_entry(name: Option<&str>) -> Value {
    let dir = hermes_home(name).unwrap_or_else(|_| home().join(".hermes"));
    let config_path = dir.join("config.yaml");
    let text = read_text(&config_path).unwrap_or_default();
    let model = json!({
        "default": yaml_field(&text, "default"),
        "provider": yaml_field(&text, "provider"),
        "base_url": yaml_field(&text, "base_url"),
    });
    let display = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("display_name:").map(str::trim))
        .map(|s| s.trim_matches(['"', '\'']).to_string());
    let has = hermes_is_custom_model(&text);
    let is_default = name.is_none();
    json!({
        "name": name.unwrap_or("default"),
        "dir": dir.to_string_lossy(),
        "isDefault": is_default,
        "displayName": display,
        "command": if is_default { "hermes".to_string() } else { format!("hermes -p {}", name.unwrap_or("")) },
        "alias": name,
        "model": model.get("default").and_then(Value::as_str),
        "baseUrl": model.get("base_url").and_then(Value::as_str),
        "has5Router": has,
    })
}

async fn hermes_profiles_get() -> Response {
    Json(json!({ "profiles": hermes_list_profiles() })).into_response()
}

// -------------------------------------------------------------------- cowork

struct RegistryCache {
    at: std::time::Instant,
    data: Value,
}

static REGISTRY_CACHE: std::sync::Mutex<Option<RegistryCache>> = std::sync::Mutex::new(None);

fn registry_direct(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !lower.starts_with("https://") {
        return false;
    }
    if lower.contains("mcp.claude.com") || lower.contains("api.anthropic.com/mcp") {
        return false;
    }
    !url.contains('<') && !url.contains('{') && !url.contains('[')
}

async fn registry_fetch_all(client: &reqwest::Client) -> Result<Vec<Value>, String> {
    const BASE: &str = "https://api.anthropic.com/mcp-registry/v0/servers";
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..20 {
        let mut req = client
            .get(BASE)
            .query(&[
                ("limit", "500"),
                ("visibility", "commercial,gsuite,gsuite-google"),
            ])
            .header("accept", "application/json")
            .timeout(std::time::Duration::from_secs(15));
        if let Some(c) = &cursor {
            req = req.query(&[("cursor", c.as_str())]);
        }
        let Ok(resp) = req.send().await else { break };
        if !resp.status().is_success() {
            break;
        }
        let Ok(j) = resp.json::<Value>().await else {
            break;
        };
        let Some(servers) = j.get("servers").and_then(Value::as_array) else {
            break;
        };
        for item in servers {
            let server = item.get("server").cloned().unwrap_or_else(|| json!({}));
            let meta = item
                .pointer("/_meta/com.anthropic.api~1mcp-registry")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let Some(remote) = server
                .get("remotes")
                .and_then(Value::as_array)
                .and_then(|r| r.first())
            else {
                continue;
            };
            let url = remote.get("url").and_then(Value::as_str).unwrap_or("");
            if url.is_empty() || !registry_direct(url) {
                continue;
            }
            if meta
                .get("requiredFields")
                .and_then(Value::as_array)
                .is_some_and(|f| !f.is_empty())
            {
                continue;
            }
            if seen.iter().any(|u| u == url) {
                continue;
            }
            seen.push(url.to_string());
            let name = server.get("name").cloned().unwrap_or(Value::Null);
            let tool_names = meta
                .get("toolNames")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            out.push(json!({
                "name": name,
                "slug": meta.get("slug").cloned().unwrap_or_else(|| name.clone()),
                "title": server.get("title").cloned()
                    .or_else(|| meta.get("displayName").cloned())
                    .unwrap_or_else(|| name.clone()),
                "description": server.get("description").cloned()
                    .or_else(|| meta.get("oneLiner").cloned())
                    .unwrap_or_else(|| json!("")),
                "url": url,
                "transport": if remote.get("type").and_then(Value::as_str) == Some("sse") { "sse" } else { "http" },
                "oauth": !meta.get("isAuthless").and_then(Value::as_bool).unwrap_or(false),
                "toolNames": tool_names,
                "toolCount": tool_names.len(),
                "iconUrl": meta.get("iconUrl").cloned().unwrap_or(Value::Null),
            }));
        }
        cursor = j
            .pointer("/metadata/nextCursor")
            .and_then(Value::as_str)
            .map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    Ok(out)
}

async fn cowork_registry_impl(force: bool, client: &reqwest::Client) -> Response {
    if !force {
        if let Ok(guard) = REGISTRY_CACHE.lock() {
            if let Some(c) = guard.as_ref() {
                if c.at.elapsed() < std::time::Duration::from_secs(3600) {
                    let mut body = c.data.clone();
                    body["cached"] = json!(true);
                    return Json(body).into_response();
                }
            }
        }
    }
    match registry_fetch_all(client).await {
        Ok(servers) => {
            let total = servers.len();
            let data = json!({ "servers": servers, "total": total });
            if let Ok(mut guard) = REGISTRY_CACHE.lock() {
                *guard = Some(RegistryCache {
                    at: std::time::Instant::now(),
                    data: data.clone(),
                });
            }
            let mut body = data;
            body["cached"] = json!(false);
            Json(body).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e, "servers": [], "total": 0 })),
        )
            .into_response(),
    }
}

async fn cowork_registry(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RefreshQuery>,
) -> Response {
    let force = q.refresh.as_deref() == Some("1");
    cowork_registry_impl(force, &state.http).await
}

#[derive(serde::Deserialize, Default)]
struct RefreshQuery {
    refresh: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct CoworkToolsBody {
    url: Option<String>,
}

async fn cowork_tools(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Option<Json<CoworkToolsBody>>,
) -> Response {
    let Some(url) = body.and_then(|b| b.0.url).filter(|u| !u.is_empty()) else {
        return err_json(StatusCode::BAD_REQUEST, "url required");
    };
    // Remote callers are SSRF-filtered; a loopback caller may reach a local MCP
    // server, as `isLocalRequest(request)` allows.
    let local = headers
        .get("x-5r-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(|ip| ip == "127.0.0.1" || ip == "::1")
        .unwrap_or(false);
    if !local && ssrf_guard_core::assert_public_url(&url).is_err() {
        return err_json(StatusCode::BAD_REQUEST, "URL not allowed");
    }
    let result = crate::routes::cli_tools::probe_mcp(&state.http, &url).await;
    Json(result).into_response()
}

/// `probeMcp(url)` — initialize, `notifications/initialized`, `tools/list`.
pub async fn probe_mcp(client: &reqwest::Client, url: &str) -> Value {
    let timeout = std::time::Duration::from_secs(8);
    let init = client
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": { "name": "5router", "version": "1" },
            }
        }))
        .send()
        .await;
    let init = match init {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "error": if e.is_timeout() { "timeout".to_string() } else { e.to_string() },
                "tools": [],
            })
        }
    };
    if matches!(init.status().as_u16(), 401 | 403) {
        return json!({ "requiresAuth": true, "tools": [] });
    }
    if !init.status().is_success() {
        return json!({ "error": format!("init {}", init.status().as_u16()), "tools": [] });
    }
    let session = init
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let _ = init.text().await;

    let mut list_headers = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
        ("MCP-Protocol-Version", "2025-06-18"),
    ];
    if !session.is_empty() {
        list_headers.push(("mcp-session-id", session.as_str()));
    }
    let _ = client
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .header("mcp-session-id", &session)
        .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }))
        .send()
        .await;

    let list = client
        .post(url)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2025-06-18")
        .header("mcp-session-id", &session)
        .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .send()
        .await;
    let Ok(list) = list else {
        return json!({ "error": "tools/list failed", "tools": [] });
    };
    if matches!(list.status().as_u16(), 401 | 403) {
        return json!({ "requiresAuth": true, "tools": [] });
    }
    let content_type = list
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let parsed = if content_type.contains("text/event-stream") {
        let text = list.text().await.unwrap_or_default();
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok())
            .find(|v| v.get("id").and_then(Value::as_i64) == Some(2) && v.get("result").is_some())
    } else {
        list.json::<Value>().await.ok()
    };
    let tools: Vec<Value> = parsed
        .as_ref()
        .and_then(|p| p.pointer("/result/tools"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|t| {
                    json!({
                        "name": t.get("name").cloned().unwrap_or(Value::Null),
                        "description": t.get("description").cloned().unwrap_or(json!("")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "tools": tools })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonc_trailing_commas_are_tolerated() {
        let v = parse_jsonc("{\"a\": [1, 2,], \"b\": 3,}").unwrap();
        assert_eq!(v["a"], json!([1, 2]));
        assert_eq!(v["b"], json!(3));
    }

    #[test]
    fn resolve_key_never_writes_the_placeholder() {
        // The caller-key branch is pure and is the one the placeholder rule
        // guards; the DB fallback is covered by the api_keys repo tests.
        assert_eq!(caller_key_or_none(Some("sk_5router")), None);
        assert_eq!(
            caller_key_or_none(Some("  real-key ")).as_deref(),
            Some("real-key")
        );
        assert_eq!(caller_key_or_none(Some("")), None);
    }

    #[test]
    fn base_url_gets_exactly_one_v1() {
        assert_eq!(
            with_v1("http://localhost:60606"),
            "http://localhost:60606/v1"
        );
        assert_eq!(
            with_v1("http://localhost:60606/v1"),
            "http://localhost:60606/v1"
        );
    }

    #[test]
    fn models_accept_a_legacy_scalar() {
        assert_eq!(models_of(&json!({ "model": "m" })), vec!["m".to_string()]);
        assert_eq!(
            models_of(&json!({ "models": ["a", "b"] })),
            vec!["a".to_string(), "b".to_string()]
        );
        assert!(models_of(&json!({ "model": "" })).is_empty());
    }

    #[test]
    fn every_tool_id_is_unique() {
        let mut ids: Vec<&str> = TOOLS.iter().map(|t| t.id).collect();
        ids.sort();
        let len = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), len);
    }

    #[test]
    fn tool_paths_stay_under_home() {
        let root = home();
        for tool in TOOLS {
            let path = (tool.config)();
            assert!(path.starts_with(&root), "{} escapes HOME", tool.id);
        }
    }
}
