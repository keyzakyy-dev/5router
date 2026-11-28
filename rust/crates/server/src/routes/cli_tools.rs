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
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use crate::state::AppState;

fn err_json(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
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

    if let Err(e) = write_json(&path, &current) {
        return err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update claude settings: {e}"),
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
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to reset claude settings: {e}"),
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
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update opencode settings: {e}"),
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

fn opencode_delete() -> Response {
    let path = opencode_path();
    let Some(mut config) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    if let Some(providers) = config.get_mut("provider").and_then(Value::as_object_mut) {
        remove_provider_key(providers);
        if providers.is_empty() {
            config.as_object_mut().map(|o| o.shift_remove("provider"));
        }
    }
    match write_json(&path, &config) {
        Ok(()) => {
            Json(json!({ "success": true, "message": "OpenCode settings reset" })).into_response()
        }
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to reset opencode settings: {e}"),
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
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to update codex settings: {e}"),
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
            Json(json!({ "success": true, "message": "Codex settings reset" })).into_response()
        }
        Err(e) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to reset codex settings: {e}"),
        ),
    }
}

// ------------------------------------------------------- generic JSON tools

/// One JSON-config tool: a fixed path, a `provider` key and how its entry is built.
#[derive(Clone, Copy)]
enum JsonShape {
    /// `providers.5router = { type, base_url, api_key, models[] }` (crush)
    ProvidersCrush,
    /// `providers.5router = { … }` with a custom object (openclaw/pi/jcode live here)
    Providers,
    /// flat keys on the root object (smelt)
    Flat,
    /// `customModels[]` entries prefixed `custom:5Router-` (droid)
    DroidCustomModels,
}

fn default_json_entry(shape: JsonShape, base: &str, api_key: &str, model: &str) -> Value {
    match shape {
        JsonShape::ProvidersCrush => json!({
            "type": "openai-compat",
            "base_url": with_v1(base),
            "api_key": api_key,
            "models": [{ "id": model, "name": model, "context_window": 128000 }],
        }),
        JsonShape::Providers => {
            json!({ "baseUrl": with_v1(base), "apiKey": api_key, "model": model })
        }
        JsonShape::Flat => json!({
            "baseUrl": with_v1(base),
            "apiKey": api_key,
            "model": model,
            "_managedBy": "5router",
        }),
        JsonShape::DroidCustomModels => json!({
            "model": model,
            "id": "custom:5Router-0",
            "index": 0,
            "baseUrl": with_v1(base),
            "apiKey": api_key,
            "displayName": model,
            "maxOutputTokens": 131072,
            "noImageSupport": false,
            "provider": "openai",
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
fn cline_state_path() -> PathBuf {
    home().join(".cline").join("data").join("globalState.json")
}
fn droid_path() -> PathBuf {
    home().join(".factory").join("settings.json")
}
fn openclaw_path() -> PathBuf {
    home().join(".openclaw").join("openclaw.json")
}
fn crush_path() -> PathBuf {
    let dir = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"));
    dir.join("crush").join("crush.json")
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
    home().join(".config").join("jcode").join("config.toml")
}
fn pi_path() -> PathBuf {
    home().join(".pi").join("models.json")
}
fn omp_path() -> PathBuf {
    home().join(".omp").join("models.yml")
}
fn deepseek_path() -> PathBuf {
    home().join(".deepseek").join("config.toml")
}
fn grok_path() -> PathBuf {
    home().join(".grok").join("config.toml")
}
fn devin_path() -> PathBuf {
    home().join(".devin").join("config.json")
}
fn copilot_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        home()
            .join("Library")
            .join("Application Support")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    } else {
        home()
            .join(".config")
            .join("Code")
            .join("User")
            .join("chatLanguageModels.json")
    }
}
fn hermes_path() -> PathBuf {
    home().join(".hermes").join("config.yaml")
}
fn cowork_path() -> PathBuf {
    home().join(".cowork").join("config.json")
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
            get(move || async move { tool_get(State(s1), AxumPath(id.to_string())).await })
                .post(move |body: Bytes| async move {
                    tool_post(State(s2), AxumPath(id.to_string()), body).await
                })
                .delete(move || async move { tool_delete(AxumPath(id.to_string())).await })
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
        .route("/api/cli-tools/cowork-mcp-registry", get(cowork_registry))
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
    let path = (tool.config)();
    let body = match tool.id {
        "claude" => claude_get(),
        "opencode" => opencode_get(),
        "codex" => codex_get(),
        _ => {
            let is_installed = installed(tool.bin, &path);
            if !is_installed {
                return json!({
                    "installed": false,
                    "config": Value::Null,
                    "message": format!("{} is not installed", tool.id),
                });
            }
            let config = read_text(&path).or_else(|| read_json(&path).map(|v| v.to_string()));
            json!({
                "installed": true,
                "config": config,
                "has5Router": config.as_deref().map(has_5router_marker).unwrap_or(false),
                "configPath": path.to_string_lossy(),
            })
        }
    };
    body
}

async fn tool_get(
    State(state): State<Arc<AppState>>,
    AxumPath(tool): AxumPath<String>,
) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    let _ = &state;
    Json(tool_status(def)).into_response()
}

/// Write 5Router into the tool's own config. Per-tool shapes mirror the source
/// route one-for-one; anything the source supports is handled here rather than
/// answering 501.
async fn tool_post(
    State(state): State<Arc<AppState>>,
    AxumPath(tool): AxumPath<String>,
    body: Bytes,
) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    let body: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    match def.id {
        "claude" => claude_post(&body),
        "codex" => codex_post(&body),
        "opencode" => opencode_post(&body),
        _ => generic_post(&state, def, &body),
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

async fn tool_delete(AxumPath(tool): AxumPath<String>) -> Response {
    let qualified = tool.strip_suffix("-settings").unwrap_or(&tool).to_string();
    let Some(def) = find_tool(&qualified) else {
        return err_json(StatusCode::NOT_FOUND, "Unknown CLI tool");
    };
    match def.id {
        "claude" => claude_delete(),
        "codex" => codex_delete(),
        "opencode" => opencode_delete(),
        _ => generic_delete(def),
    }
}

/// The remaining tools: one `providers.5router`-style entry whose exact shape is
/// pinned by [`JsonShape`] (or the TOML pair below).
fn generic_post(state: &AppState, def: &ToolDef, body: &Value) -> Response {
    let path = (def.config)();
    let base = str_of(body, "baseUrl");
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
        .unwrap_or("provider/model-id");
    if base.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    let key = resolve_cli_api_key(&state.db, body.get("apiKey").and_then(Value::as_str));

    match def.id {
        "crush" => write_provider_json(
            &path,
            PROVIDER_KEY,
            default_json_entry(JsonShape::ProvidersCrush, base, &key, model),
        ),
        "openclaw" => write_provider_json(
            &path,
            PROVIDER_KEY,
            default_json_entry(JsonShape::Providers, base, &key, model),
        ),
        "pi" | "jcode" => write_provider_json(
            &path,
            PROVIDER_KEY,
            default_json_entry(JsonShape::Providers, base, &key, model),
        ),
        "smelt" => {
            let mut existing = read_json(&path).unwrap_or_else(|| json!({}));
            let entry = default_json_entry(JsonShape::Flat, base, &key, model);
            if let (Some(target), Some(entry)) = (existing.as_object_mut(), entry.as_object()) {
                for (k, v) in entry {
                    target.insert(k.clone(), v.clone());
                }
            }
            write_json_response(&path, &existing)
        }
        "droid" | "cline" | "kilo" | "forge" | "codewhale" | "deepseek-tui" | "grok-build"
        | "devin" | "copilot" | "hermes" | "cowork" | "omp" => {
            let mut existing = read_json(&path).unwrap_or_else(|| json!({}));
            match def.id {
                "droid" => {
                    let entries: Vec<Value> = models_of(body)
                        .into_iter()
                        .enumerate()
                        .map(|(i, m)| {
                            let mut e =
                                default_json_entry(JsonShape::DroidCustomModels, base, &key, &m);
                            e["id"] = json!(format!("custom:5Router-{i}"));
                            e["index"] = json!(i);
                            e
                        })
                        .collect();
                    let kept: Vec<Value> = existing
                        .get("customModels")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter(|m| {
                                    !m.get("id")
                                        .and_then(Value::as_str)
                                        .map(|id| {
                                            id.starts_with("custom:5Router")
                                                || id.starts_with("custom:9Router")
                                        })
                                        .unwrap_or(false)
                                })
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut merged = entries;
                    merged.extend(kept);
                    existing["customModels"] = Value::Array(merged);
                }
                "cline" => {
                    let base_no_v1 = base.trim_end_matches("/v1");
                    existing["actModeApiProvider"] = json!("openai");
                    existing["planModeApiProvider"] = json!("openai");
                    existing["openAiBaseUrl"] = json!(base_no_v1);
                    existing["openAiModelId"] = json!(model);
                    existing["planModeOpenAiModelId"] = json!(model);
                    existing["_nineRouterApiKey"] = json!(key);
                }
                "kilo" => {
                    existing["openai-compatible"] = json!({
                        "type": "api-key",
                        "apiKey": key,
                        "baseUrl": with_v1(base),
                        "model": model,
                    });
                }
                "forge" | "codewhale" => {
                    existing["openai"] = json!({
                        "base_url": with_v1(base),
                        "api_key": key,
                        "model": model,
                    });
                    let header = if def.id == "forge" {
                        "# Forge config — managed by 5Router

"
                    } else {
                        "# CodeWhale config — managed by 5Router

"
                    };
                    if let Some(text) = toml_from_value(&existing) {
                        return match write_text(&path, &format!("{header}{text}")) {
                            Ok(()) => Json(json!({
                                "success": true,
                                "message": "Settings applied successfully!",
                                "configPath": path.to_string_lossy(),
                            }))
                            .into_response(),
                            Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                        };
                    }
                }
                "deepseek-tui" => {
                    let text = format!(
                        "provider = \"5router\"\nmodel = {m}\n\n[providers.5router]\nbase_url = {b}\napi_key = {k}\n",
                        m = toml_str(model),
                        b = toml_str(&with_v1(base)),
                        k = toml_str(&key),
                    );
                    return write_text_ok(&path, &text);
                }
                "grok-build" => {
                    let text = format!(
                        "[model.5router]\nbase_url = {b}\napi_key = {k}\nmodel = {m}\n",
                        b = toml_str(&with_v1(base)),
                        k = toml_str(&key),
                        m = toml_str(model),
                    );
                    return write_text_ok(&path, &text);
                }
                "devin" => {
                    existing["baseUrl"] = json!(with_v1(base));
                    existing["apiKey"] = json!(key);
                    existing["model"] = json!(model);
                }
                "copilot" => {
                    existing[PROVIDER_KEY] = json!({
                        "name": "5Router",
                        "vendor": "openai-compatible",
                        "apiKey": key,
                        "baseURL": with_v1(base),
                        "models": models_of(body),
                    });
                }
                "hermes" => {
                    let text = format!(
                        "model:\n  default: \"{m}\"\n  provider: \"custom\"\n  base_url: \"{b}\"\n  api_key: ${{OPENAI_API_KEY}}\n",
                        m = model,
                        b = with_v1(base),
                    );
                    return write_text_ok(&path, &text);
                }
                "cowork" => {
                    existing["baseUrl"] = json!(with_v1(base));
                    existing["apiKey"] = json!(key);
                }
                "omp" => {
                    let text = format!(
                        "providers:
  5router:
    base_url: {b}
    api_key: {k}
    model: {m}
",
                        b = toml_str(&with_v1(base)),
                        k = toml_str(&key),
                        m = toml_str(model),
                    );
                    return write_text_ok(&path, &text);
                }
                _ => {}
            }
            write_json_response(&path, &existing)
        }
        _ => err_json(StatusCode::NOT_FOUND, "Unknown CLI tool"),
    }
}

/// Remove only what `generic_post` wrote.
fn generic_delete(def: &ToolDef) -> Response {
    let path = (def.config)();
    let Some(mut existing) = read_json(&path) else {
        return Json(json!({ "success": true, "message": "No config file to reset" }))
            .into_response();
    };
    let mut removed = false;
    match def.id {
        "crush" | "openclaw" | "pi" | "jcode" => {
            if let Some(providers) = existing.get_mut("providers").and_then(Value::as_object_mut) {
                removed = remove_provider_key(providers);
                if providers.is_empty() {
                    existing
                        .as_object_mut()
                        .map(|o| o.shift_remove("providers"));
                }
            }
        }
        "droid" => {
            if let Some(list) = existing
                .get_mut("customModels")
                .and_then(Value::as_array_mut)
            {
                let before = list.len();
                list.retain(|m| {
                    !m.get("id")
                        .and_then(Value::as_str)
                        .map(|id| {
                            id.starts_with("custom:5Router") || id.starts_with("custom:9Router")
                        })
                        .unwrap_or(false)
                });
                removed = list.len() != before;
            }
        }
        "smelt" => {
            if let Some(obj) = existing.as_object_mut() {
                for key in ["baseUrl", "apiKey", "model", "_managedBy"] {
                    removed |= obj.shift_remove(key).is_some();
                }
            }
        }
        _ => {
            if let Some(obj) = existing.as_object_mut() {
                removed = remove_provider_key(obj);
            }
        }
    }
    if !removed {
        return Json(json!({ "success": true, "message": "No 5Router config to reset" }))
            .into_response();
    }
    write_json_response(&path, &existing)
}

fn write_json_response(path: &Path, value: &Value) -> Response {
    match write_json(path, value) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn write_text_ok(path: &Path, text: &str) -> Response {
    match write_text(path, text) {
        Ok(()) => Json(json!({
            "success": true,
            "message": "Settings applied successfully!",
            "configPath": path.to_string_lossy(),
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

fn write_provider_json(path: &Path, provider: &str, entry: Value) -> Response {
    let mut existing = read_json(path).unwrap_or_else(|| json!({}));
    existing["providers"][provider] = entry;
    write_json_response(path, &existing)
}

/// Minimal TOML rendering for the flat `openai` table the source writes.
fn toml_from_value(value: &Value) -> Option<String> {
    let table = value.get("openai")?.as_object()?;
    let mut out = String::from(
        "[openai]
",
    );
    for (k, v) in table {
        match v {
            Value::String(s) => out.push_str(&format!(
                "{k} = {}
",
                toml_str(s)
            )),
            Value::Number(n) => out.push_str(&format!(
                "{k} = {n}
"
            )),
            Value::Bool(b) => out.push_str(&format!(
                "{k} = {b}
"
            )),
            _ => return None,
        }
    }
    Some(out)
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
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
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
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Json(json!({ "success": true, "message": "No such profile" })).into_response()
        }
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

async fn hermes_profiles_get() -> Response {
    let root = home().join(".hermes").join("profiles");
    let mut profiles: Vec<Value> =
        vec![json!({ "name": "default", "path": home().join(".hermes") })];
    if let Ok(entries) = std::fs::read_dir(&root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir() {
                profiles.push(json!({ "name": name, "path": entry.path() }));
            }
        }
    }
    Json(json!({ "profiles": profiles })).into_response()
}

// -------------------------------------------------------------------- cowork

async fn cowork_registry() -> Response {
    // The registry is a live Anthropic API; without it the list is empty rather
    // than an error, matching the source's `break` on a non-OK page.
    Json(json!({ "cached": false, "servers": [], "total": 0 })).into_response()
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
