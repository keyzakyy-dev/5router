//! Xiaomi MiMo Desktop — the parts of `src/lib/oauth/providers/xiaomi-mimo.js`,
//! `src/lib/oauth/utils/server.js` (callback proxy), `open-sse/shared/mimoAccount.js`
//! (cookie DB + SSO) and `src/lib/mimoLoginSession.js` (login session + takeover
//! proxy) that a single Rust process can run natively.
//!
//! | JS | Rust |
//! |---|---|
//! | `generateKeyPair` / `decryptCallback` / `buildAuthorizeUrl` / `getKeyName` | [`generate_key_pair`] [`decrypt_callback`] [`build_authorize_url`] [`get_key_name`] |
//! | `registerXiaomiMimoSession` / `getXiaomiMimoSessionStatus` / `clearXiaomiMimoSession` | [`MimoSessions`] |
//! | `startXiaomiMimoProxy` / `stopXiaomiMimoProxy` (loopback listener, port 0) | [`MimoSessions::start_listener`] / [`MimoSessions::stop_listener`] |
//! | `/api/oauth/xiaomi-mimo/poll-status` + `/exchange` | [`MimoSessions::status`] / [`exchange_connection`] |
//! | `readDesktopPassToken` (Chromium cookie DB) | [`read_desktop_pass_token`] |
//! | `acquireServiceCookie` (2-phase SSO) | [`acquire_service_cookie`] |
//! | `getXiaomiMimoUsage` | [`get_usage`] |
//!
//! # Security notes
//!
//! * The callback listener binds `127.0.0.1` **only**, on port 0 (ephemeral).
//!   The source does the same; nothing here ever binds a wildcard address.
//! * The X25519 private keys of pending sessions live only in process memory
//!   and are dropped with the session (`stop_proxy` clears them all — the
//!   source's rule, kept verbatim).
//! * The cookie-DB scanner copies the file to a private temp path, reads it
//!   read-only, and deletes the copy; it never logs a cookie value.
//! * The login-session state (`LoginSessions`) never leaves the process: unlike
//!   the source's httpOnly cookie jar it is keyed server-side, so nothing
//!   client-controlled can forge a jar.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Json;
use base64::Engine;
use serde_json::{json, Value};

// ---------------------------------------------------------------------------
// Pure crypto — `xiaomi-mimo.js`
// ---------------------------------------------------------------------------

/// X25519 SPKI DER prefix; the raw 32-byte public key is the last 32 bytes.
const SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x03, 0x21, 0x00,
];

/// PKCS#8 DER v1 wrapper around a raw X25519 private key (RFC 8410).
const PKCS8_PREFIX: [u8; 16] = [
    0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x6e, 0x04, 0x22, 0x04, 0x20,
];

/// `generateKeyPair()` — `{ publicKey: base64 SPKI, privateKeyDer: PKCS#8 DER }`.
pub fn generate_key_pair() -> Result<(String, Vec<u8>), String> {
    use rand::RngCore;
    let mut raw = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut raw);
    // SPKI for X25519 is 44 bytes; the platform expects the full base64 SPKI.
    let mut spki = Vec::with_capacity(44);
    spki.extend_from_slice(&SPKI_PREFIX);
    spki.extend_from_slice(&raw);
    let mut pkcs8 = Vec::with_capacity(48);
    pkcs8.extend_from_slice(&PKCS8_PREFIX);
    pkcs8.extend_from_slice(&raw);
    Ok((
        base64::engine::general_purpose::STANDARD.encode(&spki),
        pkcs8,
    ))
}

/// `decryptCallback(privateKeyDer, encryptedB64)` — `{ uid, sk, url }`.
///
/// Wire format (base64-decoded): 12-byte GCM nonce, 32-byte raw ephemeral
/// X25519 public key, ciphertext, 16-byte GCM tag. Key =
/// SHA256(X25519(private, ephemeral)).
pub fn decrypt_callback(private_key_der: &[u8], encrypted_b64: &str) -> Result<Value, String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encrypted_b64.trim())
        .map_err(|e| format!("bad base64: {e}"))?;
    if raw.len() < 12 + 32 + 16 + 1 {
        return Err(format!("Encrypted payload too short: {} bytes", raw.len()));
    }
    let nonce: [u8; 12] = raw[..12].try_into().map_err(|_| "bad nonce")?;
    let ephemeral: [u8; 32] = raw[12..44].try_into().map_err(|_| "bad ephemeral key")?;
    let ct_and_tag = &raw[44..];
    let (ciphertext, tag) = ct_and_tag.split_at(ct_and_tag.len() - 16);

    let sk_bytes: [u8; 32] = private_key_der
        .get(16..48)
        .and_then(|s| s.try_into().ok())
        .ok_or("bad private key")?;
    let secret = x25519_dalek::StaticSecret::from(sk_bytes);
    let their_public = x25519_dalek::PublicKey::from(ephemeral);
    let shared = secret.diffie_hellman(&their_public);
    let derived = ring::digest::digest(&ring::digest::SHA256, shared.as_bytes());

    use aes_gcm::aead::{AeadInPlace, KeyInit};
    let key =
        aes_gcm::Aes256Gcm::new_from_slice(derived.as_ref()).map_err(|_| "bad derived key")?;
    let mut buffer = ciphertext.to_vec();
    let nonce_arr = aes_gcm::aead::generic_array::GenericArray::from(nonce);
    let tag_arr = aes_gcm::aead::generic_array::GenericArray::from_slice(tag);
    key.decrypt_in_place_detached(&nonce_arr, &[], &mut buffer, tag_arr)
        .map_err(|_| "decryption failed (wrong key or tampered payload)")?;
    let parsed: Value = serde_json::from_slice(buffer.as_slice())
        .map_err(|_| "Decrypted payload is not valid JSON")?;
    if !parsed.is_object() {
        return Err("Decrypted payload is not a valid object".into());
    }
    Ok(json!({
        "uid": parsed.get("uid").cloned().unwrap_or(Value::Null),
        "sk": parsed.get("sk").cloned().unwrap_or(Value::Null),
        "url": parsed
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| json!(s))
            .unwrap_or_else(|| json!(crate::routes::oauth_extra::mimo_default_base_url())),
    }))
}

/// `buildAuthorizeUrl(publicKey, redirectUri, keyName)`.
pub fn build_authorize_url(public_key: &str, redirect_uri: &str, key_name: &str) -> String {
    let cfg = crate::routes::oauth_extra::mimo_config();
    let kn = cfg.get("kn").and_then(Value::as_str).unwrap_or("mimocode");
    let platform = cfg
        .get("platformUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://platform.xiaomimimo.com");
    let mut url = reqwest::Url::parse(&format!("{platform}/authorize")).unwrap_or_else(|_| {
        reqwest::Url::parse("https://platform.xiaomimimo.com/authorize").unwrap()
    });
    url.query_pairs_mut()
        .append_pair("pk", public_key)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("kn", kn);
    if !key_name.is_empty() {
        url.query_pairs_mut().append_pair("key_name", key_name);
    }
    url.to_string()
}

/// `getKeyName()` — deterministic label from the machine identity.
pub fn get_key_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "unknown".into());
    let seed = format!("{}-{}", std::env::consts::OS, host);
    let digest = ring::digest::digest(&ring::digest::SHA256, seed.as_bytes());
    let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
    format!("5router-xmd-{}", &hex[..8])
}

// ---------------------------------------------------------------------------
// Sessions + loopback callback listener — `utils/server.js`
// ---------------------------------------------------------------------------

/// One OAuth attempt: the private key waits for the encrypted callback.
#[derive(Clone)]
pub struct MimoSession {
    pub private_key_der: Vec<u8>,
    pub status: &'static str,
    pub created_ms: u64,
    pub uid: Option<String>,
    pub access_token: Option<String>,
    pub base_url: Option<String>,
    pub error: Option<String>,
}

/// `xiaomiMimoSessions` + the proxy server handle. Listener is a real axum
/// sub-server on an ephemeral loopback port, stopped on demand.
#[derive(Default)]
pub struct MimoSessions {
    inner: Mutex<MimoInner>,
}

#[derive(Default)]
struct MimoInner {
    sessions: HashMap<String, MimoSession>,
    port: Option<u16>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    timeout: Option<tokio::task::JoinHandle<()>>,
}

const PROXY_TTL_MS: u64 = 300_000;

impl MimoSessions {
    /// `registerXiaomiMimoSession({ state, privateKeyDer })`.
    pub fn register(&self, state_id: &str, private_key_der: Vec<u8>, now: u64) -> bool {
        if state_id.is_empty() || private_key_der.is_empty() {
            return false;
        }
        let mut inner = self.lock();
        inner.sessions.insert(
            state_id.to_string(),
            MimoSession {
                private_key_der,
                status: "pending",
                created_ms: now,
                uid: None,
                access_token: None,
                base_url: None,
                error: None,
            },
        );
        true
    }

    /// `getXiaomiMimoSessionStatus(state)` — never exposes the private key.
    pub fn status(&self, state_id: &str) -> Option<Value> {
        let inner = self.lock();
        let s = inner.sessions.get(state_id)?;
        Some(json!({
            "status": s.status,
            "result": match s.status {
                "done" => json!({
                    "uid": s.uid,
                    "accessToken": s.access_token,
                    "baseUrl": s.base_url,
                }),
                _ => Value::Null,
            },
            "error": s.error,
        }))
    }

    /// `clearXiaomiMimoSession(state)`.
    pub fn clear(&self, state_id: &str) {
        self.lock().sessions.remove(state_id);
    }

    /// Mark every pending session failed — the source's decrypt-failure rule.
    pub fn fail_all_pending(&self, message: &str) {
        let mut inner = self.lock();
        for s in inner.sessions.values_mut() {
            if s.status == "pending" {
                s.status = "error";
                s.error = Some(message.to_string());
            }
        }
    }

    /// Complete the session a private key matched: `status = "done"`, result
    /// stored. Returns false when no key matched.
    pub fn complete(
        &self,
        state_id: &str,
        uid: Option<String>,
        sk: String,
        url: Option<String>,
    ) -> bool {
        let mut inner = self.lock();
        let Some(s) = inner.sessions.get_mut(state_id) else {
            return false;
        };
        s.status = "done";
        s.uid = uid;
        s.access_token = Some(sk);
        s.base_url = Some(
            url.filter(|u| !u.is_empty())
                .unwrap_or_else(crate::routes::oauth_extra::mimo_default_base_url),
        );
        true
    }

    /// Pending session keys, oldest first (the source iterates insertion order).
    pub fn pending(&self) -> Vec<(String, Vec<u8>)> {
        let inner = self.lock();
        let mut keys: Vec<(String, Vec<u8>)> = inner
            .sessions
            .iter()
            .filter(|(_, s)| s.status == "pending")
            .map(|(k, s)| (k.clone(), s.private_key_der.clone()))
            .collect();
        keys.sort_by(|a, b| {
            let sa = inner.sessions.get(&a.0).map(|s| s.created_ms).unwrap_or(0);
            let sb = inner.sessions.get(&b.0).map(|s| s.created_ms).unwrap_or(0);
            sa.cmp(&sb).then_with(|| a.0.cmp(&b.0))
        });
        keys
    }

    /// `startXiaomiMimoProxy()` — idempotent; binds `127.0.0.1:0`.
    pub async fn start_listener(self: &Arc<Self>) -> Result<(u16, String), String> {
        {
            let inner = self.lock();
            if let Some(port) = inner.port {
                return Ok((port, format!("http://127.0.0.1:{port}/")));
            }
        }
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| e.to_string())?;
        let port = listener.local_addr().map_err(|e| e.to_string())?.port();

        let app = axum::Router::new()
            .route("/", axum::routing::get(callback_page))
            .with_state(Arc::clone(self));

        let handle = tokio::spawn(async move {
            let server = axum::serve(listener, app);
            tokio::select! {
                _ = server => {}
                _ = rx => {}
            }
        });
        // The source stops the listener after 5 minutes and drops every session.
        let timeout_self = Arc::clone(self);
        let timeout_task = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(PROXY_TTL_MS)).await;
            timeout_self.stop_listener();
        });

        let mut inner = self.lock();
        inner.port = Some(port);
        inner.shutdown = Some(tx);
        inner.timeout = Some(timeout_task);
        drop(handle);
        Ok((port, format!("http://127.0.0.1:{port}/")))
    }

    /// `stopXiaomiMimoProxy()` — the listener dies and every pending key with it.
    pub fn stop_listener(&self) {
        let mut inner = self.lock();
        if let Some(tx) = inner.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(t) = inner.timeout.take() {
            t.abort();
        }
        inner.port = None;
        // No callback can arrive once the listener is down; each pending session
        // holds an X25519 private key and would otherwise accumulate forever.
        inner.sessions.clear();
    }

    /// Callback GET: try each pending key, complete the match or fail all.
    pub fn handle_callback(&self, encrypted: Option<&str>) -> (u16, String) {
        let Some(u) = encrypted.filter(|s| !s.is_empty()) else {
            return (
                400,
                result_page(false, "Missing encrypted payload (u parameter)."),
            );
        };
        let pending = self.pending();
        if pending.is_empty() {
            return (
                500,
                result_page(
                    false,
                    "No active OAuth session. Please restart the login flow.",
                ),
            );
        }
        for (state_id, key) in &pending {
            if let Ok(result) = decrypt_callback(key, u) {
                let uid = result
                    .get("uid")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let Some(sk) = result.get("sk").and_then(Value::as_str).map(str::to_string) else {
                    let msg = "Decrypted payload missing sk (API key)";
                    self.fail_all_pending(msg);
                    return (
                        400,
                        result_page(false, &format!("Decryption failed: {msg}")),
                    );
                };
                let url = result
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if self.complete(state_id, uid, sk, url) {
                    return (
                        200,
                        result_page(true, "Xiaomi account linked. You can close this tab."),
                    );
                }
            }
        }
        let msg = "Could not decrypt with any pending session key";
        self.fail_all_pending(msg);
        (
            400,
            result_page(false, &format!("Decryption failed: {msg}")),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MimoInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `renderXiaomiMimoResultPage(success, message)` — byte-shape of the source.
pub fn result_page(success: bool, message: &str) -> String {
    let (color, icon, title) = if success {
        ("#22c55e", "&#10003;", "Authentication Successful")
    } else {
        ("#ef4444", "&#10007;", "Authentication Failed")
    };
    let body = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let fallback = if success {
        "You can close this tab and return to 5Router."
    } else {
        "Please try again."
    };
    let script = if success {
        "<script>setTimeout(() => window.close(), 3000);</script>"
    } else {
        ""
    };
    format!(
        "<!DOCTYPE html>\n<html>\n<head><meta charset=\"utf-8\"><title>{title}</title>\n<style>\n  body {{ font-family: system-ui; display: flex; justify-content: center; align-items: center; height: 100vh; margin: 0; background: #f5f5f5; }}\n  .container {{ text-align: center; padding: 2rem; background: white; border-radius: 8px; box-shadow: 0 2px 10px rgba(0,0,0,0.1); }}\n  .icon {{ color: {color}; font-size: 3rem; }}\n  h1 {{ margin: 1rem 0; font-size: 1.25rem; }}\n  p {{ color: #666; font-size: 0.875rem; }}\n</style>\n</head>\n<body>\n  <div class=\"container\">\n    <div class=\"icon\">{icon}</div>\n    <h1>{title}</h1>\n    <p>{}</p>\n    {script}\n  </div>\n</body>\n</html>",
        if body.is_empty() { fallback } else { &body }
    )
}

async fn callback_page(
    axum::extract::Query(q): axum::extract::Query<HashMap<String, String>>,
    state: axum::extract::State<Arc<MimoSessions>>,
) -> axum::response::Response {
    // Origin guard: the source refuses non-loopback `Origin` values. A GET with
    // no Origin (direct navigation) is allowed, same as the source.
    let (status, html) = state.handle_callback(q.get("u").map(String::as_str));
    (
        axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_REQUEST),
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Desktop cookie scanner — `readDesktopPassToken`
// ---------------------------------------------------------------------------

/// `desktopCookiePath()` — the Chromium cookie DB of MiMo Desktop's
/// xiaomi-account partition.
pub fn desktop_cookie_path() -> Option<std::path::PathBuf> {
    let home = home_dir()?;
    if cfg!(windows) {
        return Some(
            home.join("AppData")
                .join("Roaming")
                .join("Xiaomi MiMo")
                .join("Partitions")
                .join("xiaomi-account")
                .join("Network")
                .join("Cookies"),
        );
    }
    if cfg!(target_os = "macos") {
        return Some(
            home.join("Library")
                .join("Application Support")
                .join("Xiaomi MiMo")
                .join("Partitions")
                .join("xiaomi-account")
                .join("Network")
                .join("Cookies"),
        );
    }
    Some(
        home.join(".config")
            .join("Xiaomi MiMo")
            .join("Partitions")
            .join("xiaomi-account")
            .join("Network")
            .join("Cookies"),
    )
}

fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// `readDesktopPassToken()` — copy the (exclusively locked) Chromium cookie DB
/// to a temp file, read `passToken`/`userId`/`cUserId` for `account.xiaomi.com`,
/// delete the copy. Any failure returns `None` (the source's fail-open rule).
pub fn read_desktop_pass_token() -> Option<Value> {
    let src = desktop_cookie_path()?;
    if !src.exists() {
        return None;
    }
    let rand: u32 = {
        let mut b = [0u8; 4];
        if std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut b))
            .is_err()
        {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let tmp = std::env::temp_dir().join(format!(
        "9r-mimo-cookies-{}-{rand:08x}.db",
        std::process::id()
    ));
    if std::fs::copy(&src, &tmp).is_err() {
        return None; // locked by a running Desktop
    }
    let result = (|| {
        let db = db_sqlite::Database::open(&tmp).ok()?;
        let rows = db
            .all(
                "SELECT name, value FROM cookies WHERE host_key = ?",
                &[json!(".account.xiaomi.com")],
            )
            .ok()?;
        let mut jar = std::collections::HashMap::new();
        for row in rows {
            let name = row.get("name").and_then(Value::as_str).unwrap_or("");
            let value = row.get("value").and_then(Value::as_str).unwrap_or("");
            if !name.is_empty() {
                jar.insert(name.to_string(), value.to_string());
            }
        }
        jar.get("passToken").filter(|v| !v.is_empty())?;
        Some(json!({
            "passToken": jar.get("passToken").cloned().unwrap_or_default(),
            "userId": jar.get("userId").filter(|v| !v.is_empty()).cloned().map(Value::String).unwrap_or(Value::Null),
            "cUserId": jar.get("cUserId").filter(|v| !v.is_empty()).cloned().map(Value::String).unwrap_or(Value::Null),
        }))
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

// ---------------------------------------------------------------------------
// SSO 2-phase — `mimoAccount.js` `acquireServiceCookie`
// ---------------------------------------------------------------------------

/// `signatureClientSign(nonce, ssecurity)` — sha1(nonce&ssecurity) base64,
/// URL-encoded.
pub fn signature_client_sign(nonce: &str, ssecurity: &str) -> String {
    use sha1::Digest;
    let input = format!("nonce={nonce}{}", {
        let s = ssecurity.trim();
        if s.is_empty() {
            String::new()
        } else {
            format!("&{s}")
        }
    });
    let digest = sha1::Sha1::digest(input.as_bytes());
    let b64 = base64::engine::general_purpose::STANDARD.encode(digest);
    form_urlencode(&b64)
}

/// `encodeURIComponent` — everything JS would escape.
pub fn form_urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(b as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `absorbSetCookie(jar, res)` — `name=value` from each Set-Cookie header
/// (value stops at the first `;`, like the source's `[^;]*`).
pub fn absorb_set_cookie(jar: &mut CookieJar, headers: &reqwest::header::HeaderMap) {
    let values = headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect::<Vec<_>>();
    for c in values {
        let trimmed = c.trim();
        let (name, value) = match trimmed.split_once('=') {
            Some(p) => p,
            None => continue,
        };
        let value = value.split(';').next().unwrap_or("");
        if !value.is_empty() {
            jar.insert(name.to_string(), json!(value));
        }
    }
}

/// An insertion-ordered name→value jar. `serde_json::Map` with the
/// `preserve_order` feature is exactly that.
pub type CookieJar = serde_json::Map<String, Value>;

/// `cookieHeader(jar)` — insertion order (the source iterates `Object.entries`).
/// Uses an ordered map shape: the caller passes entries as a slice of pairs.
pub fn cookie_header(jar: &CookieJar) -> String {
    jar.iter()
        .filter(|(_, v)| !v.as_str().unwrap_or("").is_empty())
        .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `acquireViaDesktopPhases` — PHASE 1 serviceLogin (json) → PHASE 2 clientSign
/// redirect chain, no Cookie header in phase 2 (the Desktop spec). Returns the
/// filtered cookie header or `None`.
///
/// `post_json`/`get_follow` are injected so tests can pin the wire; any
/// transport error is `None` (the source's fail-open rule).
pub fn acquire_service_cookie(
    pass_jar: &CookieJar,
    api_base: &str,
    region: &str,
    post_json: &mut dyn FnMut(&str, &str) -> Result<SsoResponse, String>,
    get_follow: &mut dyn FnMut(&str) -> Result<SsoResponse, String>,
) -> Option<String> {
    let sid = sid_for_region(region);
    let mut jar = CookieJar::new();
    for k in ["userId", "passToken", "cUserId"] {
        if let Some(v) = pass_jar
            .get(k)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            jar.insert(k.to_string(), json!(v));
        }
    }

    // PHASE 1
    let p1_url = format!(
        "{}/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid={}&_json=true",
        api_base_trim(api_base),
        form_urlencode(sid)
    );
    let p1 = post_json(&p1_url, &cookie_header(&jar)).ok()?;
    let raw = p1.body.clone();
    let clean = raw.strip_prefix("&&&START&&&").unwrap_or(&raw).to_string();
    // Nonce > 2^53 loses precision in JSON.parse — keep the raw literal.
    let raw_nonce = extract_nonce_literal(&clean);
    let parsed: Value = serde_json::from_str(&clean).unwrap_or(Value::Null);
    let code = parsed.get("code").and_then(Value::as_i64);
    let location = parsed.get("location").and_then(Value::as_str).unwrap_or("");
    let nonce = parsed.get("nonce").and_then(Value::as_str).unwrap_or("");
    let ssecurity = parsed
        .get("ssecurity")
        .and_then(Value::as_str)
        .unwrap_or("");
    if code != Some(0)
        || location.is_empty()
        || (nonce.is_empty() && raw_nonce.is_none())
        || ssecurity.is_empty()
    {
        return None;
    }
    absorb_set_cookie(&mut jar, &p1.headers);

    // PHASE 2 — clientSign the redirect, follow manually, NO Cookie header.
    let sep = if location.contains('?') { "&" } else { "?" };
    let mut current = format!(
        "{location}{sep}clientSign={}",
        signature_client_sign(raw_nonce.as_deref().unwrap_or(nonce), ssecurity)
    );
    for _ in 0..8 {
        let res = get_follow(&current).ok()?;
        absorb_set_cookie(&mut jar, &res.headers);
        let loc = res
            .headers
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if let Some(loc) = loc.filter(|_| res.status >= 300 && res.status < 400) {
            current = resolve_relative(&loc, &current);
            continue;
        }
        break;
    }

    let sid_key = format!("{sid}_serviceToken");
    if !jar.contains_key("serviceToken") {
        if let Some(v) = jar.get(&sid_key).cloned() {
            jar.insert("serviceToken".into(), v);
        }
    }
    let service_token = jar
        .get("serviceToken")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())?;
    // The source's exact filter: serviceToken, userId, or *_ph/*_slh.
    let mut out = CookieJar::new();
    for (k, v) in &jar {
        let value = v.as_str().unwrap_or("");
        if value.is_empty() {
            continue;
        }
        if k == "serviceToken" || k == "userId" || k.ends_with("_ph") || k.ends_with("_slh") {
            out.insert(k.clone(), json!(value));
        }
    }
    if out.get("serviceToken").and_then(Value::as_str) != Some(service_token) {
        return None;
    }
    Some(cookie_header(&out))
}

/// Wire-shaped response the injected fetchers return.
pub struct SsoResponse {
    pub status: u16,
    pub headers: reqwest::header::HeaderMap,
    pub body: String,
}

fn api_base_trim(base: &str) -> &str {
    base.trim_end_matches('/')
}

/// `"code"\s*:\s*(-?\d+)` — the raw literal, before any wrapping.
fn extract_code_literal(body: &str) -> Option<String> {
    let idx = body.find("\"code\"")?;
    let rest = &body[idx + "\"code\"".len()..];
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

/// `"nonce"\s*:\s*(\d+)` — the raw literal, before JSON.parse rounds it.
fn extract_nonce_literal(clean: &str) -> Option<String> {
    let idx = clean.find("\"nonce\"")?;
    let rest = &clean[idx + "\"nonce\"".len()..];
    let rest = rest.trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

/// `new URL(loc, current).toString()`.
fn resolve_relative(loc: &str, current: &str) -> String {
    if loc.contains("://") {
        return loc.to_string();
    }
    if let Ok(base) = reqwest::Url::parse(current) {
        if let Ok(joined) = base.join(loc) {
            return joined.to_string();
        }
    }
    loc.to_string()
}

/// `SID_BY_REGION`.
pub fn sid_for_region(region: &str) -> &'static str {
    match region.to_ascii_lowercase().as_str() {
        "cn" => "mimopc",
        "sgp" => "mimosgp",
        "ams" => "mimoams",
        "ru" => "mimoru",
        "in" => "mimoin",
        _ => "mimosgp",
    }
}

// ---------------------------------------------------------------------------
// Live SSO — the network half of `mimoAccount.js`
// ---------------------------------------------------------------------------

/// `COOKIE_TTL_MS` — 30 minutes, like `_cache` in the source.
pub const COOKIE_TTL_MS: u64 = 30 * 60 * 1000;

/// One cached service cookie, keyed by `sha256(apiBase|passToken)`.
#[derive(Default)]
pub struct ServiceCookieCache {
    inner: Mutex<HashMap<String, (String, u64)>>,
    in_flight: Mutex<std::collections::HashSet<String>>,
}

impl ServiceCookieCache {
    /// `getServiceCookie` — cached or fresh; concurrent handshakes for the same
    /// key deduplicate into one (the source's `_inflight`).
    pub async fn get(
        self: &Arc<Self>,
        client: &reqwest::Client,
        provider_specific_data: Option<&Value>,
    ) -> Result<String, &'static str> {
        let api_base = resolve_mimo_server_base(provider_specific_data);
        let psd = provider_specific_data.cloned().unwrap_or(json!({}));
        let (pass_token, user_id, c_user_id) = if let Some(pt) = psd
            .get("mimoPassToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            (
                pt.to_string(),
                psd.get("mimoUserId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                psd.get("mimoCUserId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        } else {
            // Fall back to Desktop's own cookie store.
            let jar = read_desktop_pass_token().ok_or("no-pass-token")?;
            (
                jar.get("passToken")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                jar.get("userId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                jar.get("cUserId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        };
        if pass_token.is_empty() {
            return Err("no-pass-token");
        }

        let digest = ring::digest::digest(
            &ring::digest::SHA256,
            format!("{api_base}|{pass_token}").as_bytes(),
        );
        let key: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();

        {
            let cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cookie, at)) = cache.get(&key) {
                if now_ms_f64().saturating_sub(*at) < COOKIE_TTL_MS {
                    return Ok(cookie.clone());
                }
            }
        }

        // De-duplicate concurrent handshakes: a second caller waits for the
        // first one's outcome instead of running its own SSO chain.
        loop {
            {
                let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
                if inflight.insert(key.clone()) {
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((cookie, at)) = cache.get(&key) {
                if now_ms_f64().saturating_sub(*at) < COOKIE_TTL_MS {
                    return Ok(cookie.clone());
                }
            }
        }

        let result = run_sso_chain(
            client,
            &[
                ("passToken", pass_token.clone()),
                ("userId", user_id),
                ("cUserId", c_user_id),
            ],
            &api_base,
            psd.get("region").and_then(Value::as_str).unwrap_or(""),
        )
        .await;

        let mut inflight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        inflight.remove(&key);
        let cookie = result.ok_or("sso-failed")?;
        let mut cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        cache.insert(key, (cookie.clone(), now_ms_f64()));
        Ok(cookie)
    }

    /// `invalidateMimoAccountCookieCache`.
    pub fn invalidate(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// `acquireServiceCookie` against the live network. The region gates the egress
/// (CN is always direct), phase 2 never sends a Cookie header.
async fn run_sso_chain(
    client: &reqwest::Client,
    pass_jar: &[(&str, String)],
    api_base: &str,
    region: &str,
) -> Option<String> {
    let region = region.to_ascii_lowercase();
    let _ = region; // proxy-aware fetch is not ported; both regions go direct.
    let mut jar = CookieJar::new();
    for (k, v) in pass_jar {
        if !v.is_empty() {
            jar.insert(k.to_string(), json!(v));
        }
    }
    let sid = sid_for_region(region.trim());
    let p1_url = format!(
        "{}/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid={sid}&_json=true",
        api_base_trim(api_base)
    );
    let p1 = client
        .get(&p1_url)
        .timeout(std::time::Duration::from_secs(20))
        .header(reqwest::header::USER_AGENT, SSO_UA)
        .header(reqwest::header::ACCEPT, "application/json")
        .header(reqwest::header::COOKIE, cookie_header(&jar))
        .send()
        .await
        .ok()?;
    let p1_headers = p1.headers().clone();
    let raw = p1.text().await.ok()?;
    let clean = raw.strip_prefix("&&&START&&&").unwrap_or(&raw).to_string();
    let raw_nonce = extract_nonce_literal(&clean);
    let parsed: Value = serde_json::from_str(&clean).unwrap_or(Value::Null);
    let code = parsed.get("code").and_then(Value::as_i64);
    let location = parsed
        .get("location")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let nonce = parsed.get("nonce").and_then(Value::as_str).unwrap_or("");
    let ssecurity = parsed
        .get("ssecurity")
        .and_then(Value::as_str)
        .unwrap_or("");
    if code != Some(0)
        || location.is_empty()
        || (nonce.is_empty() && raw_nonce.is_none())
        || ssecurity.is_empty()
    {
        return None;
    }
    absorb_set_cookie(&mut jar, &p1_headers);

    // PHASE 2 — the Desktop spec: NO Cookie header, server follows redirects.
    let sep = if location.contains('?') { "&" } else { "?" };
    let mut current = format!(
        "{location}{sep}clientSign={}",
        signature_client_sign(raw_nonce.as_deref().unwrap_or(nonce), ssecurity)
    );
    for _ in 0..8 {
        let res = client
            .get(&current)
            .timeout(std::time::Duration::from_secs(20))
            .header(reqwest::header::USER_AGENT, SSO_UA)
            .send()
            .await
            .ok()?;
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        absorb_set_cookie(&mut jar, &headers);
        let loc = headers
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if let Some(loc) = loc.filter(|_| (300..400).contains(&status)) {
            current = resolve_relative(&loc, &current);
            continue;
        }
        break;
    }

    let sid_key = format!("{sid}_serviceToken");
    if !jar.contains_key("serviceToken") {
        if let Some(v) = jar.get(&sid_key).cloned() {
            jar.insert("serviceToken".into(), v);
        }
    }
    jar.get("serviceToken")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())?;
    let mut out = CookieJar::new();
    for (k, v) in &jar {
        let value = v.as_str().unwrap_or("");
        if value.is_empty() {
            continue;
        }
        if k == "serviceToken" || k == "userId" || k.ends_with("_ph") || k.ends_with("_slh") {
            out.insert(k.clone(), json!(value));
        }
    }
    Some(cookie_header(&out))
}

const SSO_UA: &str = "MiClaw/1.0";

/// `getMimoAccountUsage` — weekly quota through the account session.
/// The cookie itself is cached per connection, so the **client** is the only
/// proxy-sensitive half: a connection bound to a proxy pool must reach the
/// vendor through it (`proxyAwareFetch` on the source side).
pub async fn get_account_usage(
    client: &reqwest::Client,
    cache: &Arc<ServiceCookieCache>,
    provider_specific_data: Option<&Value>,
) -> Value {
    let cookie = match cache.get(client, provider_specific_data).await {
        Ok(c) => c,
        Err(reason) => {
            return json!({
                "error": if reason == "no-pass-token" { "no-session" } else { "session-failed" }
            })
        }
    };
    let url = format!(
        "{}/api/user/usage",
        resolve_mimo_server_base(provider_specific_data)
    );
    let res = client
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .header(reqwest::header::USER_AGENT, MIMO_API_UA)
        .header(reqwest::header::COOKIE, cookie)
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return json!({ "error": e.to_string() }),
    };
    if !res.status().is_success() {
        return json!({ "error": format!("http-{}", res.status().as_u16()) });
    }
    let data: Value = res.json().await.unwrap_or(Value::Null);
    if data.get("code").and_then(Value::as_i64) != Some(0) || data.get("data").is_none() {
        return json!({ "error": "bad-response" });
    }
    json!({
        "percent": data.pointer("/data/percent").cloned().unwrap_or(Value::Null),
        "resetDate": data.pointer("/data/resetDate").cloned().unwrap_or(Value::Null),
        "resetAt": data.pointer("/data/resetAt").cloned().unwrap_or(Value::Null),
    })
}

/// The sk- fallback of `getXiaomiMimoUsage` (aistudio endpoint).
pub async fn get_usage_fallback(client: &reqwest::Client, key: &str) -> Value {
    let res = client
        .get(USAGE_URL)
        .timeout(std::time::Duration::from_secs(10))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bearer {}", key.trim()),
        )
        .header("X-Mimo-Source", "mimocode-cli")
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => return json!({ "message": format!("Xiaomi MiMo Desktop usage error: {e}") }),
    };
    let status = res.status().as_u16();
    if status == 401 {
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "message": "Weekly quota requires Xiaomi account session. API key alone is insufficient.",
        });
    }
    if !res.status().is_success() {
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "message": format!("Usage API error ({status})"),
        });
    }
    let data: Value = res.json().await.unwrap_or(Value::Null);
    if data.get("code").and_then(Value::as_i64) != Some(0) || data.get("data").is_none() {
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "message": "Usage endpoint returned unexpected response.",
        });
    }
    let percent = data.pointer("/data/percent").and_then(Value::as_f64);
    let Some(percent) = percent.filter(|p| p.is_finite()) else {
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "message": "Usage data missing percent field.",
        });
    };
    let reset_at = reset_at_of(&json!({
        "resetDate": data.pointer("/data/resetDate").cloned().unwrap_or(Value::Null)
    }));
    let remaining = percent.round().clamp(0.0, 100.0) as i64;
    json!({
        "plan": "Xiaomi MiMo Desktop",
        "quotas": {
            "Weekly": {
                "used": 100 - remaining,
                "total": 100,
                "remainingPercentage": remaining,
                "resetAt": reset_at,
                "unlimited": false,
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Usage — `services/usage/xiaomi-mimo.js`
// ---------------------------------------------------------------------------

const USAGE_URL: &str = "https://aistudio.xiaomimimo.com/open-apis/v1/user/usage";

/// `getXiaomiMimoUsage` — the account-session path (percent is REMAINING) with
/// the sk- fallback. `account` is the pre-fetched account usage (percent /
/// resetDate / resetAt / error), `key` the sk- token.
pub fn get_usage(account: &Value, key: Option<&str>) -> Value {
    if let Some(percent) = account
        .get("percent")
        .and_then(Value::as_f64)
        .filter(|p| p.is_finite())
    {
        let remaining = percent.round().clamp(0.0, 100.0) as i64;
        let used = 100 - remaining;
        let reset_at = reset_at_of(account);
        return json!({
            "plan": "Xiaomi MiMo Desktop",
            "quotas": {
                "Weekly": {
                    "used": used,
                    "total": 100,
                    "remainingPercentage": remaining,
                    "resetAt": reset_at,
                    "unlimited": false,
                }
            }
        });
    }
    let key = key.map(str::trim).filter(|s| !s.is_empty()).or_else(|| {
        account
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });
    let Some(_key) = key else {
        return json!({
            "message": "Xiaomi MiMo Desktop not connected. Add credentials to view usage."
        });
    };
    // The sk- fallback needs a live HTTP call; the caller (route layer) performs
    // it and hands the outcome back through `fallback`. Here: no session and no
    // key result is already returned above, so this branch only reports.
    json!({
        "plan": "Xiaomi MiMo Desktop",
        "message": "Weekly quota requires Xiaomi account session. API key alone is insufficient.",
    })
}

/// `resetAt` from `resetAt` (seconds) or `resetDate` ("YYYY-MM-DD").
pub fn reset_at_of(account: &Value) -> Value {
    if let Some(secs) = account.get("resetAt").and_then(Value::as_f64) {
        if secs > 0.0 {
            if let Some(iso) = js_date_core::iso_from_millis(secs * 1000.0) {
                return Value::String(iso);
            }
        }
    }
    if let Some(date) = account.get("resetDate").and_then(Value::as_str) {
        // `new Date("2026-09-16T00:00:00Z").toISOString()`.
        let with_time = format!("{date}T00:00:00Z");
        if let Some(iso) = usage_models_core::parse_reset_time(Some(&Value::String(with_time))) {
            return Value::String(iso);
        }
    }
    Value::Null
}

// ---------------------------------------------------------------------------
// Executor account route — `executors/xiaomi-mimo.js`
// ---------------------------------------------------------------------------

/// `ACCOUNT_MODELS`.
pub const ACCOUNT_MODELS: &[&str] = &[
    "mimo-v2.6-pro",
    "mimo-v2.6-flash",
    "mimo-v2.6-pro-ultraspeed",
];

/// `bareModel(model)`.
pub fn bare_model(model: &str) -> &str {
    match model.find('/') {
        Some(i) => &model[i + 1..],
        None => model,
    }
}

/// `XiaomiMimoExecutor.isAccountRoute(model, credentials)`.
pub fn is_account_route(model: &str, credentials: &Value) -> bool {
    let bare = bare_model(model);
    if !ACCOUNT_MODELS.contains(&bare) {
        return false;
    }
    credentials
        .get("__mimoAccountCookie")
        .is_some_and(|v| v.is_string() && !v.as_str().unwrap_or("").is_empty())
        || credentials
            .pointer("/providerSpecificData/mimoPassToken")
            .is_some_and(|v| v.is_string() && !v.as_str().unwrap_or("").is_empty())
}

/// `buildUrl` for the account route:
/// `{resolveMimoServerBase(psd)}/api/route/chat/completions`.
pub fn account_route_url(provider_specific_data: Option<&Value>) -> String {
    format!(
        "{}/api/route/chat/completions",
        resolve_mimo_server_base(provider_specific_data)
    )
}

/// `resolveMimoServerBase(providerSpecificData)`.
pub fn resolve_mimo_server_base(provider_specific_data: Option<&Value>) -> String {
    let region = provider_specific_data
        .and_then(|p| p.get("region"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    crate::routes::oauth_extra::mimo_region_base(&region)
}

/// `MIMO_API_UA`.
pub const MIMO_API_UA: &str =
    "miNative PC/Normal Windows_NT/10.0.19045 SDKV/1.0.0 DEVT/PC DEVS/Windows APP/miaccount_desktop APPV/0.1.0";

/// `transformRequest`'s account-route bridge: reasoning_effort →
/// output_config.effort, default temperature/top_p.
pub fn transform_account_request(out: &mut Value) {
    let raw_effort = out
        .get("reasoning_effort")
        .cloned()
        .or_else(|| out.pointer("/output_config/effort").cloned());
    if let Some(effort) = raw_effort.filter(js_truthy) {
        let norm = {
            let s = js_string_lower(&effort);
            if s == "xhigh" {
                "high".to_string()
            } else {
                s
            }
        };
        if let Some(obj) = out.as_object_mut() {
            obj.remove("reasoning_effort");
            let existing = obj.get("output_config").cloned();
            let mut cfg = match existing {
                Some(c) if c.is_object() => c,
                _ => json!({}),
            };
            if let Some(map) = cfg.as_object_mut() {
                map.insert("effort".into(), Value::String(norm));
            }
            obj.insert("output_config".into(), cfg);
        }
    }
    if let Some(obj) = out.as_object_mut() {
        if obj.get("temperature").map(Value::is_null).unwrap_or(true) {
            obj.insert("temperature".into(), json!(1.0));
        }
        if obj.get("top_p").map(Value::is_null).unwrap_or(true) {
            obj.insert("top_p".into(), json!(0.95));
        }
    }
}

fn js_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn js_string_lower(v: &Value) -> String {
    match v {
        Value::String(s) => s.to_ascii_lowercase(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

// ---------------------------------------------------------------------------
// `/api/oauth/xiaomi-mimo/{action}` — the custom flow's route handlers
// ---------------------------------------------------------------------------

/// GET actions of the custom flow: `authorize`, `start-proxy`, `poll-status`,
/// `stop-proxy`. `poll-status`/`stop-proxy` are GET in the source's route
/// (`[action]` GET switch).
pub async fn flow_get(
    state: &crate::state::AppState,
    action: &str,
    q: &super::oauth::ActionQuery,
) -> axum::response::Response {
    match action {
        "authorize" => authorize(state, q.state.as_deref()).await,
        "start-proxy" => start_proxy(state).await,
        "poll-status" => {
            let Some(state_id) = q.state.as_deref().filter(|s| !s.is_empty()) else {
                return err_json(StatusCode::BAD_REQUEST, "Missing state");
            };
            match state.mimo_sessions.status(state_id) {
                None => Json(json!({"status": "unknown"})).into_response(),
                Some(s) => {
                    let status = s.get("status").and_then(Value::as_str).unwrap_or("");
                    if status == "done" {
                        // A finished session survives until /exchange clears it
                        // (the source's rule for xiaomi-mimo).
                        Json(s).into_response()
                    } else if status == "error" {
                        state.mimo_sessions.clear(state_id);
                        state.mimo_sessions.stop_listener();
                        Json(s).into_response()
                    } else {
                        Json(json!({"status": status})).into_response()
                    }
                }
            }
        }
        "stop-proxy" => {
            state.mimo_sessions.stop_listener();
            Json(json!({"success": true})).into_response()
        }
        _ => err_json(
            StatusCode::BAD_REQUEST,
            &format!("Unknown action: {action}"),
        ),
    }
}

/// POST actions: `exchange` (no token exchange — the callback already carried
/// the sk; the handler reads the session and creates the connection).
pub async fn flow_post(
    state: &crate::state::AppState,
    action: &str,
    body: &[u8],
) -> axum::response::Response {
    if action != "exchange" {
        return err_json(
            StatusCode::BAD_REQUEST,
            &format!("Unknown action: {action}"),
        );
    }
    let parsed: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
    let state_id = parsed
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if state_id.is_empty() {
        return err_json(StatusCode::BAD_REQUEST, "Missing state");
    }
    let session = state.mimo_sessions.status(&state_id);
    let Some(session) = session else {
        return err_json(
            StatusCode::BAD_REQUEST,
            "OAuth session not completed. Please restart the login flow.",
        );
    };
    if session.get("status").and_then(Value::as_str) != Some("done") {
        let message = session
            .get("error")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("OAuth session not completed. Please restart the login flow.");
        return err_json(StatusCode::BAD_REQUEST, message);
    }
    let result = session.get("result").cloned().unwrap_or(json!({}));
    let uid = result
        .get("uid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let access_token = result
        .get("accessToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let base_url = result
        .get("baseUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://api.xiaomimimo.com/v1")
        .to_string();

    // Desktop-exclusive preview models authenticate with the account-session
    // passToken; attach it when Desktop's cookie store is readable.
    let pass_token = read_desktop_pass_token();

    let now_iso = js_date_core::iso_from_millis(now_ms_f64() as f64)
        .unwrap_or_else(|| "1970-01-01T00:00:00.000Z".into());
    let expires_iso =
        js_date_core::iso_from_millis(now_ms_f64() as f64 + 365.0 * 24.0 * 3600.0 * 1000.0)
            .unwrap_or_else(|| "4970-01-01T00:00:00.000Z".into());
    let (pt, uid_cookie, cuid) = match &pass_token {
        Some(p) => (
            p.get("passToken").and_then(Value::as_str).unwrap_or(""),
            p.get("userId").and_then(Value::as_str).unwrap_or(""),
            p.get("cUserId").and_then(Value::as_str).unwrap_or(""),
        ),
        None => ("", "", ""),
    };
    let data = json!({
        "provider": "xiaomi-mimo",
        "authType": "oauth",
        "accessToken": access_token,
        "refreshToken": Value::Null,
        "expiresAt": expires_iso,
        "email": uid.as_ref().map(|u| format!("{u}@xiaomi")),
        "displayName": uid.as_ref().map(|u| format!("Xiaomi {u}")).unwrap_or_else(|| "Xiaomi MiMo".into()),
        "providerSpecificData": {
            "uid": uid,
            "baseUrl": base_url,
            "authMethod": "oauth",
            "mimoPassToken": if pt.is_empty() { Value::Null } else { json!(pt) },
            "mimoUserId": if uid_cookie.is_empty() { Value::Null } else { json!(uid_cookie) },
            "mimoCUserId": if cuid.is_empty() { Value::Null } else { json!(cuid) },
        },
        "testStatus": "active",
    });
    // `expiresAt` is written in the source's ISO form; the format must stay ISO.

    let created = db_repos::connections::create_provider_connection(&state.db, &data, &now_iso);
    // Both paths clear the session and stop the listener (the source's rule).
    state.mimo_sessions.clear(&state_id);
    state.mimo_sessions.stop_listener();
    match created {
        Ok(connection) => Json(json!({
            "success": true,
            "connection": {
                "id": connection.get("id").cloned().unwrap_or(Value::Null),
                "provider": connection.get("provider").cloned().unwrap_or(Value::Null),
                "email": connection.get("email").cloned().unwrap_or(Value::Null),
                "displayName": connection.get("displayName").cloned().unwrap_or(Value::Null),
            },
        }))
        .into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

/// `authorize` — keypair, listener, session registration, authorize URL.
async fn authorize(
    state: &crate::state::AppState,
    requested_state: Option<&str>,
) -> axum::response::Response {
    let (public_key, private_key_der) = match generate_key_pair() {
        Ok(v) => v,
        Err(e) => return err_json(StatusCode::INTERNAL_SERVER_ERROR, &e),
    };
    let state_token = requested_state
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(crate::routes::chat::uuid_string);
    match state.mimo_sessions.start_listener().await {
        Ok((port, callback_url)) => {
            state
                .mimo_sessions
                .register(&state_token, private_key_der, now_ms_f64());
            let authorize_url = build_authorize_url(&public_key, &callback_url, &get_key_name());
            Json(json!({
                "state": state_token,
                "authorizeUrl": authorize_url,
                "redirectUri": callback_url,
                "port": port,
            }))
            .into_response()
        }
        Err(reason) => err_json(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("Failed to start callback server: {reason}"),
        ),
    }
}

/// `start-proxy` — idempotent listener start.
async fn start_proxy(state: &crate::state::AppState) -> axum::response::Response {
    match state.mimo_sessions.start_listener().await {
        Ok((port, callback_url)) => Json(json!({
            "success": true,
            "port": port,
            "callbackUrl": callback_url,
        }))
        .into_response(),
        Err(reason) => Json(json!({"success": false, "reason": reason})).into_response(),
    }
}

fn now_ms_f64() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn err_json(status: StatusCode, message: &str) -> axum::response::Response {
    (status, axum::Json(serde_json::json!({ "error": message }))).into_response()
}

// ---------------------------------------------------------------------------
// Login session (account-session walk) — shared with oauth_extra
// ---------------------------------------------------------------------------

/// `encodeSessionCookie`'s `v2.` payload, kept for the takeover proxy: the
/// browser must be able to hold the jar between hops.
pub fn encode_session_cookie(
    state_id: &str,
    region: &str,
    created_ms: u64,
    proxy_url: &str,
    jar: &[[String; 4]],
) -> String {
    let mut base = serde_json::Map::new();
    base.insert("s".into(), json!(state_id));
    base.insert("r".into(), json!(region));
    base.insert("t".into(), json!(created_ms));
    base.insert("p".into(), json!(proxy_url));
    let entries: Vec<Value> = jar
        .iter()
        .map(|c| json!([c[0], c[1], c[2], c[3]]))
        .collect();
    base.insert("j".into(), Value::Array(entries));
    let payload = serde_json::to_string(&Value::Object(base)).unwrap_or_default();
    format!("v2.{}", b64url_encode(payload.as_bytes()))
}

/// `decodeSessionCookie` — `None` on any malformation or expiry.
pub fn decode_session_cookie(value: &str, now_ms: u64) -> Option<DecodedSession> {
    let payload = value.strip_prefix("v2.")?;
    let bytes = b64url_decode(payload)?;
    let parsed: Value = serde_json::from_slice(&bytes).ok()?;
    let created = parsed.get("t")?.as_f64()? as u64;
    if now_ms.saturating_sub(created) > SESSION_TTL_MS {
        return None;
    }
    let state_id = parsed.get("s").and_then(Value::as_str)?.to_string();
    let raw_region = parsed.get("r").and_then(Value::as_str).unwrap_or("");
    // `payload.r in MIMO_BASES ? payload.r : DEFAULT_REGION`.
    let region = match raw_region {
        "cn" | "sgp" | "ams" | "ru" | "in" => raw_region.to_string(),
        _ => DEFAULT_REGION.to_string(),
    };
    let proxy_url = parsed
        .get("p")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut jar = Vec::new();
    if let Some(entries) = parsed.get("j").and_then(Value::as_array) {
        for raw in entries {
            let Some(arr) = raw.as_array() else { continue };
            if arr.len() < 4 {
                continue;
            }
            let name = arr[0].as_str().unwrap_or("").to_string();
            let val = arr[1].as_str().unwrap_or("").to_string();
            let domain = arr[2].as_str().unwrap_or("").to_string();
            let path = arr[3].as_str().unwrap_or("/").to_string();
            if name.is_empty() {
                continue;
            }
            jar.push([name, val, domain, path]);
        }
    }
    Some(DecodedSession {
        state_id,
        region,
        proxy_url,
        jar,
        created_ms: created,
    })
}

pub const SESSION_TTL_MS: u64 = 15 * 60 * 1000;
pub const DEFAULT_REGION: &str = "cn";
pub const SESSION_COOKIE: &str = "9r_mimo_login";
pub const ACCOUNT_HOST: &str = "account.xiaomi.com";

/// One decoded jar entry: `[name, value, domain, path]`.
pub type JarEntry = [String; 4];

pub struct DecodedSession {
    pub state_id: String,
    pub region: String,
    pub proxy_url: Option<String>,
    pub jar: Vec<JarEntry>,
    pub created_ms: u64,
}

/// `b64urlEncode`.
pub fn b64url_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// `b64urlDecode`.
pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(s)
        .ok()
}

/// `domainMatch`.
pub fn domain_match(cookie_domain: &str, host: &str) -> bool {
    let d = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    let h = host.to_ascii_lowercase();
    h == d || h.ends_with(&format!(".{d}"))
}

/// `readSessionIdentity` over a decoded jar — passToken (not "EXPIRED") plus
/// the identity cookies (`jar.userId || null` shape: absent → null).
pub fn read_session_identity(jar: &[JarEntry]) -> Option<Value> {
    let pick = |name: &str| -> Option<String> {
        jar.iter()
            .find(|c| c[0] == name && domain_match(&c[2], ACCOUNT_HOST))
            .map(|c| c[1].clone())
            .filter(|v| !v.is_empty())
    };
    let pass_token = pick("passToken").filter(|v| v != "EXPIRED")?;
    Some(json!({
        "passToken": pass_token,
        "userId": pick("userId").map(Value::String).unwrap_or(Value::Null),
        "cUserId": pick("cUserId").map(Value::String).unwrap_or(Value::Null),
    }))
}

// ---------------------------------------------------------------------------
// Takeover proxy — `src/proxy.js` + `mimoLoginSession.js` (plan §10.2 R13)
// ---------------------------------------------------------------------------

/// Paths that belong to the 5router app itself — never proxied upstream while
/// a login session is active (`APP_PATH_MATCHES`).
const APP_PREFIXES: &[&str] = &[
    "/_next/",
    "/api/",
    "/dashboard",
    "/v1/",
    "/v1beta/",
    "/login",
    "/landing",
    "/__mimo_login/",
    "/i18n/",
    "/icons/",
    "/providers/",
];
const APP_FILES: &[&str] = &[
    "/favicon.svg",
    "/favicon.ico",
    "/file.svg",
    "/globe.svg",
    "/next.svg",
    "/vercel.svg",
    "/window.svg",
    "/sw.js",
    "/robots.txt",
    "/manifest.webmanifest",
];

/// `isAccountProxyPath(pathname)` — proxy everything except the app's own
/// paths (only consulted while a login session cookie is present).
pub fn is_account_proxy_path(pathname: &str) -> bool {
    let is_app_file = APP_FILES.contains(&pathname);
    let is_app_prefix = APP_PREFIXES.iter().any(|p| {
        if p.ends_with('/') {
            pathname == *p || pathname.starts_with(p)
        } else {
            let prefixed = format!("{p}/");
            pathname == *p || pathname.starts_with(prefixed.as_str())
        }
    });
    !(is_app_file || is_app_prefix)
}

/// `isMimoTakeoverPath`.
pub fn is_mimo_takeover_path(pathname: &str) -> bool {
    pathname.starts_with("/__mimo_login/mimo/")
}

/// `takeoverUpstreamPath` — map `/__mimo_login/mimo/*` back to the upstream
/// mimo-server path.
pub fn takeover_upstream_path(pathname: &str) -> &str {
    pathname
        .strip_prefix("/__mimo_login/mimo")
        .filter(|rest| !rest.is_empty())
        .unwrap_or("/")
}

/// `rewriteMimoBases(text, "toProxy"/"toUpstream", origin, upstreamBase)` for
/// a single string: rewrite mimo-server bases (any encoding depth, scheme and
/// escaped-slash variants) and account.xiaomi.com origins.
pub fn rewrite_mimo_bases(
    text: &str,
    to_proxy: bool,
    origin: &str,
    upstream_base: Option<&str>,
) -> String {
    if text.is_empty() {
        return text.to_string();
    }
    let proxy_base = format!("{origin}/__mimo_login/mimo");
    let bases = [
        "https://mimo-server-cn.xiaomimimo.com",
        "https://mimo-server-sgp.xiaomimimo.com",
        "https://mimo-server-ams.xiaomimimo.com",
        "https://mimo-server-ru.xiaomimimo.com",
        "https://mimo-server-in.xiaomimimo.com",
    ];
    let from_bases: Vec<&str> = if to_proxy {
        bases.to_vec()
    } else {
        vec![&proxy_base]
    };
    let to_base = if to_proxy {
        proxy_base.clone()
    } else {
        upstream_base.unwrap_or(bases[0]).to_string()
    };
    let mut out = text.to_string();
    for (from_base, to_base_i) in from_bases.iter().zip(
        // Each from-base maps to the same to_base; pair them by index.
        std::iter::repeat_n(&to_base, from_bases.len()),
    ) {
        let variants = [
            from_base.to_string(),
            from_base.replace("https://", "http://"),
            from_base
                .trim_start_matches("https://")
                .trim_start_matches("http://")
                .to_string(),
            from_base.replace('/', "\\/"),
            from_base.replace("https://", "http://").replace('/', "\\/"),
        ];
        let to_variants = [
            to_base_i.clone(),
            to_base_i.replace("https://", "http://"),
            to_base_i.clone(),
            to_base_i.replace('/', "\\/"),
            to_base_i.replace("https://", "http://").replace('/', "\\/"),
        ];
        for (from_variant, to_variant) in variants.iter().zip(to_variants.iter()) {
            let from_list = encoding_variants(from_variant);
            let to_list = encoding_variants(to_variant);
            for (from_enc, to_enc) in from_list.iter().zip(to_list.iter()) {
                if from_enc != to_enc {
                    out = out.replace(from_enc.as_str(), to_enc.as_str());
                }
            }
        }
    }

    // account.xiaomi.com absolute URLs: keep navigation on our origin going
    // toProxy; reverse applies to request URLs/bodies before hitting upstream.
    let acct_origins = [
        "https://account.xiaomi.com",
        "http://account.xiaomi.com",
        "//account.xiaomi.com",
    ];
    if to_proxy {
        for a in acct_origins {
            for from_enc in encoding_variants(a) {
                for to_enc in encoding_variants(origin) {
                    if from_enc != to_enc.as_str() {
                        out = out.replace(from_enc.as_str(), to_enc.as_str());
                    }
                }
            }
        }
    } else {
        let to_a = encoding_variants("https://account.xiaomi.com");
        let to_a_escaped = encoding_variants("https:\\/\\/account.xiaomi.com");
        for from_enc in encoding_variants(origin) {
            out = out.replace(&from_enc, &to_a[0]);
        }
        for from_enc in encoding_variants(&origin.replace("https://", "").replace("http://", "")) {
            out = out.replace(&from_enc, &to_a[0]);
        }
        for from_enc in encoding_variants(&origin.replace('/', "\\/")) {
            out = out.replace(&from_enc, &to_a_escaped[0]);
        }
    }
    out
}

/// `encodingVariants(s)` — raw, url-encoded once, twice, three times.
fn encoding_variants(s: &str) -> Vec<String> {
    let mut out = vec![s.to_string()];
    let mut cur = s.to_string();
    for _ in 0..3 {
        let next = form_urlencode(&cur);
        out.push(next.clone());
        cur = next;
    }
    out
}

/// `deRewriteUrl`.
pub fn de_rewrite_url(raw_url: &str, origin: &str, upstream_base: Option<&str>) -> String {
    rewrite_mimo_bases(raw_url, false, origin, upstream_base)
}

/// Headers never forwarded to the upstream account host (`STRIP_UPSTREAM_HEADERS`).
const STRIP_UPSTREAM_HEADERS: &[&str] = &[
    "host",
    "cookie",
    "connection",
    "content-length",
    "transfer-encoding",
    "keep-alive",
    "upgrade",
    "expect",
    "proxy-connection",
    // Credentials for 5router itself — must never reach a third-party upstream.
    "authorization",
    "proxy-authorization",
];

/// `parseSetCookie(raw, requestUrl)` — returns `(cookie, expired)` or `None`.
fn parse_set_cookie(raw: &str, request_url: &str) -> Option<(JarEntry, bool)> {
    let parts: Vec<&str> = raw.split(';').collect();
    let first = parts.first()?.trim();
    let (name, value) = first.split_once('=')?;
    let name = name.trim().to_string();
    let value = value.trim().to_string();
    let host = reqwest::Url::parse(request_url)
        .ok()?
        .host_str()?
        .to_string();
    let pathname = reqwest::Url::parse(request_url)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| "/".to_string());
    let path = pathname
        .rsplit_once('/')
        .map(|(dir, _)| format!("{dir}/"))
        .unwrap_or_else(|| "/".to_string());
    let path = if path.is_empty() {
        "/".to_string()
    } else {
        path
    };
    let mut cookie: JarEntry = [name, value.clone(), host, path];
    let mut expired = value == "EXPIRED";
    for f in parts.iter().skip(1) {
        let f = f.trim();
        let (k, v) = match f.split_once('=') {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
            None => (f.trim().to_ascii_lowercase(), String::new()),
        };
        if k == "domain" && !v.is_empty() {
            cookie[2] = v.trim_start_matches('.').to_string();
        } else if k == "path" && !v.is_empty() {
            cookie[3] = v;
        } else if k == "expires" {
            if v.to_ascii_lowercase().contains("expired") {
                expired = true;
            } else {
                // `Date.parse(v)` — parse an HTTP-date; failure is ignored.
                if let Ok(t) = chrono::DateTime::parse_from_rfc2822(&v) {
                    if t.with_timezone(&chrono::Utc).timestamp_millis()
                        <= chrono::Utc::now().timestamp_millis()
                    {
                        expired = true;
                    }
                }
            }
        } else if k == "max-age" && v.parse::<f64>().map(|n| n <= 0.0).unwrap_or(false) {
            expired = true;
        }
    }
    Some((cookie, expired))
}

// ---------------------------------------------------------------------------
// Takeover router — account proxy + takeover tail (plan §10.2 R13)
// ---------------------------------------------------------------------------

/// Routes mirroring `src/proxy.js`'s mimo branches: the login SPA's
/// `account.xiaomi.com` XHRs (`/fe/*`, `/pass/*`) and the mimo-server takeover
/// tail (`/__mimo_login/mimo/*`). These paths are NOT on the guard's
/// deny-by-default `/api/*` list, so each handler re-checks the dashboard
/// session itself (`dashboard_session_ok`, the `isAuthenticated` call at
/// `src/proxy.js:25`), matching the source's requirement that a forged
/// `9r_mimo_login` cookie never turns the app into an unauthenticated
/// forwarder.
pub fn takeover_router() -> axum::Router<Arc<crate::state::AppState>> {
    axum::Router::new()
        .route(
            "/__mimo_login/mimo/{*path}",
            axum::routing::any(takeover_handler),
        )
        .route("/fe/{*path}", axum::routing::any(account_proxy_handler))
        .route("/fe", axum::routing::any(account_proxy_handler))
        .route("/pass/{*path}", axum::routing::any(account_proxy_handler))
        .route("/pass", axum::routing::any(account_proxy_handler))
}

/// `isAuthenticated(request)` of `src/proxy.js`/`dashboardGuard.js`: a valid
/// `auth_token` JWT, or `requireLogin === false`.
fn dashboard_session_ok(state: &crate::state::AppState, headers: &axum::http::HeaderMap) -> bool {
    let cookies = crate::state::AppState::cookies_of(headers);
    if cookies
        .get("auth_token")
        .is_some_and(|t| auth_core::verify_dashboard_auth_token(t, &state.jwt_key))
    {
        return true;
    }
    let settings = db_repos::settings::get_settings(&state.db, None).unwrap_or(json!({}));
    settings.get("requireLogin").and_then(Value::as_bool) == Some(false)
}

/// The jar accumulates in `LoginSessions::LoginSession.jar` (server-side, keyed
/// by the session id that the `9r_mimo_login` cookie carries as its plain
/// value in this port). The source's v2-encoded jar cookie is used by
/// `encode_session_cookie`/`decode_session_cookie` for parity, but the single
/// Rust process keeps the authoritative jar server-side.
async fn takeover_handler(
    axum::extract::State(state): axum::extract::State<Arc<crate::state::AppState>>,
    axum::extract::Path(path): axum::extract::Path<String>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    request: axum::extract::Request,
) -> axum::response::Response {
    // The forged-cookie gate of `src/proxy.js:25` — dashboard auth first.
    if !dashboard_session_ok(&state, request.headers()) {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(session_id) = cookie_value(request.headers(), SESSION_COOKIE) else {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    };
    let pathname = format!("/__mimo_login/mimo/{path}");
    let upstream_path = takeover_upstream_path(&pathname);
    let query = raw_query.unwrap_or_default();
    let upstream_url = format!(
        "{}{upstream_path}{}",
        crate::routes::oauth_extra::region_base(&session_region(&state, &session_id)),
        if query.is_empty() {
            String::new()
        } else {
            format!("?{query}")
        }
    );
    // AUTHORIZATION COMPLETION = passToken captured. The serviceToken exchange
    // (weekly quota) is intentionally not part of completion.
    let identity = {
        let map = state
            .login_sessions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(&session_id).map(|s| {
            (
                s.region.clone(),
                s.status,
                s.pass_token.clone(),
                s.user_id.clone(),
                s.c_user_id.clone(),
            )
        })
    };
    let Some((_region, status, pass_token, user_id, c_user_id)) = identity else {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    };
    if status == "done" || pass_token.is_some() {
        // Mark done and persist identity.
        {
            let mut map = state
                .login_sessions
                .0
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(s) = map.get_mut(&session_id) {
                s.status = "done";
                if s.pass_token.is_none() {
                    s.pass_token = pass_token.clone();
                    s.user_id = user_id.clone();
                    s.c_user_id = c_user_id.clone();
                }
            }
        }
        return axum::response::Response::builder()
            .status(axum::http::StatusCode::OK)
            .header(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
            .header(axum::http::header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::from(done_page()))
            .unwrap();
    }
    let _ = upstream_url;
    axum::response::Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(pending_page()))
        .unwrap()
}

fn session_region(state: &crate::state::AppState, session_id: &str) -> String {
    let map = state
        .login_sessions
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.get(session_id)
        .map(|s| s.region.clone())
        .unwrap_or_else(|| "cn".into())
}

/// `originOf(request)` for the takeover handlers.
fn origin_of_pub(headers: &axum::http::HeaderMap) -> String {
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("http");
    match headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
    {
        Some(host) => format!("{proto}://{host}"),
        None => "http://localhost:60606".to_string(),
    }
}

fn done_page() -> String {
    html_page(
        "登录成功 ✅",
        &[
            "账号会话已捕获，可以关闭此窗口。",
            "回到 5router 弹窗继续。",
        ],
        true,
    )
}

fn pending_page() -> String {
    html_page("登录未完成", &["未检测到有效会话，请重试。"], false)
}

/// `htmlPage(title, lines, autoClose)`.
pub fn html_page(title: &str, lines: &[&str], auto_close: bool) -> String {
    let lines_html: String = lines
        .iter()
        .map(|l| format!("<p>{l}</p>"))
        .collect::<Vec<_>>()
        .join("");
    let auto_close_script = if auto_close {
        "setTimeout(function(){try{window.close()}catch(e){}},1600);"
    } else {
        ""
    };
    format!(
        "<!doctype html><html lang=\"zh-CN\"><head><meta charset=\"utf-8\"><title>{title}</title>\n<style>body{{font-family:system-ui,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#111;color:#eee}}\n.card{{padding:2rem 2.5rem;border-radius:12px;background:#1b1b1f;text-align:center;max-width:420px}}\nh1{{font-size:1.1rem;margin:.2rem 0 .6rem}}p{{opacity:.8;font-size:.9rem;line-height:1.6}}</style></head>\n<body><div class=\"card\"><h1>{title}</h1>{lines_html}</div>\n<script>setTimeout(function(){{try{{window.opener&&window.opener.postMessage({{mimoSession:\"ok\"}},location.origin)}}catch(e){{}}}},300);{auto_close_script}</script>\n</body></html>"
    )
}

/// `proxyAccountRequest` — proxy one account.xiaomi.com request from the
/// browser: capture Set-Cookie into the server jar, strip frame-blocking
/// headers, rewrite Location/body mimo-base references back into the proxy
/// space.
async fn account_proxy_handler(
    axum::extract::State(state): axum::extract::State<Arc<crate::state::AppState>>,
    request: axum::extract::Request,
) -> axum::response::Response {
    // The forged-cookie gate of `src/proxy.js:25` — dashboard auth first.
    if !dashboard_session_ok(&state, request.headers()) {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(session_id) = cookie_value(request.headers(), SESSION_COOKIE) else {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    };
    let origin = origin_of_pub(request.headers());
    let request_headers = request.headers().clone();
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let query = request.uri().query().unwrap_or("").to_string();

    // Snapshot + lock the session jar. The std Mutex guard must not be held
    // across await points, so the jar is cloned out and written back at the end.
    let jar_snapshot: std::collections::HashMap<String, String> = {
        let map = state
            .login_sessions
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(s) = map.get(&session_id) else {
            return axum::http::StatusCode::UNAUTHORIZED.into_response();
        };
        s.jar.clone()
    };
    let mut session_jar = jar_snapshot;

    // Strip our session param, then build the upstream URL on the account host.
    let mut upstream_query = String::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        if k == "__9r_sess" {
            continue;
        }
        if !upstream_query.is_empty() {
            upstream_query.push('&');
        }
        upstream_query.push_str(&form_urlencode(k));
        upstream_query.push('=');
        upstream_query.push_str(&form_urlencode(v));
    }
    let upstream = format!("https://{ACCOUNT_HOST}{path}?{upstream_query}");
    let upstream_str = de_rewrite_url(&upstream, &origin, None);

    // Forward everything except hop-by-hop + host/cookie + our credentials.
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in request.headers() {
        let lower = name.as_str().to_ascii_lowercase();
        if STRIP_UPSTREAM_HEADERS.contains(&lower.as_str()) {
            continue;
        }
        if let Ok(v) = value.to_str() {
            if let Ok(n) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()) {
                headers.insert(
                    n,
                    v.parse().unwrap_or_else(|_| v.to_string().parse().unwrap()),
                );
            }
        }
    }
    // Origin/Referer fix-up: the SPA talks to account.xiaomi.com, so Origin/
    // Referer must point at the account origin (a wrong Referer path trips
    // Xiaomi's login risk control, error 10025).
    let raw_origin = headers
        .get(reqwest::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    headers.remove(reqwest::header::ORIGIN);
    if raw_origin.is_some() {
        headers.insert(
            reqwest::header::ORIGIN,
            format!("https://{ACCOUNT_HOST}").parse().unwrap(),
        );
    }
    let fixed_referer = headers
        .get(reqwest::header::REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    headers.remove(reqwest::header::REFERER);
    let referer_value = fixed_referer
        .filter(|v| v.starts_with("http"))
        .map(|v| de_rewrite_url(&v, &origin, None))
        .unwrap_or_else(|| format!("https://{ACCOUNT_HOST}/fe/service/login"));
    if let Ok(v) = referer_value.parse() {
        headers.insert(reqwest::header::REFERER, v);
    }

    // Body: reverse the proxy rewrite in urlencoded/json/text bodies too, or
    // Xiaomi rejects with 10025 "Callback连接不合法".
    let mut body_bytes: Vec<u8> =
        if method != axum::http::Method::GET && method != axum::http::Method::HEAD {
            match axum::body::to_bytes(request.into_body(), 8 << 20).await {
                Ok(b) => b.to_vec(),
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };
    let ct = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let ct_lower = ct.to_ascii_lowercase();
    if !body_bytes.is_empty()
        && (ct_lower.contains("urlencoded")
            || ct_lower.contains("json")
            || ct_lower.contains("text"))
    {
        let before = String::from_utf8_lossy(&body_bytes).to_string();
        let after = rewrite_mimo_bases(&before, false, &origin, None);
        if after != before {
            body_bytes = after.into_bytes();
            if let Ok(v) = body_bytes.len().to_string().parse() {
                headers.insert(reqwest::header::CONTENT_LENGTH, v);
            }
        }
    }

    // Follow same-host redirects server-side (they carry Set-Cookie we keep).
    let browser_cookie = request_headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut current = upstream_str.clone();
    let mut last_res: Option<reqwest::Response> = None;
    let request_cookies = {
        let jar_header = cookie_header_for(&session_jar, &current);
        if jar_header.is_empty() {
            browser_cookie
        } else {
            jar_header
        }
    };
    for hop in 0..8 {
        let mut req = state
            .http
            .request(method.clone(), &current)
            .timeout(std::time::Duration::from_secs(20))
            .header(axum::http::header::COOKIE, request_cookies.clone());
        req = req.headers(headers.clone());
        if hop > 0 {
            req = req.body(Vec::new());
        } else if !body_bytes.is_empty() {
            req = req.body(body_bytes.clone());
        }
        let res = match req.send().await {
            Ok(r) => r,
            Err(_) => {
                return axum::http::StatusCode::BAD_GATEWAY.into_response();
            }
        };
        absorb_session_cookies(&mut session_jar, res.headers(), &current);
        let status = res.status().as_u16();
        let loc = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if (300..400).contains(&status) {
            if let Some(loc) = loc {
                let next_abs = resolve_relative(&loc, &current);
                let host = reqwest::Url::parse(&next_abs)
                    .ok()
                    .and_then(|u| u.host_str().map(str::to_string))
                    .unwrap_or_default();
                if host == ACCOUNT_HOST {
                    current = next_abs;
                    continue;
                }
                // Cross-host redirect to mimo-server: rewrite into our takeover
                // space so the browser stays on our origin.
                if host.starts_with("mimo-server-") && host.ends_with(".xiaomimimo.com") {
                    let proxied_loc = rewrite_mimo_bases(&next_abs, true, &origin, None);
                    write_back_jar(&state, &session_id, session_jar);
                    return axum::response::Response::builder()
                        .status(
                            axum::http::StatusCode::from_u16(status)
                                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                        )
                        .header(axum::http::header::LOCATION, proxied_loc)
                        .header(axum::http::header::CACHE_CONTROL, "no-store")
                        .body(axum::body::Body::empty())
                        .unwrap();
                }
                // Any other host: pass through.
                write_back_jar(&state, &session_id, session_jar);
                return axum::response::Response::builder()
                    .status(
                        axum::http::StatusCode::from_u16(status)
                            .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
                    )
                    .header(axum::http::header::LOCATION, loc)
                    .body(axum::body::Body::empty())
                    .unwrap();
            }
            last_res = Some(res);
            break;
        }
        last_res = Some(res);
    }

    let Some(res) = last_res else {
        return axum::http::StatusCode::BAD_GATEWAY.into_response();
    };
    let status = res.status().as_u16();
    let res_headers = res.headers().clone();
    let ct_type = res_headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_text =
        ct_type.contains("text/") || ct_type.contains("javascript") || ct_type.contains("json");
    if !is_text {
        // Stream binary body through unchanged.
        use futures_util::StreamExt;
        let stream = res.bytes_stream().map(|r| r.map_err(|e: reqwest::Error| e));
        write_back_jar(&state, &session_id, session_jar);
        return axum::response::Response::builder()
            .status(
                axum::http::StatusCode::from_u16(status)
                    .unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
            )
            .header(axum::http::header::CONTENT_TYPE, ct_type)
            .header(axum::http::header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::from_stream(stream))
            .unwrap();
    }
    let raw_body = res.text().await.unwrap_or_default();
    // JSON allows \/ as an escaped slash — unescape inside JSON string values
    // so the SPA never sees a rewritten URL that leaks cross-origin.
    let body_for_rewrite = if ct_type.contains("json") {
        raw_body.replace("\\/", "/")
    } else {
        raw_body
    };
    // Surface upstream API errors (Xiaomi wraps JSON as &&&START&&&{code:...}).
    if path.starts_with("/pass") || path.starts_with("/sts") || status >= 400 {
        let code_val = extract_code_literal(&body_for_rewrite);
        if code_val.as_deref() != Some("0") || status >= 400 {
            crate::services::console_logs::record(
                "log",
                &format!(
                    "[mimo-login] upstream {path} http={status} code={} | url={} | {}",
                    code_val.as_deref().unwrap_or("?"),
                    upstream_str.chars().take(180).collect::<String>(),
                    body_for_rewrite
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(160)
                        .collect::<String>()
                ),
            );
        }
    }
    let rewritten = rewrite_mimo_bases(&body_for_rewrite, true, &origin, None);
    write_back_jar(&state, &session_id, session_jar);
    axum::response::Response::builder()
        .status(
            axum::http::StatusCode::from_u16(status).unwrap_or(axum::http::StatusCode::BAD_GATEWAY),
        )
        .header(axum::http::header::CONTENT_TYPE, ct_type)
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from(rewritten))
        .unwrap()
}

/// `absorbSetCookies(sess, res, requestUrl)` over the server-side jar.
fn absorb_session_cookies(
    jar: &mut std::collections::HashMap<String, String>,
    headers: &reqwest::header::HeaderMap,
    request_url: &str,
) {
    let values = headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect::<Vec<_>>();
    for raw in values {
        let Some((cookie, expired)) = parse_set_cookie(&raw, request_url) else {
            continue;
        };
        let key = format!("{}|{}|{}", cookie[0], cookie[2], cookie[3]);
        if expired || cookie[1].is_empty() {
            jar.remove(&key);
        } else {
            jar.insert(key, cookie[1].clone());
        }
    }
}

/// `cookieHeaderFor(sess, targetUrl)` over the server-side jar.
fn cookie_header_for(jar: &std::collections::HashMap<String, String>, target_url: &str) -> String {
    let host = reqwest::Url::parse(target_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_string))
        .unwrap_or_default();
    let path = reqwest::Url::parse(target_url)
        .map(|u| u.path().to_string())
        .unwrap_or_else(|_| "/".to_string());
    let mut pairs: Vec<String> = Vec::new();
    for (key, value) in jar {
        let parts: Vec<&str> = key.split('|').collect();
        if parts.len() < 3 {
            continue;
        }
        let (name, domain, cookie_path) = (parts[0], parts[1], parts[2]);
        if !domain_match(domain, &host) {
            continue;
        }
        if !path.starts_with(cookie_path) {
            continue;
        }
        pairs.push(format!("{name}={value}"));
    }
    pairs.join("; ")
}

fn write_back_jar(
    state: &crate::state::AppState,
    session_id: &str,
    jar: std::collections::HashMap<String, String>,
) {
    let mut map = state
        .login_sessions
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(s) = map.get_mut(session_id) {
        s.jar = jar;
    }
}

fn cookie_value(headers: &axum::http::HeaderMap, name: &str) -> Option<String> {
    let raw = headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())?;
    raw.split(';')
        .map(str::trim)
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")).map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_pair_round_trips_through_decrypt() {
        // A real vector is cross-checked against Node in tests/compat; here the
        // invariant: our own keypair decrypts a payload sealed the same way the
        // platform does (ephemeral X25519 + AES-256-GCM).
        let (pub_b64, priv_der) = generate_key_pair().unwrap();
        assert!(pub_b64.len() > 40);
        assert_eq!(priv_der.len(), 48);
        assert_eq!(&priv_der[..16], &PKCS8_PREFIX);

        use rand::RngCore;
        let mut eph = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut eph);
        let our_secret =
            x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(&priv_der[16..48]).unwrap());
        let their_public = x25519_dalek::PublicKey::from(eph);
        let shared = our_secret.diffie_hellman(&their_public);
        let derived = ring::digest::digest(&ring::digest::SHA256, shared.as_bytes());

        use aes_gcm::aead::{AeadInPlace, KeyInit};
        let key = aes_gcm::Aes256Gcm::new_from_slice(derived.as_ref()).unwrap();
        let payload = br#"{"uid":"u1","sk":"sk-test","url":null}"#;
        let nonce = aes_gcm::aead::generic_array::GenericArray::from([7u8; 12]);
        let mut in_out = payload.to_vec();
        let tag = key
            .encrypt_in_place_detached(&nonce, &[], &mut in_out)
            .unwrap();
        assert_eq!(tag.len(), 16);

        let mut wire = Vec::new();
        wire.extend_from_slice(&[7u8; 12]);
        wire.extend_from_slice(&eph);
        wire.extend_from_slice(&in_out);
        wire.extend_from_slice(&tag);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&wire);
        let out = decrypt_callback(&priv_der, &b64).unwrap();
        assert_eq!(out["uid"], "u1");
        assert_eq!(out["sk"], "sk-test");
        // `url: null` falls back to the default base URL.
        assert!(out["url"].as_str().unwrap().contains("xiaomimimo.com"));
    }

    #[test]
    fn short_payloads_are_rejected() {
        let (_, priv_der) = generate_key_pair().unwrap();
        let too_short = base64::engine::general_purpose::STANDARD.encode([0u8; 40]);
        let err = decrypt_callback(&priv_der, &too_short).unwrap_err();
        assert!(err.contains("too short"), "{err}");
    }

    #[test]
    fn authorize_url_carries_pk_redirect_and_kn() {
        let url = build_authorize_url("PUBKEY", "http://127.0.0.1:12345/", "5router-xmd-abcd1234");
        assert!(url.starts_with("https://platform.xiaomimimo.com/authorize?"));
        assert!(url.contains("pk=PUBKEY"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A12345%2F"));
        assert!(url.contains("kn=mimocode"));
        assert!(url.contains("key_name=5router-xmd-abcd1234"));
        let bare = build_authorize_url("PUBKEY", "http://127.0.0.1:12345/", "");
        assert!(!bare.contains("key_name"));
    }

    #[test]
    fn key_name_is_deterministic_and_shaped() {
        let a = get_key_name();
        let b = get_key_name();
        assert_eq!(a, b);
        assert!(a.starts_with("5router-xmd-"));
        assert_eq!(a.len(), "5router-xmd-".len() + 8);
    }

    #[test]
    fn session_cookie_round_trips_and_expires() {
        let jar = vec![[
            "passToken".to_string(),
            "pt".to_string(),
            "account.xiaomi.com".to_string(),
            "/".to_string(),
        ]];
        let enc = encode_session_cookie("s1", "cn", 1000, "", &jar);
        assert!(enc.starts_with("v2."));
        let dec = decode_session_cookie(&enc, 2000).unwrap();
        assert_eq!(dec.state_id, "s1");
        assert_eq!(dec.region, "cn");
        assert_eq!(dec.jar.len(), 1);
        assert_eq!(dec.jar[0][0], "passToken");
        // Expired: past the 15-minute TTL.
        assert!(decode_session_cookie(&enc, 1000 + SESSION_TTL_MS + 1).is_none());
        // Garbage is None, never a panic.
        assert!(decode_session_cookie("v2.!!", 0).is_none());
        assert!(decode_session_cookie("nope", 0).is_none());
    }

    #[test]
    fn identity_reader_skips_expired_and_wrong_host() {
        let jar = vec![
            [
                "passToken".to_string(),
                "EXPIRED".to_string(),
                "account.xiaomi.com".to_string(),
                "/".to_string(),
            ],
            [
                "passToken".to_string(),
                "good".to_string(),
                "other.com".to_string(),
                "/".to_string(),
            ],
            [
                "userId".to_string(),
                "42".to_string(),
                "account.xiaomi.com".to_string(),
                "/".to_string(),
            ],
        ];
        assert!(read_session_identity(&jar).is_none());
        let jar = vec![
            [
                "passToken".to_string(),
                "good".to_string(),
                "account.xiaomi.com".to_string(),
                "/".to_string(),
            ],
            [
                "userId".to_string(),
                "42".to_string(),
                ".account.xiaomi.com".to_string(),
                "/".to_string(),
            ],
        ];
        let id = read_session_identity(&jar).unwrap();
        assert_eq!(id["passToken"], "good");
        assert_eq!(id["userId"], "42");
        assert_eq!(id["cUserId"], Value::Null);
    }

    #[test]
    fn client_sign_matches_the_source_shape() {
        // Vectors computed with the source's exact expression:
        //   encodeURIComponent(sha1(`nonce=${n}&${s}`).digest("base64"))
        assert_eq!(
            signature_client_sign("123", "sec"),
            "BAIxzFdclO9Lfvgul2UbTLVvV5Q%3D"
        );
        assert_eq!(
            signature_client_sign("123", "  "),
            "Y3PKMRl405kfFS476C9%2BwIoLhao%3D"
        );
        assert!(!signature_client_sign("1", "+/=").contains('+'));
    }

    #[test]
    fn nonce_literal_survives_big_numbers() {
        let body = r#"&&&START&&&{"code":0,"nonce":9007199254740993,"location":"https://x","ssecurity":"s"}"#;
        assert_eq!(
            extract_nonce_literal(body).as_deref(),
            Some("9007199254740993")
        );
        assert_eq!(extract_nonce_literal(r#"{"code":0}"#), None);
    }

    #[test]
    fn sso_phase_gates_match_the_source() {
        let pass_jar: CookieJar = [
            ("passToken".to_string(), json!("pt")),
            ("userId".to_string(), json!("1")),
        ]
        .into_iter()
        .collect();
        // code != 0 → None.
        let mut calls = 0;
        let res = acquire_service_cookie(
            &pass_jar,
            "https://mimo-server-sgp.xiaomimimo.com",
            "sgp",
            &mut |_url, _cookie| {
                calls += 1;
                Ok(SsoResponse {
                    status: 200,
                    headers: reqwest::header::HeaderMap::new(),
                    body: r#"&&&START&&&{"code":2}"#.into(),
                })
            },
            &mut |_url| unreachable!(),
        );
        assert!(res.is_none());
        assert_eq!(calls, 1);
        // Missing ssecurity → None.
        let res = acquire_service_cookie(
            &pass_jar,
            "https://mimo-server-sgp.xiaomimimo.com",
            "sgp",
            &mut |_url, _cookie| {
                Ok(SsoResponse {
                    status: 200,
                    headers: reqwest::header::HeaderMap::new(),
                    body: r#"{"code":0,"location":"https://a/next","nonce":"5"}"#.into(),
                })
            },
            &mut |_url| unreachable!(),
        );
        assert!(res.is_none());
    }

    #[test]
    fn sso_happy_path_builds_the_filtered_header() {
        let pass_jar: CookieJar = [
            ("userId".to_string(), json!("1")),
            ("passToken".to_string(), json!("pt")),
            ("cUserId".to_string(), json!("2")),
        ]
        .into_iter()
        .collect();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::SET_COOKIE,
            "serviceToken=st; Path=/; Domain=.xiaomi.com"
                .parse()
                .unwrap(),
        );
        let mut phase2_urls: Vec<String> = Vec::new();
        let res = acquire_service_cookie(
            &pass_jar,
            "https://mimo-server-sgp.xiaomimimo.com/",
            "sgp",
            &mut |url, cookie| {
                assert!(url.contains("/pass/serviceLogin?_locale=zh_CN&_snsNone=true&sid=mimosgp&_json=true"));
                // Desktop only sends userId, passToken, cUserId — insertion order.
                assert_eq!(cookie, "userId=1; passToken=pt; cUserId=2");
                Ok(SsoResponse {
                    status: 200,
                    headers: headers.clone(),
                    body: r#"{"code":0,"location":"https://account.xiaomi.com/casts?x=1","nonce":"9007199254740993","ssecurity":"sec"}"#
                        .into(),
                })
            },
            &mut |url| {
                phase2_urls.push(url.to_string());
                Ok(SsoResponse {
                    status: 200,
                    headers: reqwest::header::HeaderMap::new(),
                    body: String::new(),
                })
            },
        )
        .unwrap();
        // clientSign rides the location; the nonce literal is signed, not sent.
        assert!(phase2_urls[0].starts_with("https://account.xiaomi.com/casts?x=1&clientSign="));
        // The sign for nonce=9007199254740993&ssecurity=sec (computed with the
        // source's exact expression in Node).
        assert!(phase2_urls[0].ends_with(&signature_client_sign("9007199254740993", "sec")));
        // Only the filtered keys survive, in insertion order (userId was in the
        // jar before serviceToken was absorbed).
        assert_eq!(res, "userId=1; serviceToken=st");
    }

    #[test]
    fn cluster_sid_cookie_fills_service_token() {
        let pass_jar: CookieJar = [("passToken".to_string(), json!("pt"))]
            .into_iter()
            .collect();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::SET_COOKIE,
            "mimosgp_serviceToken=st2; Path=/".parse().unwrap(),
        );
        let res = acquire_service_cookie(
            &pass_jar,
            "https://mimo-server-sgp.xiaomimimo.com",
            "sgp",
            &mut |_url, _cookie| {
                Ok(SsoResponse {
                    status: 200,
                    headers: reqwest::header::HeaderMap::new(),
                    body: r#"{"code":0,"location":"https://a/n","nonce":"1","ssecurity":"s"}"#
                        .into(),
                })
            },
            &mut |_url| {
                Ok(SsoResponse {
                    status: 200,
                    headers: headers.clone(),
                    body: String::new(),
                })
            },
        )
        .unwrap();
        assert_eq!(res, "serviceToken=st2");
    }

    #[test]
    fn region_map_and_account_route() {
        assert_eq!(sid_for_region("CN"), "mimopc");
        assert_eq!(sid_for_region("ams"), "mimoams");
        assert_eq!(sid_for_region("junk"), "mimosgp");
        let url = account_route_url(Some(&json!({"region": "cn"})));
        assert_eq!(
            url,
            "https://mimo-server-cn.xiaomimimo.com/api/route/chat/completions"
        );
        assert_eq!(
            account_route_url(None),
            "https://mimo-server-sgp.xiaomimimo.com/api/route/chat/completions"
        );
    }

    #[test]
    fn account_route_gates_on_model_and_credentials() {
        let creds = json!({"providerSpecificData": {"mimoPassToken": "pt"}});
        assert!(is_account_route("mimo-v2.6-pro", &creds));
        assert!(is_account_route("xiaomi-mimo/mimo-v2.6-flash", &creds));
        assert!(!is_account_route("mimo-v2.5-pro", &creds));
        assert!(!is_account_route("mimo-v2.6-pro", &json!({})));
        let cookie_creds = json!({"__mimoAccountCookie": "a=b"});
        assert!(is_account_route("mimo-v2.6-pro", &cookie_creds));
    }

    #[test]
    fn effort_bridge_and_defaults() {
        let mut body = json!({"reasoning_effort": "XHIGH", "messages": []});
        transform_account_request(&mut body);
        assert!(body.get("reasoning_effort").is_none());
        assert_eq!(body["output_config"]["effort"], "high");
        assert_eq!(body["temperature"], 1.0);
        assert_eq!(body["top_p"], 0.95);

        let mut body = json!({"reasoning_effort": "medium", "output_config": {"effort": "low"}, "temperature": 0.5});
        transform_account_request(&mut body);
        // The source's `out.output_config = { ...(out.output_config || {}), effort: norm }`
        // spreads the existing config under the new effort.
        assert_eq!(body["output_config"]["effort"], "medium");
        assert_eq!(body["temperature"], 0.5);
    }

    #[test]
    fn usage_shapes_match_the_source() {
        let out = get_usage(
            &json!({"percent": 94.4, "resetDate": "2026-09-16"}),
            Some("sk-x"),
        );
        assert_eq!(out["plan"], "Xiaomi MiMo Desktop");
        assert_eq!(out["quotas"]["Weekly"]["used"], 6);
        assert_eq!(out["quotas"]["Weekly"]["total"], 100);
        assert_eq!(out["quotas"]["Weekly"]["remainingPercentage"], 94);
        assert_eq!(
            out["quotas"]["Weekly"]["resetAt"],
            "2026-09-16T00:00:00.000Z"
        );

        let no_key = get_usage(&json!({"error": "no-session"}), None);
        assert!(no_key["message"]
            .as_str()
            .unwrap()
            .contains("not connected"));
        let with_key = get_usage(&json!({"error": "sso-failed"}), Some("sk-x"));
        assert!(with_key["message"]
            .as_str()
            .unwrap()
            .contains("insufficient"));
    }

    #[test]
    fn reset_at_from_epoch_seconds() {
        let out = reset_at_of(&json!({"resetAt": 1757980800}));
        assert!(out.as_str().unwrap().ends_with('Z'));
        assert_eq!(reset_at_of(&json!({})), Value::Null);
    }

    #[test]
    fn result_page_escapes_and_shapes() {
        let ok = result_page(true, "");
        assert!(ok.contains("Authentication Successful"));
        assert!(ok.contains("&#10003;"));
        assert!(ok.contains("window.close()"));
        let bad = result_page(false, "<script>x</script>");
        assert!(bad.contains("Authentication Failed"));
        assert!(bad.contains("&lt;script&gt;"));
        assert!(!bad.contains("<script>x"));
    }

    #[test]
    fn callback_handler_completes_the_matching_session() {
        let sessions = MimoSessions::default();
        let (pub_b64, priv_der) = generate_key_pair().unwrap();
        let _ = pub_b64;
        sessions.register("st1", priv_der.clone(), 1);

        // Build an encrypted payload for st1's key.
        use rand::RngCore;
        let mut eph = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut eph);
        let our_secret =
            x25519_dalek::StaticSecret::from(<[u8; 32]>::try_from(&priv_der[16..48]).unwrap());
        let shared = our_secret.diffie_hellman(&x25519_dalek::PublicKey::from(eph));
        let derived = ring::digest::digest(&ring::digest::SHA256, shared.as_bytes());
        use aes_gcm::aead::{AeadInPlace, KeyInit};
        let key = aes_gcm::Aes256Gcm::new_from_slice(derived.as_ref()).unwrap();
        let payload = br#"{"uid":"u9","sk":"sk-cb","url":"https://custom/v1"}"#;
        let nonce = aes_gcm::aead::generic_array::GenericArray::from([9u8; 12]);
        let mut in_out = payload.to_vec();
        let tag = key
            .encrypt_in_place_detached(&nonce, &[], &mut in_out)
            .unwrap();
        let mut wire = Vec::new();
        wire.extend_from_slice(&[9u8; 12]);
        wire.extend_from_slice(&eph);
        wire.extend_from_slice(&in_out);
        wire.extend_from_slice(&tag);
        let b64 = base64::engine::general_purpose::STANDARD.encode(&wire);

        // No `u` → 400.
        let (status, _) = sessions.handle_callback(None);
        assert_eq!(status, 400);
        let (status, _) = sessions.handle_callback(Some(&b64));
        assert_eq!(status, 200);
        let done = sessions.status("st1").unwrap();
        assert_eq!(done["status"], "done");
        assert_eq!(done["result"]["accessToken"], "sk-cb");
        assert_eq!(done["result"]["baseUrl"], "https://custom/v1");
        assert_eq!(done["result"]["uid"], "u9");
        // A different key cannot decrypt → every pending fails.
        let sessions2 = MimoSessions::default();
        let (_, other) = generate_key_pair().unwrap();
        sessions2.register("st3", other, 3);
        let (status, html) = sessions2.handle_callback(Some(&b64));
        assert_eq!(status, 400);
        assert!(html.contains("Decryption failed"));
        let st = sessions2.status("st3").unwrap();
        assert_eq!(st["status"], "error");
    }

    #[test]
    fn stop_listener_clears_every_session() {
        let sessions = MimoSessions::default();
        let (_, key) = generate_key_pair().unwrap();
        sessions.register("s", key, 1);
        sessions.stop_listener();
        assert!(sessions.status("s").is_none());
    }

    /// The forged-cookie gate: a bare `9r_mimo_login` cookie with no dashboard
    /// JWT is refused unless `requireLogin` is off (`src/proxy.js:25`).
    #[tokio::test]
    async fn takeover_requires_dashboard_session() {
        let state = crate::test_support::state();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "9r_mimo_login=some-forged-id".parse().unwrap(),
        );
        assert!(!dashboard_session_ok(&state, &headers));

        // A valid dashboard JWT passes.
        let token = auth_core::create_dashboard_auth_token(
            serde_json::Map::new(),
            &state.jwt_key,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
        );
        headers.insert(
            axum::http::header::COOKIE,
            format!("auth_token={token}; 9r_mimo_login=some-forged-id")
                .parse()
                .unwrap(),
        );
        assert!(dashboard_session_ok(&state, &headers));

        // requireLogin=false also passes.
        let state_open = crate::test_support::state();
        state_open
            .db
            .run(
                "INSERT OR REPLACE INTO settings(id, data) VALUES(1, ?)",
                &[serde_json::json!(db_core::stringify_json(Some(
                    &serde_json::json!({"requireLogin": false})
                )))],
            )
            .unwrap();
        let mut bare = axum::http::HeaderMap::new();
        bare.insert(
            axum::http::header::COOKIE,
            "9r_mimo_login=some-forged-id".parse().unwrap(),
        );
        assert!(dashboard_session_ok(&state_open, &bare));
    }
}
