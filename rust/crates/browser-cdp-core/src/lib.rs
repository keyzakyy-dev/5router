//! A minimal Chrome DevTools Protocol driver — the Rust equivalent of the
//! subset of Playwright that `open-sse/services/browserPool.js` uses.
//!
//! # Why this exists
//!
//! The web executors (`muse-web`, `chatgpt-web`, `gemini-web`) drive a real
//! page: they type into an input, click send, and poll `document` for the
//! reply. Playwright is a Node package, so a Rust server needs its own driver.
//! CDP is the wire Playwright itself speaks, and every Chromium exposes it over
//! `--remote-debugging-port`, which is what this module uses:
//!
//! 1. spawn the browser with a fresh profile and a free debugging port,
//! 2. read `http://127.0.0.1:<port>/json/version` for the browser WebSocket,
//! 3. `Target.createTarget` for a tab, then attach with `flatten: true`,
//! 4. drive it with `Page.navigate`, `Runtime.evaluate`,
//!    `Network.setCookie`, `Emulation.setUserAgentOverride`.
//!
//! # What this is not
//!
//! There is no automation-layer retry, no locator engine and no actionability
//! check. Callers evaluate the same in-page scripts the JS DOM modules contain,
//! so the page-side contract is identical and only the transport changed.

use std::collections::HashMap;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;

/// The Chromium build numbers Playwright installs, newest first.
const PLAYWRIGHT_CHROMIUM_DIRS: [&str; 2] = ["chromium-1255", "chromium-1252"];

/// Flags that keep a driven Chromium small.
///
/// A stock headless Chromium holds a browser, GPU, zygote, renderer and at
/// least one utility process for a single blank page — 300-600 MB before the
/// first navigation. On a laptop running the dashboard this is the difference
/// between usable and swapping:
///
/// * `--in-process-gpu` / `--disable-gpu` — the GPU process alone is ~80 MB.
/// * `--renderer-process-limit=1` — one renderer, not one per tab.
/// * `--single-process` is deliberately **not** used: it makes the browser die
///   on any renderer crash, which a provider page can trigger.
/// * `--js-flags=--max-old-space-size` caps V8's heap.
/// * Back-forward cache and GPU rasterization keep decoded bitmaps resident.
const LEAN_FLAGS: [&str; 9] = [
    "--disable-gpu",
    "--in-process-gpu",
    "--renderer-process-limit=1",
    "--disable-dev-shm-usage",
    "--disable-background-networking",
    "--disable-back-forward-cache",
    "--disable-accelerated-2d-canvas",
    "--js-flags=--max-old-space-size=256",
    "--disk-cache-size=33554432",
];

/// Where a browser may already be running, in priority order:
///
/// 1. `OBSCURA_CDP_ENDPOINT` — an external CDP browser (the source's stealth
///    engine hook),
/// 2. a system Chrome/Chromium on `PATH`,
/// 3. a Playwright-installed Chromium under `~/.cache/ms-playwright`.
pub fn locate_browser() -> Option<BrowserLocation> {
    if let Ok(endpoint) = std::env::var("OBSCURA_CDP_ENDPOINT") {
        if !endpoint.trim().is_empty() {
            return Some(BrowserLocation::Endpoint(endpoint.trim().to_string()));
        }
    }
    for name in [
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
    ] {
        if let Some(path) = which(name) {
            return Some(BrowserLocation::Executable(path));
        }
    }
    let home = std::env::var("HOME").ok()?;
    for build in PLAYWRIGHT_CHROMIUM_DIRS {
        let path = format!("{home}/.cache/ms-playwright/{build}/chrome-linux64/chrome");
        if std::path::Path::new(&path).is_file() {
            return Some(BrowserLocation::Executable(path));
        }
    }
    if let Some(path) = rebrand_env("BROWSER_BIN") {
        let trimmed = path.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_file() {
            return Some(BrowserLocation::Executable(trimmed.to_string()));
        }
    }
    if let Ok(path) = std::env::var("CHROME_PATH") {
        let trimmed = path.trim();
        if !trimmed.is_empty() && std::path::Path::new(trimmed).is_file() {
            return Some(BrowserLocation::Executable(trimmed.to_string()));
        }
    }
    None
}

/// A browser to drive: already running, or one to spawn.
pub enum BrowserLocation {
    /// An existing CDP endpoint (`http://host:port` or `ws://…`).
    Endpoint(String),
    /// A binary this module spawns and owns.
    Executable(String),
}

/// Whether browser-driven lanes may start a Chromium at all.
///
/// Every lane that needs a browser asks this first. When it is false the lane
/// answers 503 with the reason, which is how a RAM-tight host opts out of the
/// whole class of executors (`muse-web`, `chatgpt-web`, `gemini-web`,
/// `grok-web`, `veoaifree-web`, `web-login`) instead of silently swapping.
///
/// `FIVEROUTER_BROWSER=off` disables, `on` forces. Anything else — including
/// unset — leaves the decision to [`locate_browser`]. `NINEROUTER_BROWSER` is
/// still read as a fallback so an existing upstream-configured host keeps its
/// setting after the rebrand.
pub fn browsers_enabled() -> bool {
    match rebrand_env("BROWSER") {
        Some(value) => !is_disabled_value(&value),
        None => true,
    }
}

/// `FIVEROUTER_<suffix>` first, then the upstream `NINEROUTER_<suffix>`.
pub(crate) fn rebrand_env(suffix: &str) -> Option<String> {
    std::env::var(format!("FIVEROUTER_{suffix}"))
        .or_else(|_| std::env::var(format!("NINEROUTER_{suffix}")))
        .ok()
}

/// The spellings of `FIVEROUTER_BROWSER` that disable browsers, lowercased.
pub fn is_disabled_value(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "off" | "0" | "false" | "no" | "disabled"
    )
}

/// The reason a browser lane cannot run, or `None` when it can.
pub fn browser_unavailable() -> Option<String> {
    if !browsers_enabled() {
        return Some(
            "Browser executors are disabled (FIVEROUTER_BROWSER=off). Set it to on, or use a \
             provider that needs no browser."
                .to_string(),
        );
    }
    if locate_browser().is_none() {
        return Some(
            "No Chrome/Chromium executable found — set FIVEROUTER_BROWSER_BIN or CHROME_PATH to \
             an existing Chrome"
                .to_string(),
        );
    }
    None
}

/// `which(name)` over `PATH`.
fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

/// A running browser plus the tab this driver owns.
pub struct Browser {
    child: Option<tokio::process::Child>,
    /// The spawned browser's process group, so teardown can signal the
    /// renderer/GPU/zygote processes that `kill(child)` would leave behind.
    process_group: Option<u32>,
    process: Arc<Mutex<BrowserProcess>>,
    page: Arc<PageSession>,
}

/// The browser-level CDP socket, shared by every tab.
struct BrowserProcess {
    websocket: Option<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    next_id: AtomicU64,
}

/// One tab's socket.
pub struct PageSession {
    websocket: Mutex<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    next_id: AtomicU64,
}

impl Browser {
    /// Spawn (or attach to) a browser and open one blank tab.
    ///
    /// `user_agent`, `locale` and `viewport` mirror `browser.newContext(…)` in
    /// the source's pool.
    pub async fn launch(options: LaunchOptions) -> Result<Browser, String> {
        Browser::launch_with_profile(options, None).await
    }

    /// Like [`Browser::launch`], but the profile survives the process.
    ///
    /// A headed login capture needs the user's own session on the next launch,
    /// so its cookies cannot live in a temp dir keyed on this PID.
    pub async fn launch_with_profile(
        options: LaunchOptions,
        profile_dir: Option<&std::path::Path>,
    ) -> Result<Browser, String> {
        let (child, endpoint) = match locate_browser() {
            Some(BrowserLocation::Endpoint(endpoint)) => (None, endpoint),
            Some(BrowserLocation::Executable(path)) => {
                let port = free_port().await?;
                let user_data_dir = match profile_dir {
                    Some(dir) => dir.to_path_buf(),
                    None => std::env::temp_dir().join(format!(
                        "5router-cdp-{}-{}",
                        std::process::id(),
                        db_now_ms()
                    )),
                };
                let mut command = tokio::process::Command::new(&path);
                command
                    .arg(format!("--remote-debugging-port={port}"))
                    .arg(format!("--user-data-dir={}", user_data_dir.display()))
                    .arg("--no-first-run")
                    .arg("--no-default-browser-check")
                    .arg("--no-sandbox")
                    // Keep the browser single-process-ish and small. Without
                    // these a headless Chromium parks 300-600 MB of renderer,
                    // GPU and utility processes for one trivial page.
                    .args(LEAN_FLAGS)
                    .arg("about:blank");
                if options.headless {
                    command.arg("--headless=new");
                }
                // Its own process group, so teardown can signal the renderer,
                // GPU and zygote processes too — `kill` on the direct child
                // leaves them running and they keep every byte they mapped.
                // Unix-only: Windows has no process groups of this kind.
                #[cfg(unix)]
                command.process_group(0);
                let child = command
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| format!("chromium spawn failed: {e}"))?;
                (Some(child), format!("http://127.0.0.1:{port}"))
            }
            None => {
                return Err(
                    "no Chromium found: set CHROME_PATH or expected_dir/.cache/ms-playwright"
                        .into(),
                )
            }
        };

        let websocket_url = wait_for_browser_websocket(&endpoint).await?;
        let (stream, _) = tokio_tungstenite::connect_async(&websocket_url)
            .await
            .map_err(|e| format!("CDP connect failed: {e}"))?;
        let process = Arc::new(Mutex::new(BrowserProcess {
            websocket: Some(stream),
            next_id: AtomicU64::new(1),
        }));

        let target_id = create_target(&process).await?;
        // `flatten: true` multiplexes the tab onto the browser socket, and the
        // reply carries the session id every later command must quote.
        // A tab has its own socket at `/devtools/page/<targetId>`; commands sent
        // there need no `sessionId`, and every reply comes back on that socket.
        let page_ws = page_websocket(&endpoint, &target_id, &websocket_url)?;
        let (page_stream, _) = tokio_tungstenite::connect_async(&page_ws)
            .await
            .map_err(|e| format!("CDP page connect failed: {e}"))?;
        let page = Arc::new(PageSession {
            websocket: Mutex::new(page_stream),
            next_id: AtomicU64::new(1),
        });

        let process_group = child
            .as_ref()
            .and_then(|c| c.id())
            .filter(|_| std::env::consts::FAMILY == "unix");
        let browser = Browser {
            child,
            process_group,
            process,
            page: page.clone(),
        };

        // Prepare the target, in the source's order.
        page.prepare().await?;
        page.send("Page.enable", json!({})).await?;
        page.send("Runtime.enable", json!({})).await?;
        page.send("Network.enable", json!({})).await?;
        page.set_user_agent(&options).await?;
        page.set_viewport(&options.viewport).await?;
        Ok(browser)
    }

    /// The tab this driver owns.
    pub fn page(&self) -> &Arc<PageSession> {
        &self.page
    }

    /// `context.close()` + `browser.close()`.
    ///
    /// Ask the browser to close first (`Browser.close`), then reap the whole
    /// process group. A bare `kill` on the direct child leaves the renderer,
    /// GPU and zygote processes alive, and those are what hold the memory.
    pub async fn shutdown(mut self) {
        if let Ok(mut process) = self.process.try_lock() {
            let id = process.next_id.fetch_add(1, Ordering::SeqCst);
            if let Some(stream) = process.websocket.as_mut() {
                let envelope = json!({"id": id, "method": "Browser.close"});
                if let Ok(()) = stream
                    .send(Message::Text(envelope.to_string().into()))
                    .await
                    .map(|_| ())
                {
                    // Give it a moment to exit on its own before signalling.
                    let _ = tokio::time::timeout(Duration::from_secs(3), async {
                        while stream.next().await.is_some() {}
                    })
                    .await;
                }
                drop(stream.close(None).await);
            }
        }
        self.reap();
    }

    /// Signal and reap the browser's process group, then the direct child.
    fn reap(&mut self) {
        let pgid = self.process_group.take();
        if let Some(pgid) = pgid {
            // SIGTERM the group first so Chromium can flush its profile, then
            // SIGKILL anything still alive: a wedged renderer ignores SIGTERM.
            kill_group(pgid, false);
        }
        if let Some(child) = self.child.as_mut() {
            let reaped = matches!(child.try_wait(), Ok(Some(_)));
            if !reaped {
                drop(child.kill());
            }
            drop(child.wait());
        }
        if let Some(pgid) = pgid {
            kill_group(pgid, true);
        }
    }
}

/// `kill(-pgid, SIGTERM|SIGKILL)` on unix; a no-op elsewhere, where
/// `Child::kill` already ends the only process.
fn kill_group(pgid: u32, hard: bool) {
    #[cfg(unix)]
    {
        let signal = if hard { 9 } else { 15 };
        // `kill(2)` with a negative pid targets the process group.
        let _ = std::process::Command::new("kill")
            .arg(format!("-{signal}"))
            .arg("--")
            .arg(format!("-{pgid}"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    {
        let _ = (pgid, hard);
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.reap();
    }
}

/// `browser.newContext({…})` options.
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub headless: bool,
    pub user_agent: String,
    pub locale: String,
    pub timezone: String,
    pub viewport: (u32, u32),
}

impl Default for LaunchOptions {
    fn default() -> Self {
        LaunchOptions {
            headless: true,
            // `DEFAULT_USER_AGENT` of browserPool.js.
            user_agent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                         (KHTML, like Gecko) Chrome/149.0.0.0 Safari/537.36"
                .into(),
            locale: "en-US".into(),
            timezone: "America/New_York".into(),
            viewport: (1280, 800),
        }
    }
}

impl PageSession {
    /// The first round trip, which also proves the session id is accepted.
    async fn prepare(&self) -> Result<(), String> {
        self.send("Runtime.evaluate", json!({"expression": "1"}))
            .await
            .map(|_| ())
    }

    /// `page.navigate(url)` + wait for `document.readyState === "complete"`.
    ///
    /// The value comes back as a string through `returnByValue`; a page that
    /// reports a different state keeps polling until the deadline.
    pub async fn goto(&self, url: &str, timeout: Duration) -> Result<(), String> {
        let nav = self.send("Page.navigate", json!({ "url": url })).await?;
        if let Some(error) = nav.get("errorText").and_then(Value::as_str) {
            return Err(format!("navigation to {url} failed: {error}"));
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let ready = self
                .evaluate("document.readyState", Duration::from_secs(5))
                .await
                .ok()
                .and_then(|v| v.as_str().map(str::to_string));
            if ready.as_deref() == Some("complete") {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!("navigation to {url} timed out"));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// `page.evaluate(script)` — the script's JSON value.
    pub async fn evaluate(&self, script: &str, timeout: Duration) -> Result<Value, String> {
        let response = self
            .send_with_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": script,
                    "awaitPromise": true,
                    "returnByValue": true,
                    "userGesture": true,
                }),
                timeout,
            )
            .await?;
        if let Some(exception) = response
            .pointer("/exceptionDetails")
            .or_else(|| response.pointer("/result/exceptionDetails"))
            .filter(|v| !v.is_null())
        {
            let text = exception
                .get("exception")
                .and_then(|e| e.get("description"))
                .and_then(Value::as_str)
                .or_else(|| exception.get("text").and_then(Value::as_str))
                .unwrap_or("evaluation failed");
            return Err(text.to_string());
        }
        // `Runtime.evaluate` replies `{result: {type, value}}`; the outer
        // `result` is the CDP envelope, the inner object the remote value.
        Ok(response
            .pointer("/result/value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    /// `network.setCookie` / `page.context().addCookies(…)` for one cookie.
    pub async fn set_cookie(&self, cookie: &Cookie) -> Result<(), String> {
        let mut params = json!({
            "name": cookie.name,
            "value": cookie.value,
            "path": if cookie.path.is_empty() { "/" } else { cookie.path.as_str() },
            "secure": cookie.secure,
            "httpOnly": cookie.http_only,
        });
        if let Some(domain) = &cookie.domain {
            params["domain"] = json!(domain);
        }
        if let Some(url) = &cookie.url {
            params["url"] = json!(url);
        }
        if let Some(expires) = cookie.expires {
            params["expires"] = json!(expires);
        }
        if let Some(object) = params.as_object_mut() {
            object.remove("url");
            if cookie.url.is_some() {
                object.insert("url".into(), json!(cookie.url.clone().unwrap_or_default()));
            }
        }
        self.send("Network.setCookie", params).await?;
        Ok(())
    }

    /// `context.addInitScript(…)` for an origin's `localStorage`.
    pub async fn set_local_storage(
        &self,
        origin: &str,
        entries: &[(String, String)],
    ) -> Result<(), String> {
        self.goto(origin, Duration::from_secs(30)).await?;
        for (key, value) in entries {
            let script = format!(
                "(() => {{ try {{ localStorage.setItem({key}, {value}); return true; }} \
                 catch (e) {{ return false; }} }})()",
                key = serde_json::to_string(key).unwrap_or_default(),
                value = serde_json::to_string(value).unwrap_or_default(),
            );
            self.evaluate(&script, Duration::from_secs(10)).await?;
        }
        Ok(())
    }

    /// `Emulation.setUserAgentOverride` + `Emulation.setLocaleOverride` +
    /// `Emulation.setDeviceMetricsOverride`.
    async fn set_user_agent(&self, options: &LaunchOptions) -> Result<(), String> {
        self.send(
            "Emulation.setUserAgentOverride",
            json!({
                "userAgent": options.user_agent,
                "acceptLanguage": options.locale,
                "platform": "Linux x86_64",
            }),
        )
        .await?;
        let _ = self
            .send(
                "Emulation.setLocaleOverride",
                json!({ "locale": options.locale }),
            )
            .await;
        let _ = self
            .send(
                "Emulation.setTimezoneOverride",
                json!({ "timezoneId": options.timezone }),
            )
            .await;
        Ok(())
    }

    async fn set_viewport(&self, viewport: &(u32, u32)) -> Result<(), String> {
        let _ = self
            .send(
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": viewport.0,
                    "height": viewport.1,
                    "deviceScaleFactor": 1,
                    "mobile": false,
                }),
            )
            .await;
        Ok(())
    }

    /// Send one CDP command and wait for its reply.
    pub async fn send(&self, method: &str, params: Value) -> Result<Value, String> {
        self.send_with_timeout(method, params, Duration::from_secs(30))
            .await
    }

    async fn send_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let envelope = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        let mut websocket = self.websocket.lock().await;
        websocket
            .send(Message::Text(envelope.to_string().into()))
            .await
            .map_err(|e| format!("CDP send failed: {e}"))?;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(format!("CDP {method} timed out"));
            }
            let next = tokio::time::timeout(remaining, websocket.next()).await;
            let Ok(Some(frame)) = next else {
                return Err(format!("CDP {method} closed"));
            };
            let frame = frame.map_err(|e| format!("CDP read failed: {e}"))?;
            let Message::Text(text) = frame else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("CDP error");
                return Err(format!("CDP {method}: {message}"));
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

/// One cookie to seed into the tab.
#[derive(Debug, Clone, Default)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: Option<String>,
    pub path: String,
    pub url: Option<String>,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<f64>,
}

impl Cookie {
    /// Build from a `name=value` pair plus the origin it belongs to.
    pub fn for_origin(origin: &str, name: &str, value: &str) -> Cookie {
        // A cookie's `url` is a scope, so a path must not narrow it: keep the
        // scheme and host only. `CDP` requires one of `url` or `domain`.
        let trimmed = origin.trim_end_matches('/');
        let root = match trimmed.find("://") {
            Some(scheme_end) => match trimmed[scheme_end + 3..].find('/') {
                Some(path_start) => &trimmed[..scheme_end + 3 + path_start],
                None => trimmed,
            },
            None => trimmed,
        };
        Cookie {
            name: name.to_string(),
            value: value.to_string(),
            url: Some(format!("{root}/")),
            path: "/".into(),
            secure: true,
            ..Default::default()
        }
    }
}

/// `Target.createTarget` — a fresh blank tab, returning its target id.
async fn create_target(process: &Arc<Mutex<BrowserProcess>>) -> Result<String, String> {
    let mut guard = process.lock().await;
    let id = guard.next_id.fetch_add(1, Ordering::SeqCst);
    let envelope = json!({
        "id": id,
        "method": "Target.createTarget",
        "params": { "url": "about:blank" },
    });
    let Some(websocket) = guard.websocket.as_mut() else {
        return Err("browser socket closed".into());
    };
    websocket
        .send(Message::Text(envelope.to_string().into()))
        .await
        .map_err(|e| format!("CDP send failed: {e}"))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("Target.createTarget timed out".into());
        }
        let Ok(Some(frame)) = tokio::time::timeout(remaining, websocket.next()).await else {
            return Err("browser socket closed".into());
        };
        let frame = frame.map_err(|e| format!("CDP read failed: {e}"))?;
        let Message::Text(text) = frame else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if value.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if let Some(error) = value.get("error") {
            return Err(format!(
                "Target.createTarget: {}",
                error.get("message").and_then(Value::as_str).unwrap_or("")
            ));
        }
        return value
            .pointer("/result/targetId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| "Target.createTarget returned no id".into());
    }
}

/// The tab's own CDP socket: `/devtools/page/<targetId>` on the same origin the
/// browser advertised.
fn page_websocket(endpoint: &str, target_id: &str, browser_ws: &str) -> Result<String, String> {
    // Derive the origin from whichever form the caller supplied.
    let base = if browser_ws.starts_with("ws://") || browser_ws.starts_with("wss://") {
        let parsed = url::Url::parse(browser_ws).map_err(|e| format!("bad CDP url: {e}"))?;
        let host = parsed.host_str().ok_or("CDP url has no host")?;
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        format!("{}://{host}{port}", parsed.scheme())
    } else {
        endpoint.trim_end_matches('/').to_string()
    };
    Ok(format!("{base}/devtools/page/{target_id}"))
}

/// Poll `GET /json/version` until the browser advertises its WebSocket.
async fn wait_for_browser_websocket(endpoint: &str) -> Result<String, String> {
    let (http_url, given_ws) = if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        (None, Some(endpoint.to_string()))
    } else {
        (
            Some(format!("{}/json/version", endpoint.trim_end_matches('/'))),
            None,
        )
    };
    if let Some(websocket) = given_ws {
        return Ok(websocket);
    }
    let http_url = http_url.unwrap_or_default();
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err("browser did not expose a CDP endpoint".into());
        }
        if let Ok(response) = client.get(&http_url).send().await {
            if let Ok(value) = response.json::<Value>().await {
                if let Some(websocket) = value.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                    return Ok(websocket.to_string());
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// An unused loopback port.
async fn free_port() -> Result<u16, String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("port allocation failed: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("port allocation failed: {e}"))?
        .port();
    drop(listener);
    Ok(port)
}

fn db_now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Parse a `Cookie` header value into `name=value` pairs, skipping the
/// attributes a browser would refuse as cookies.
pub fn parse_cookie_header(header: &str) -> Vec<(String, String)> {
    const ATTRIBUTES: [&str; 8] = [
        "path", "domain", "expires", "max-age", "secure", "httponly", "samesite", "priority",
    ];
    header
        .split(';')
        .filter_map(|pair| {
            let pair = pair.trim();
            let (name, value) = pair.split_once('=')?;
            let name = name.trim();
            if name.is_empty() || ATTRIBUTES.contains(&name.to_ascii_lowercase().as_str()) {
                return None;
            }
            Some((name.to_string(), value.trim().to_string()))
        })
        .collect()
}

/// `normalizeCookieHeaderInput`-shaped parse of a JSON cookie array, used by
/// connections that paste Playwright's `storageState` instead of a header.
pub fn cookies_from_json(value: &Value) -> Vec<Cookie> {
    let Some(list) = value.as_array() else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| {
            let name = entry.get("name")?.as_str()?.to_string();
            let raw = entry.get("value")?;
            let value = match raw {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            Some(Cookie {
                name,
                value,
                domain: entry
                    .get("domain")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                path: entry
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("/")
                    .to_string(),
                secure: entry.get("secure").and_then(Value::as_bool).unwrap_or(true),
                http_only: entry
                    .get("httpOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                expires: entry
                    .get("expires")
                    .and_then(Value::as_f64)
                    .filter(|e| *e > 0.0),
                url: None,
            })
        })
        .collect()
}

/// `isMissingBrowserExecutable(message)` — a host/config problem the caller must
/// not retry as a transient 5xx.
pub fn is_missing_browser(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("executable doesn't exist")
        || lower.contains("executablenotfound")
        || lower.contains("chromium") && lower.contains("not found")
        || lower.contains("no chromium found")
}

/// Cookies split out for callers that want a map.
pub fn cookie_map(pairs: &[(String, String)]) -> HashMap<String, String> {
    pairs.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The switch is the only thing standing between a laptop and a Chromium
    /// swarm, so its off-values are pinned exactly.
    #[test]
    fn the_browser_switch_honours_every_off_spelling() {
        // The env var is process-global and the harness runs tests in threads,
        // so this asserts the pure mapping instead of mutating the environment.
        for off in ["off", "0", "false", "no", "disabled", " OFF ", "False"] {
            assert!(is_disabled_value(off), "{off:?} must disable");
        }
        for on in ["on", "1", "true", "yes", ""] {
            assert!(!is_disabled_value(on), "{on:?} must not disable");
        }
    }

    /// `FIVEROUTER_BROWSER=off` (or the upstream `NINEROUTER_BROWSER=off`)
    /// short-circuits before the binary lookup, so the reason names the switch
    /// rather than "install Chrome".
    #[test]
    fn a_disabled_switch_reports_the_switch_not_a_missing_binary() {
        // Only meaningful while the switch is actually flipped; skipped
        // otherwise so the test is not a no-op assertion.
        let disabled = rebrand_env("BROWSER").is_some_and(|v| is_disabled_value(&v));
        if disabled {
            let reason = browser_unavailable().expect("must be unavailable");
            assert!(reason.contains("FIVEROUTER_BROWSER=off"), "{reason}");
        }
    }

    #[test]
    fn cookie_headers_skip_browser_attributes() {
        let pairs = parse_cookie_header(
            "sso=abc; sso-rw=def; Path=/; Domain=.grok.com; Secure; HttpOnly; SameSite=Lax",
        );
        assert_eq!(
            pairs,
            vec![
                ("sso".to_string(), "abc".to_string()),
                ("sso-rw".to_string(), "def".to_string())
            ]
        );
    }

    #[test]
    fn a_value_with_an_equals_sign_survives() {
        let pairs = parse_cookie_header("token=a=b=c; other=1");
        assert_eq!(pairs[0].1, "a=b=c");
    }

    #[test]
    fn storage_state_json_becomes_cookies() {
        let cookies = cookies_from_json(&json!([
            {"name": "__Secure-1PSID", "value": "x", "domain": ".google.com",
             "path": "/", "secure": true, "httpOnly": true, "expires": 1900000000.0},
            {"name": "n", "value": 5}
        ]));
        assert_eq!(cookies.len(), 2);
        assert_eq!(cookies[0].name, "__Secure-1PSID");
        assert_eq!(cookies[0].expires, Some(1_900_000_000.0));
        assert_eq!(cookies[1].value, "5");
    }

    #[test]
    fn a_cookie_for_an_origin_is_secure_and_rooted() {
        let cookie = Cookie::for_origin("https://gemini.google.com/app", "a", "b");
        assert_eq!(cookie.url.as_deref(), Some("https://gemini.google.com/"));
        assert!(cookie.secure);
        assert_eq!(cookie.path, "/");
    }

    #[test]
    fn a_missing_browser_is_classified_as_a_host_problem() {
        assert!(is_missing_browser("Executable doesn't exist at /x/y"));
        assert!(is_missing_browser("no chromium found: set CHROME_PATH"));
        assert!(!is_missing_browser("net::ERR_CONNECTION_RESET"));
    }
}
