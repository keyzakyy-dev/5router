//! The five per-provider `auto-import` scanners (ADR-142).
//!
//! Each reads another application's own credential store on this machine and
//! reports what it found — nothing is written to the database here; the client
//! POSTs the result to the matching import route.
//!
//! | JS | Rust | Source of truth |
//! |---|---|---|
//! | `oauth/commandcode/auto-import` | [`commandcode`] | `~/.commandcode/auth.json` |
//! | `oauth/kiro/auto-import` | [`kiro`] | `~/.aws/sso/cache/*.json` + Kiro's `profile.json` |
//! | `oauth/cursor/auto-import` | [`cursor`] | Cursor's `state.vscdb` (`itemTable`) |
//! | `oauth/zed/auto-import` | [`zed`] | OS keyring via `secret-tool`/`security`/`powershell` |
//! | `oauth/xiaomi-mimo/auto-import` | [`xiaomi_mimo`] | `~/.local/share/mimocode/auth.json` |
//!
//! # Security notes
//!
//! * Every path is `$HOME`/`$XDG_*` plus **constant** segments; nothing from the
//!   request is ever part of a path.
//! * The scanners are read-only. A credential is returned to the caller (who is
//!   already an authenticated dashboard user, since these routes are not on the
//!   guard's public list) and never logged.
//! * Error text never contains a token: only which file was looked at and why it
//!   did not parse.
//! * Kiro's ARN is normalised to `us-east-1`, matching the source — the runtime
//!   gateway rejects another region.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".into()))
}

fn missing(message: impl Into<String>) -> Value {
    json!({"found": false, "error": message.into()})
}

/// A readable file's parsed JSON, or `None`.
fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Rust's `is_file` + read permission check, mirroring `fs.access(R_OK)`.
fn readable(path: &Path) -> bool {
    path.is_file() && std::fs::File::open(path).is_ok()
}

/// `normalize(value)` — a JSON string that itself parses to a string is
/// unwrapped; anything else is returned as stored.
fn normalize(raw: &str) -> String {
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::String(inner)) => inner,
        _ => raw.to_string(),
    }
}

// ------------------------------------------------------------- commandcode

pub fn commandcode() -> Value {
    let home = home();
    let mut candidates = vec![home.join(".commandcode").join("auth.json")];
    if cfg!(windows) {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Roaming"));
        candidates.push(appdata.join("commandcode").join("auth.json"));
    }

    let Some(path) = candidates.iter().find(|p| readable(p)) else {
        let list = candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return missing(format!(
            "Command Code auth file not found. Checked:\n{list}\n\nRun 'commandcode login' in your terminal first."
        ));
    };

    let Some(auth) = read_json(path) else {
        return missing("auth.json is not valid JSON. Please run 'commandcode login' again.");
    };
    let api_key = auth
        .get("apiKey")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    if api_key.is_empty() {
        return missing(
            "No apiKey found in ~/.commandcode/auth.json. Please run 'commandcode login'.",
        );
    }
    json!({
        "found": true,
        "apiKey": api_key,
        "userId": auth.get("userId").cloned().unwrap_or(Value::Null),
        "userName": auth.get("userName").cloned().unwrap_or(Value::Null),
        "keyName": auth.get("keyName").cloned().unwrap_or(Value::Null),
        "authenticatedAt": auth.get("authenticatedAt").cloned().unwrap_or(Value::Null),
        "source": path.to_string_lossy(),
    })
}

// -------------------------------------------------------------------- kiro

/// `arn:aws:codewhisperer:<region>:…` → the `us-east-1` form the gateway takes.
pub fn normalize_codewhisperer_arn(arn: &str) -> String {
    match arn.strip_prefix("arn:aws:codewhisperer:") {
        Some(rest) => match rest.find(':') {
            Some(idx) => format!("arn:aws:codewhisperer:us-east-1:{}", &rest[idx + 1..]),
            None => arn.to_string(),
        },
        None => arn.to_string(),
    }
}

fn kiro_profile_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if cfg!(windows) {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Roaming"));
        paths.push(
            appdata
                .join("Kiro")
                .join("User")
                .join("globalStorage")
                .join("kiro.kiroagent")
                .join("profile.json"),
        );
    }
    paths.push(
        home.join(".config")
            .join("Kiro")
            .join("User")
            .join("globalStorage")
            .join("kiro.kiroagent")
            .join("profile.json"),
    );
    paths
}

pub fn kiro() -> Value {
    let home = home();
    let cache = home.join(".aws").join("sso").join("cache");
    let Ok(entries) = std::fs::read_dir(&cache) else {
        return missing("AWS SSO cache not found. Please login to Kiro IDE first.");
    };
    let mut files: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    files.sort();

    // `kiro-auth-token.json` first, then every other `.json`.
    let mut ordered: Vec<String> = Vec::new();
    if files.iter().any(|f| f == "kiro-auth-token.json") {
        ordered.push("kiro-auth-token.json".into());
    }
    ordered.extend(
        files
            .iter()
            .filter(|f| *f != "kiro-auth-token.json" && f.ends_with(".json"))
            .cloned(),
    );

    let mut hit: Option<(String, Value)> = None;
    for file in &ordered {
        let Some(data) = read_json(&cache.join(file)) else {
            continue;
        };
        let token = data
            .get("refreshToken")
            .and_then(Value::as_str)
            .unwrap_or("");
        if token.starts_with("aorAAAAAG") {
            hit = Some((file.clone(), data));
            break;
        }
    }

    let Some((source, token_data)) = hit else {
        return missing("Kiro token not found in AWS SSO cache. Please login to Kiro IDE first.");
    };
    let refresh_token = token_data
        .get("refreshToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // IDC tokens carry a `clientIdHash` pointing at the client registration.
    let mut client_id: Option<String> = None;
    let mut client_secret: Option<String> = None;
    if let Some(hash) = token_data.get("clientIdHash").and_then(Value::as_str) {
        if let Some(client) = read_json(&cache.join(format!("{hash}.json"))) {
            if let (Some(id), Some(secret)) = (
                client.get("clientId").and_then(Value::as_str),
                client.get("clientSecret").and_then(Value::as_str),
            ) {
                client_id = Some(id.to_string());
                client_secret = Some(secret.to_string());
            }
        }
    }

    let mut profile_arn: Option<String> = None;
    for path in kiro_profile_paths(&home) {
        let Some(profile) = read_json(&path) else {
            continue;
        };
        if let Some(arn) = profile.get("arn").and_then(Value::as_str) {
            profile_arn = Some(normalize_codewhisperer_arn(arn));
            break;
        }
    }

    json!({
        "found": true,
        "refreshToken": refresh_token,
        "source": source,
        "clientId": client_id,
        "clientSecret": client_secret,
        "region": token_data.get("region").cloned().unwrap_or(Value::Null),
        "authMethod": token_data.get("authMethod").cloned().unwrap_or(Value::Null),
        "profileArn": profile_arn,
    })
}

// ------------------------------------------------------------------ cursor

const ACCESS_TOKEN_KEYS: [&str; 2] = ["cursorAuth/accessToken", "cursorAuth/token"];
const MACHINE_ID_KEYS: [&str; 3] = [
    "storage.serviceMachineId",
    "storage.machineId",
    "telemetry.machineId",
];

pub fn cursor_db_paths(home: &Path) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        return vec![
            home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb"),
            home.join(
                "Library/Application Support/Cursor - Insiders/User/globalStorage/state.vscdb",
            ),
        ];
    }
    if cfg!(windows) {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Roaming"));
        let local = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Local"));
        return vec![
            appdata.join("Cursor/User/globalStorage/state.vscdb"),
            appdata.join("Cursor - Insiders/User/globalStorage/state.vscdb"),
            local.join("Cursor/User/globalStorage/state.vscdb"),
            local.join("Programs/Cursor/User/globalStorage/state.vscdb"),
        ];
    }
    vec![
        home.join(".config/Cursor/User/globalStorage/state.vscdb"),
        home.join(".config/cursor/User/globalStorage/state.vscdb"),
    ]
}

/// Cursor appears installed: a `cursor` on PATH, or its `.desktop` file.
pub fn cursor_installed(home: &Path) -> bool {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(':') {
            if !dir.is_empty() && Path::new(dir).join("cursor").is_file() {
                return true;
            }
        }
    }
    home.join(".local/share/applications/cursor.desktop")
        .is_file()
}

/// Read one `itemTable` value from a VS Code state database.
///
/// The file is opened through the crate's own SQLite driver: no external
/// `sqlite3` binary and no native addon is needed, and the connection is
/// read-only by construction (the query is a single `SELECT`).
fn item_table_value(db_path: &Path, key: &str) -> Option<String> {
    let db = db_sqlite::Database::open(db_path).ok()?;
    let rows = db
        .all(
            "SELECT value FROM itemTable WHERE key = ? LIMIT 1",
            &[Value::from(key)],
        )
        .ok()?;
    rows.first()
        .and_then(|row| row.get("value"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

pub fn cursor() -> Value {
    let home = home();
    let candidates = cursor_db_paths(&home);
    let Some(db_path) = candidates.iter().find(|p| readable(p)) else {
        let list = candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return missing(format!(
            "Cursor database not found. Checked locations:\n{list}\n\nMake sure Cursor IDE is installed and opened at least once."
        ));
    };

    if cfg!(target_os = "linux") && !cursor_installed(&home) {
        return missing(
            "Cursor config files found but Cursor IDE does not appear to be installed. Skipping auto-import.",
        );
    }

    let mut access_token: Option<String> = None;
    for key in ACCESS_TOKEN_KEYS {
        if let Some(raw) = item_table_value(db_path, key) {
            if !raw.is_empty() {
                access_token = Some(normalize(&raw));
                break;
            }
        }
    }
    let mut machine_id: Option<String> = None;
    for key in MACHINE_ID_KEYS {
        if let Some(raw) = item_table_value(db_path, key) {
            if !raw.is_empty() {
                machine_id = Some(normalize(&raw));
                break;
            }
        }
    }

    if let (Some(token), Some(machine)) = (&access_token, &machine_id) {
        return json!({
            "found": true,
            "accessToken": token,
            "machineId": machine,
        });
    }
    // The source's "paste it manually" answer.
    json!({
        "found": false,
        "windowsManual": true,
        "dbPath": db_path.to_string_lossy(),
    })
}

// --------------------------------------------------------------------- zed

pub const ZED_DEFAULT_CREDENTIALS_URL: &str = "https://zed.dev";
pub const ZED_KEYRING_LABEL: &str = "zed-github-account";

fn zed_settings_paths(home: &Path) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        return vec![home.join("Library/Application Support/Zed/settings.json")];
    }
    if cfg!(windows) {
        let local = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Local"));
        return vec![local.join("Zed/settings.json")];
    }
    let xdg = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home.join(".config"));
    vec![xdg.join("zed/settings.json")]
}

pub fn zed_credentials_url(home: &Path) -> String {
    for path in zed_settings_paths(home) {
        let Some(settings) = read_json(&path) else {
            continue;
        };
        for key in ["credentials_url", "server_url"] {
            if let Some(url) = settings
                .get(key)
                .and_then(Value::as_str)
                .filter(|u| !u.is_empty())
            {
                return url.trim_end_matches('/').to_string();
            }
        }
    }
    ZED_DEFAULT_CREDENTIALS_URL.to_string()
}

fn zed_db_paths(home: &Path) -> Vec<PathBuf> {
    let channels = ["0-global", "0-stable", "0-preview"];
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Zed/db")
    } else if cfg!(windows) {
        std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Local"))
            .join("Zed/db")
    } else {
        std::env::var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join(".local").join("share"))
            .join("zed/db")
    };
    channels
        .iter()
        .map(|c| base.join(c).join("db.sqlite"))
        .collect()
}

pub fn zed_system_id(home: &Path) -> Option<String> {
    for db_path in zed_db_paths(home) {
        if !readable(&db_path) {
            continue;
        }
        let Ok(db) = db_sqlite::Database::open(&db_path) else {
            continue;
        };
        let Ok(rows) = db.all(
            "SELECT value FROM kv_store WHERE key = 'system_id' LIMIT 1",
            &[],
        ) else {
            continue;
        };
        if let Some(value) = rows
            .first()
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            return Some(value);
        }
    }
    None
}

/// `parseSecretToolSearch` — attributes often land on stderr, so both streams
/// are searched. Returns `(username, label, secret)`.
pub fn parse_secret_tool_search(text: &str) -> (Option<String>, Option<String>, Option<String>) {
    let find = |needle: &str| -> Option<String> {
        text.lines()
            .find(|l| l.trim_start().starts_with(needle))
            .and_then(|l| l.split_once('='))
            .map(|(_, v)| v.trim().to_string())
    };
    let username = text
        .split("attribute.username")
        .nth(1)
        .and_then(|rest| rest.split_once('='))
        .map(|(_, v)| v.split_whitespace().next().unwrap_or("").to_string())
        .filter(|v| !v.is_empty());
    let label = find("label");
    let secret = find("secret");
    (username, label, secret)
}

fn run(cmd: &str, args: &[&str], timeout_ms: u64) -> Option<(String, String)> {
    let mut child = std::process::Command::new(cmd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
    let out = child.wait_with_output().ok()?;
    Some((
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

/// Linux: `secret-tool` (libsecret) — the same two-step lookup the source does.
///
/// `search --all` prints attributes on stderr and `label`/`secret` on stdout; a
/// match is any entry with both a username and a secret.
fn read_linux_credentials(credentials_url: &str) -> Result<(String, String), String> {
    let Some((stdout, stderr)) = run(
        "secret-tool",
        &["search", "--all", "url", credentials_url],
        8000,
    ) else {
        return Err("secret-tool not found (install libsecret / secret-tools)".into());
    };
    let (username, _label, secret) = parse_secret_tool_search(&format!("{stderr}\n{stdout}"));
    if let (Some(user), Some(sec)) = (username, secret) {
        return Ok((user, sec));
    }

    // Step 2: the secret alone, then the username from a second search.
    let Some((lookup_out, _)) = run("secret-tool", &["lookup", "url", credentials_url], 8000)
    else {
        return Err("secret-tool not found (install libsecret / secret-tools)".into());
    };
    let access_token = lookup_out.trim().to_string();
    if access_token.is_empty() {
        return Err("Empty Zed keyring secret".into());
    }
    let Some((search_out, search_err)) = run(
        "secret-tool",
        &["search", "--all", "url", credentials_url],
        8000,
    ) else {
        return Err("Failed to read Linux keyring".into());
    };
    match parse_secret_tool_search(&format!("{search_err}\n{search_out}")).0 {
        Some(user) => Ok((user, access_token)),
        None => Err("Zed keyring entry missing username (user id)".into()),
    }
}

/// macOS: `security find-internet-password -s <server> -g`. The `-g` flag prints
/// the password to stderr as `password: "…"`; the account is the `acct` blob.
fn read_mac_credentials(credentials_url: &str) -> Result<(String, String), String> {
    let stripped = credentials_url
        .split_once("://")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_else(|| credentials_url.to_string());
    let mut servers = vec![credentials_url.to_string(), stripped, "zed.dev".to_string()];
    servers.dedup();

    let mut last_error: Option<String> = None;
    for server in servers {
        let Some((stdout, stderr)) = run(
            "security",
            &["find-internet-password", "-s", &server, "-g"],
            8000,
        ) else {
            continue;
        };
        let combined = format!("{stdout}\n{stderr}");
        let password = combined.lines().find_map(|line| {
            let value = line.trim_start().strip_prefix("password:")?;
            let value = value.trim();
            // Empty password prints as `password: ` — falsy in the source.
            if value.is_empty() {
                return Some(String::new());
            }
            let inner = value.strip_prefix('"')?.strip_suffix('"')?;
            Some(unescape_security_password(inner))
        });
        let account = combined
            .split("\"acct\"<blob>=")
            .nth(1)
            .and_then(|rest| rest.strip_prefix('"'))
            .and_then(|rest| rest.split_once('"'))
            .map(|(v, _)| v.to_string())
            .or_else(|| {
                // `"acct"<blob>=0x… "name"` — the hex form carries the string after it.
                let idx = combined.find("\"acct\"<blob>=0x")?;
                let rest = combined[idx..].split('"').nth(1)?;
                let after = rest.split_once("\"")?.1;
                after.split_once('"').map(|(v, _)| v.to_string())
            });
        match (password, account) {
            (Some(p), Some(a)) if !p.is_empty() => return Ok((a, p)),
            (Some(p), None) if !p.is_empty() => {
                last_error =
                    Some("Found Zed keychain password but missing account (user id)".into());
            }
            _ => {}
        }
    }
    Err(last_error.unwrap_or_else(|| "Zed credentials not found in macOS Keychain".into()))
}

/// `unescapeSecurityPassword` — `security` escapes `\` and `"` in the dump.
fn unescape_security_password(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Windows: Credential Manager through PowerShell + `CredRead` P/Invoke. The
/// secret is never passed on a command line — only the target name is.
fn read_windows_credentials(credentials_url: &str) -> Result<(String, String), String> {
    let target = format!("zed:url={credentials_url}");
    // A single-quoted PowerShell literal: `'` is doubled, nothing else expands.
    let quoted = format!("'{}'", target.replace('\'', "''"));
    let script = r#"
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public class ZedCred {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
  public struct CREDENTIAL {
    public uint Flags; public uint Type; public string TargetName; public string Comment;
    public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
    public uint CredentialBlobSize; public IntPtr CredentialBlob; public uint Persist;
    public uint AttributeCount; public IntPtr Attributes; public string TargetAlias; public string UserName;
  }
  [DllImport("advapi32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
  public static extern bool CredRead(string target, uint type, uint reservedFlag, out IntPtr credentialPtr);
  [DllImport("advapi32.dll", SetLastError = true)]
  public static extern void CredFree(IntPtr buffer);
  public static string Read(string target) {
    IntPtr p;
    if (!CredRead(target, 1, 0, out p)) return null;
    try {
      var c = (CREDENTIAL)Marshal.PtrToStructure(p, typeof(CREDENTIAL));
      string secret = "";
      if (c.CredentialBlob != IntPtr.Zero && c.CredentialBlobSize > 0) {
        byte[] bytes = new byte[c.CredentialBlobSize];
        Marshal.Copy(c.CredentialBlob, bytes, 0, (int)c.CredentialBlobSize);
        secret = Encoding.UTF8.GetString(bytes);
      }
      return (c.UserName ?? "") + "\n" + secret;
    } finally { CredFree(p); }
  }
}
"@
$r = [ZedCred]::Read(TARGET)
if ($null -eq $r) { exit 2 }
Write-Output $r
"#
    .replace("TARGET", &quoted)
    .trim()
    .to_string();

    let Some((stdout, _)) = run(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", &script],
        15000,
    ) else {
        return Err("Zed credentials not found in Windows Credential Manager".into());
    };
    let text = stdout.trim_start_matches('\u{feff}');
    let Some((user_id, access_token)) = text.split_once('\n') else {
        return Err("Malformed Windows credential payload".into());
    };
    let user_id = user_id.trim();
    let access_token = access_token.trim_end_matches(['\r', '\n']);
    if user_id.is_empty() || access_token.is_empty() {
        return Err("Windows Credential Manager entry missing username or secret".into());
    }
    Ok((user_id.to_string(), access_token.to_string()))
}

/// `readZedIdeCredentials()`.
pub fn zed() -> Value {
    let home = home();
    let credentials_url = zed_credentials_url(&home);
    let platform_supported = cfg!(any(target_os = "linux", target_os = "macos", windows));
    if !platform_supported {
        return json!({
            "found": false,
            "error": format!(
                "Zed auto-import is not supported on platform {}",
                std::env::consts::OS
            ),
            "credentialsUrl": credentials_url,
        });
    }

    let pair = if cfg!(target_os = "linux") {
        read_linux_credentials(&credentials_url)
    } else if cfg!(target_os = "macos") {
        read_mac_credentials(&credentials_url)
    } else {
        read_windows_credentials(&credentials_url)
    };

    let (user_id, access_token) = match pair {
        Ok(v) => v,
        Err(error) => {
            return json!({
                "found": false,
                "error": error,
                "credentialsUrl": credentials_url,
            })
        }
    };
    if user_id.is_empty() || access_token.is_empty() {
        return json!({
            "found": false,
            "error": "Zed IDE session not found in the system keyring. Sign in to Zed, then retry.",
            "credentialsUrl": credentials_url,
        });
    }
    let system_id = zed_system_id(&home).unwrap_or_else(random_uuid);
    json!({
        "found": true,
        "userId": user_id,
        "accessToken": access_token,
        "systemId": system_id,
        "credentialsUrl": credentials_url,
    })
}

/// `randomUUID()` (v4) — no uuid dependency, the format is all that matters.
fn random_uuid() -> String {
    let mut bytes = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes))
        .is_err()
    {
        // Deterministic fallback: a clock-derived value, still 128 bits wide.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        bytes[..16].copy_from_slice(&now.to_le_bytes()[..16]);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

// ------------------------------------------------------------ xiaomi-mimo

pub fn xiaomi_auth_paths(home: &Path) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".local/share/mimocode/auth.json")];
    if cfg!(windows) {
        let appdata = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home.join("AppData").join("Roaming"));
        paths.push(appdata.join("Xiaomi MiMo").join("auth.json"));
    }
    if cfg!(target_os = "macos") {
        paths.push(home.join("Library/Application Support/mimocode/auth.json"));
    }
    paths
}

pub fn xiaomi_mimo() -> Value {
    let home = home();
    let candidates = xiaomi_auth_paths(&home);
    let Some(path) = candidates.iter().find(|p| readable(p)) else {
        let list = candidates
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        return missing(format!(
            "Xiaomi MiMo Desktop auth file not found. Checked:\n{list}\n\nMake sure Xiaomi MiMo Desktop is installed and you are signed in."
        ));
    };
    let Some(auth) = read_json(path) else {
        return missing(
            "auth.json is not valid JSON. Please sign in to Xiaomi MiMo Desktop again.",
        );
    };
    let Some(xiaomi) = auth.get("xiaomi").filter(|v| v.get("key").is_some()) else {
        return missing(
            "No Xiaomi credentials found in auth.json. Please sign in to Xiaomi MiMo Desktop.",
        );
    };
    let key = xiaomi
        .get("key")
        .map(|v| match v {
            Value::String(s) => s.trim().to_string(),
            other => other.to_string().trim_matches('"').to_string(),
        })
        .unwrap_or_default();
    if !key.starts_with("sk-") {
        return missing("Xiaomi key does not appear to be a valid API key (expected sk- prefix).");
    }
    let metadata = xiaomi.get("metadata").cloned().unwrap_or(json!({}));
    let base_url = metadata
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("https://api.xiaomimimo.com/v1");
    // Account-session passToken from Desktop's cookie store (null while the
    // Desktop runs — its cookie DB is exclusively locked, the source's rule).
    let pass = crate::routes::xiaomi_mimo::read_desktop_pass_token();
    let (pt, uid_cookie, cuid) = match &pass {
        Some(p) => (
            p.get("passToken").cloned().unwrap_or(Value::Null),
            p.get("userId").cloned().unwrap_or(Value::Null),
            p.get("cUserId").cloned().unwrap_or(Value::Null),
        ),
        None => (Value::Null, Value::Null, Value::Null),
    };
    json!({
        "found": true,
        "apiKey": key,
        "uid": metadata.get("uid").cloned().unwrap_or(Value::Null),
        "baseUrl": base_url,
        "source": path.to_string_lossy(),
        "mimoPassToken": pt,
        "mimoUserId": uid_cookie,
        "mimoCUserId": cuid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codewhisperer_arn_normalizes_to_us_east_1() {
        assert_eq!(
            normalize_codewhisperer_arn("arn:aws:codewhisperer:eu-west-1:123:profile/abc"),
            "arn:aws:codewhisperer:us-east-1:123:profile/abc"
        );
        assert_eq!(
            normalize_codewhisperer_arn("arn:aws:codewhisperer:us-east-1:1:p"),
            "arn:aws:codewhisperer:us-east-1:1:p"
        );
        assert_eq!(normalize_codewhisperer_arn("nope"), "nope");
    }

    #[test]
    fn secret_tool_output_parses_attributes_from_either_stream() {
        let text = "attribute.url = https://zed.dev\nattribute.username = 123\n[/60]\nlabel = zed-github-account\nsecret = tok_abc";
        let (username, label, secret) = parse_secret_tool_search(text);
        assert_eq!(username.as_deref(), Some("123"));
        assert_eq!(label.as_deref(), Some("zed-github-account"));
        assert_eq!(secret.as_deref(), Some("tok_abc"));
    }

    #[test]
    fn normalize_unwraps_a_json_string() {
        assert_eq!(normalize("\"abc\""), "abc");
        // A JSON object is not a string, so the raw text is kept.
        assert_eq!(normalize("{\"a\":1}"), "{\"a\":1}");
        assert_eq!(normalize("plain"), "plain");
    }

    #[test]
    fn random_uuid_has_the_v4_shape() {
        let id = random_uuid();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"));
    }

    #[test]
    fn cursor_paths_are_under_home() {
        let home = Path::new("/home/x");
        for path in cursor_db_paths(home) {
            assert!(path.starts_with(home), "{path:?}");
        }
    }
}
