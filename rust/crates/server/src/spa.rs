//! Serves the Track B SPA (`web/dist`) from the Rust front door (Track B, B4).
//!
//! Next.js is the behavioural oracle and stays untouched; this module is what
//! replaces `next start` for the dashboard once the SPA is built. It is the
//! router's **fallback**, so it only ever sees a request the guard already
//! allowed (the guard redirects `/` and gates `/dashboard`).
//!
//! # Boot data
//!
//! `web/BOOT_DATA_DESIGN.md` fixes the contract: the build ships
//! `window.__5R_BOOT__ = window.__5R_BOOT__ || {}` as a dev fallback, and the
//! server **appends** a second script with the real values before `</head>`.
//! Nothing under `web/dist` is rewritten, so the artifact stays byte-identical
//! to the build.
//!
//! `machineId` is the same `getConsistentMachineId()` hash the Next server
//! rendered into the four server-component pages. The SPA's
//! `getMachineIdSync()` reads it synchronously, so the first render already has
//! the value and no loading flash exists.
//!
//! `cloudUrl` is `NEXT_PUBLIC_CLOUD_URL`, the only build-time literal the client
//! graph still read (`ToolDetailClient`, `ClaudeToolCard`, `DroidToolCard`).
//! `web/vite.config.js` defines `process.env.NEXT_PUBLIC_CLOUD_URL` as
//! `(globalThis.__5R_ENV__||{}).cloudUrl`, so `__5R_ENV__` carries it.
//!
//! # Why not `tower-http::ServeDir`
//!
//! The file set is small and fixed and the only dynamic part is the boot
//! script. `ServeDir` would pull `mime_guess` to type the same handful of
//! extensions named below, and offers no hook for injecting a per-process
//! script. This module is the smaller thing that does the job.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::state::AppState;

/// Where the built SPA lives, relative to the process's working directory.
pub const DEFAULT_SPA_DIR: &str = "web/dist";

#[derive(Clone, Debug)]
pub struct Spa {
    root: PathBuf,
    /// `NEXT_PUBLIC_CLOUD_URL`, read once at boot rather than per request.
    cloud_url: String,
}

impl Spa {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cloud_url: String::new(),
        }
    }

    pub fn with_cloud_url(mut self, cloud_url: impl Into<String>) -> Self {
        self.cloud_url = cloud_url.into();
        self
    }

    /// The root, for the boot log line.
    pub fn root_display(&self) -> String {
        self.root.display().to_string()
    }

    /// Resolved from `FIVEROUTER_WEB_DIST` (then the generic `SPA_DIR`, else
    /// [`DEFAULT_SPA_DIR`]) and `NEXT_PUBLIC_CLOUD_URL`. Called once from `main`.
    ///
    /// `FIVEROUTER_WEB_DIST` is the rebrand's documented switch; `SPA_DIR`
    /// stays as a fallback so existing scripts and the Track-B harness keep
    /// working unchanged.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let dir = get("FIVEROUTER_WEB_DIST")
            .or_else(|| get("SPA_DIR"))
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SPA_DIR.to_string());
        Self::at(dir)
            .map(|spa| spa.with_cloud_url(get("NEXT_PUBLIC_CLOUD_URL").unwrap_or_default()))
    }

    /// `None` when there is no built `index.html` at `dir`: a checkout that
    /// never built the frontend keeps serving the API and answers 404 for
    /// pages, which is the honest state.
    pub fn at(dir: impl Into<PathBuf>) -> Option<Self> {
        let spa = Spa::new(dir);
        spa.root.join("index.html").is_file().then_some(spa)
    }

    /// Resolve a request path to a file under `root`, refusing traversal.
    ///
    /// Only normal components are followed, so `..` cannot escape. Encoded
    /// dots are refused too rather than decoded — every name in `web/dist` is
    /// plain ASCII, so a percent-encoded one is never a real asset.
    fn resolve(&self, path: &str) -> Option<PathBuf> {
        if path.contains('\0') || path.to_ascii_lowercase().contains("%2e") {
            return None;
        }
        let mut out = self.root.clone();
        for component in Path::new(path.trim_start_matches('/')).components() {
            match component {
                Component::Normal(part) => out.push(part),
                Component::CurDir => {}
                _ => return None,
            }
        }
        out.is_file().then_some(out)
    }
}

/// The boot `<script>` for this process, or `None` when the machine id is
/// unavailable — an absent script leaves the build's empty fallback in place,
/// which is the documented "no boot data" state.
fn boot_script(state: &AppState, spa: &Spa) -> Option<String> {
    let machine_id = state.machine_id()?;
    // `serde_json` escapes the value, so a salt containing a quote or
    // `</script>` cannot break out of the tag.
    let boot = serde_json::json!({ "machineId": machine_id });
    let env = serde_json::json!({ "cloudUrl": spa.cloud_url });
    Some(format!(
        "<script>window.__5R_BOOT__={boot};window.__5R_ENV__={env}</script>"
    ))
}

/// Insert the boot script directly before `</head>` — after the build's own
/// fallback marker, so it overwrites the empty values and runs before the
/// module entry Vite puts at the end of `<body>`.
fn inject_boot(html: &str, script: Option<&str>) -> String {
    let Some(script) = script else {
        return html.to_string();
    };
    match html.find("</head>") {
        Some(at) => {
            let mut out = String::with_capacity(html.len() + script.len());
            out.push_str(&html[..at]);
            out.push_str(script);
            out.push_str(&html[at..]);
            out
        }
        None => format!("{script}{html}"),
    }
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "webmanifest" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Vite names chunks by content hash, so a chunk URL never changes meaning.
/// The public directory (fonts, icons, svg) is not hashed and revalidates.
fn is_hashed_asset(path: &str) -> bool {
    path.starts_with("/assets/")
}

struct Compressed {
    body: Vec<u8>,
    encoding: Option<&'static str>,
}

/// gzip when the client accepts it and the type is text-like.
///
/// Only gzip: it is what the source's default middleware produces, and it needs
/// no extra crate beyond `flate2`. Images and fonts are already compressed, so
/// they are passed through untouched — that also keeps the asset bytes a
/// browser caches byte-identical to the build.
fn compress(bytes: Vec<u8>, ctype: &str, accept_encoding: &str) -> Compressed {
    let text_like = ctype.starts_with("text/")
        || ctype.starts_with("application/json")
        || ctype.starts_with("application/javascript")
        || ctype.starts_with("application/wasm")
        || ctype.starts_with("image/svg+xml");
    let accepts_gzip = accept_encoding
        .split(',')
        .any(|part| part.trim().split(';').next() == Some("gzip"));
    if !text_like || !accepts_gzip || bytes.len() < 1024 {
        return Compressed {
            body: bytes,
            encoding: None,
        };
    }
    let mut out = Vec::with_capacity(bytes.len() / 3);
    let mut encoder = flate2::write::GzEncoder::new(&mut out, flate2::Compression::default());
    use std::io::Write;
    if encoder.write_all(&bytes).is_err() || encoder.finish().is_err() {
        // Fall back to identity rather than serving a truncated body.
        return Compressed {
            body: bytes,
            encoding: None,
        };
    }
    compressed_or_identity(bytes, out)
}

/// Keep the compressed form only when it actually saves bytes.
fn compressed_or_identity(original: Vec<u8>, gzipped: Vec<u8>) -> Compressed {
    if gzipped.len() < original.len() {
        Compressed {
            body: gzipped,
            encoding: Some("gzip"),
        }
    } else {
        Compressed {
            body: original,
            encoding: None,
        }
    }
}

fn file_response(path: &Path, immutable: bool, accept_encoding: &str) -> Response {
    let Ok(bytes) = std::fs::read(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let ctype = content_type(path);
    // `next start` compresses by default (`compress: true` in
    // `config-shared.js`), so an uncompressed 2 MB bundle here would be a
    // regression for every dashboard load.
    let compressed = compress(bytes, ctype, accept_encoding);
    let mut res = Response::new(Body::from(compressed.body));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(ctype));
    if let Some(encoding) = compressed.encoding {
        res.headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if immutable {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        }),
    );
    res
}

fn serve_index(spa: &Spa, state: &AppState) -> Response {
    serve_index_with_status(spa, state, StatusCode::OK)
}

/// The shell, under a chosen status. `web/BOOT_DATA_DESIGN.md` §5a(A) fixes the
/// one case that needs a non-200: an unknown `cli-tools/<toolId>`. Next answers
/// `404` for it **inside** the dashboard layout, so the body must stay the same
/// shell — a bare 404 document would drop the sidebar the client renders.
fn serve_index_with_status(spa: &Spa, state: &AppState, status: StatusCode) -> Response {
    let Ok(html) = std::fs::read_to_string(spa.root.join("index.html")) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let boot = boot_script(state, spa);
    let mut res = Response::new(Body::from(inject_boot(&html, boot.as_deref())));
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    // A 404 is uncacheable in Next (`base-server.js`), and it must be here too:
    // the 404 is decided from the process's route table, so a cached one would
    // outlive a rebuild that adds the route.
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if status == StatusCode::OK {
            // Deliberate divergence, not an oversight: Next sends
            // `s-maxage=31536000` because its page is a build artifact, while
            // this body carries this process's `machineId` — a shared cache
            // would hand one machine's id to another's browser.
            "no-cache"
        } else {
            "private, no-cache, no-store, max-age=0, must-revalidate"
        }),
    );
    res
}

/// The SPA's own route prefixes — the only paths that may render the shell.
///
/// A path outside these (an asset tree, or anything else) that matched no file is
/// a 404. This is why the check is a prefix list and not "has no extension": a
/// model id or provider id can carry dots (`/dashboard/providers/proxy.local`,
/// `/dashboard/media-providers/image/gemini-2.5-flash`) and Next serves those
/// pages, so an extension test would answer 404 for a real client route.
const SHELL_PREFIXES: &[&str] = &["/dashboard", "/login", "/landing", "/callback"];

fn is_client_route(path: &str) -> bool {
    path == "/" || SHELL_PREFIXES.iter().any(|p| path.starts_with(p))
}

/// Does the App Router answer `path` with a page?
///
/// The patterns are generated from `src/app/**/page.js`
/// ([`crate::spa_routes::SPA_ROUTES`]); `*` is one dynamic segment. Segments are
/// percent-decoded before matching because Next decodes route params
/// (`/dashboard/providers/c%6Caude` reaches `[id]` with `claude`).
///
/// Next also normalises a trailing slash and collapses empty segments
/// (`/dashboard/` is the dashboard page), so those are dropped here too. A path
/// with a query is already reduced to its path by the caller.
fn matches_route(path: &str) -> bool {
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8()
                .map(|d| d.into_owned())
                .unwrap_or_else(|_| s.to_string())
        })
        .collect();
    crate::spa_routes::SPA_ROUTES.iter().any(|pattern| {
        let parts: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
        parts.len() == segments.len()
            && parts
                .iter()
                .zip(&segments)
                .all(|(part, segment)| *part == "*" || part == segment)
    })
}

/// Is `path` a page Next prerendered, i.e. one that answers a non-GET with
/// `405`? Same normalisation as [`matches_route`] (percent-decode, drop empty
/// segments) so `/dashboard/` and `/login/` are the same page they are there.
fn is_prerendered_route(path: &str) -> bool {
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|s| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8()
                .map(|d| d.into_owned())
                .unwrap_or_else(|_| s.to_string())
        })
        .collect();
    crate::spa_routes::PRERENDERED_ROUTES.iter().any(|route| {
        route
            .split('/')
            .filter(|s| !s.is_empty())
            .eq(segments.iter().map(String::as_str))
    })
}

/// `405` for a prerendered page requested with a method it was not built for.
///
/// Next sends `Allow` **twice** (one value per line), not as one comma-joined
/// header, so the same shape is built here. A dynamic route is rendered for the
/// request and takes any method, which is why the caller checks
/// [`is_prerendered_route`] first. Assets are not covered: `next start` answers
/// a non-GET on `/_next/static/*` with 500, which is a bug, not a contract.
fn method_not_allowed() -> Response {
    let mut res = (StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").into_response();
    res.headers_mut()
        .append(header::ALLOW, HeaderValue::from_static("GET"));
    res.headers_mut()
        .append(header::ALLOW, HeaderValue::from_static("HEAD"));
    res
}

/// `isNonHtmlSecFetchDest` from Next (`base-server.js`): a 404 for an image,
/// font, script, style or other fetch is plain text, not a page. A request
/// without the header (curl, most non-browser clients) is treated as a document.
fn is_non_html_subresource(headers: &axum::http::HeaderMap) -> bool {
    let Some(dest) = headers
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_ascii_lowercase())
    else {
        return false;
    };
    matches!(
        dest.as_str(),
        "image"
            | "font"
            | "script"
            | "style"
            | "audio"
            | "video"
            | "track"
            | "embed"
            | "object"
            | "manifest"
            | "worker"
            | "sharedworker"
            | "serviceworker"
            | "report"
    )
}

fn plain_not_found() -> Response {
    let mut res = (StatusCode::NOT_FOUND, "Not Found").into_response();
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache, no-store, max-age=0, must-revalidate"),
    );
    res
}

/// `src/app/(dashboard)/dashboard/cli-tools/[toolId]/page.js`'s guard:
/// `if (!CLI_TOOLS[toolId]) notFound()`.
///
/// Next matches the route segment **before** the guard runs, so only one
/// remaining segment counts — `/dashboard/cli-tools/claude/extra` is not that
/// route and stays a normal dashboard path. The segment is percent-decoded the
/// way Next decodes params (`claude%2Dcode` is "claude-code").
fn unknown_tool_id(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/dashboard/cli-tools/") else {
        return false;
    };
    if rest.is_empty() || rest.contains('/') {
        return false;
    }
    let decoded = percent_encoding::percent_decode_str(rest)
        .decode_utf8()
        .map(|s| s.into_owned())
        .unwrap_or_else(|_| rest.to_string());
    !crate::cli_tool_ids::CLI_TOOL_IDS.contains(&decoded.as_str())
}

/// Router fallback: a real file, else the shell for one of the SPA's own routes,
/// else 404.
///
/// The status is `200` when the path matches a route the App Router has
/// ([`matches_route`]) and `404` otherwise — the same split Next makes, since
/// `src/app` has no `not-found.js` and no catch-all, so an unmatched path is the
/// default 404. The **body** is always the shell: Next's 404 for a dashboard
/// path is a swap *inside* `src/app/(dashboard)/layout.js`, so the client renders
/// its own 404 markup with the sidebar kept.
///
/// An unknown `cli-tools/<toolId>` is the one case where the route matches but
/// the page's own `notFound()` guard rejects the id — handled by
/// [`unknown_tool_id`] on top of the route match.
pub async fn serve(
    State(state): State<Arc<AppState>>,
    method: axum::http::Method,
    uri: Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    let Some(spa) = state.spa.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let path = uri.path();

    if let Some(file) = spa.resolve(path) {
        if file.file_name().and_then(|n| n.to_str()) == Some("index.html") {
            return serve_index(spa, &state);
        }
        let accept = headers
            .get(header::ACCEPT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        return file_response(&file, is_hashed_asset(path), accept);
    }

    if is_client_route(path) {
        let not_found = !matches_route(path) || unknown_tool_id(path);
        // Next's 404 has a subresource branch: a non-HTML `sec-fetch-dest` gets
        // `text/plain "Not Found"` instead of the page (`base-server.js`), and the
        // restrictive `Cache-Control` that goes with it.
        if not_found && is_non_html_subresource(&headers) {
            return plain_not_found();
        }
        // A prerendered page rejects the methods it was not built for; a
        // dynamic one takes any (`base-server.js`, measured: `/login` → 405,
        // `/dashboard/providers/claude` → 200). A 404 path stays 404 for any
        // method, so this sits below `not_found`.
        if !not_found
            && method != axum::http::Method::GET
            && method != axum::http::Method::HEAD
            && is_prerendered_route(path)
        {
            return method_not_allowed();
        }
        let status = if not_found {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::OK
        };
        return serve_index_with_status(spa, &state, status);
    }
    StatusCode::NOT_FOUND.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::Request;
    use axum::Router;
    use tower::ServiceExt;

    const SHELL: &str = "<html><head><script>window.__5R_BOOT__=window.__5R_BOOT__||{}</script></head><body></body></html>";

    fn fixture() -> (tempfile::TempDir, Spa) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("index.html"), SHELL).unwrap();
        std::fs::create_dir_all(dir.path().join("assets")).unwrap();
        std::fs::write(dir.path().join("assets/app-abc.js"), "console.log(1)").unwrap();
        std::fs::write(dir.path().join("favicon.svg"), "<svg/>").unwrap();
        let spa = Spa::new(dir.path());
        (dir, spa)
    }

    fn app(spa: Spa) -> (Router, Arc<AppState>) {
        let state = crate::test_support::state_with_spa(spa);
        let router = Router::<Arc<AppState>>::new()
            .fallback(serve)
            .with_state(state.clone());
        (router, state)
    }

    async fn get(app: &Router, uri: &str) -> (StatusCode, String, Option<String>) {
        let res = app
            .clone()
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let cache = res
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).to_string(), cache)
    }

    #[tokio::test]
    async fn hashed_asset_is_immutable_and_typed() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        let (status, body, cache) = get(&app, "/assets/app-abc.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "console.log(1)");
        assert_eq!(
            cache.as_deref(),
            Some("public, max-age=31536000, immutable")
        );
    }

    #[tokio::test]
    async fn public_asset_revalidates() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        let (status, body, cache) = get(&app, "/favicon.svg").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "<svg/>");
        assert_eq!(cache.as_deref(), Some("no-cache"));
    }

    #[tokio::test]
    async fn client_route_gets_the_shell_with_boot_data() {
        let (_dir, spa) = fixture();
        let (app, state) = app(spa.clone().with_cloud_url("https://9router.com"));
        let (_, body, _) = get(&app, "/login").await;
        assert!(
            body.contains(r#""cloudUrl":"https://9router.com""#),
            "cloud url must reach __5R_ENV__: {body}"
        );
        let expected = state.machine_id().expect("machine id");
        let (status, body, cache) = get(&app, "/dashboard/usage").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cache.as_deref(), Some("no-cache"));
        assert!(body.contains(&format!("\"machineId\":\"{expected}\"")));
        // The build's own fallback stays, with the real script after it.
        let marker = body
            .find("window.__5R_BOOT__=window.__5R_BOOT__||{}")
            .unwrap();
        let injected = body.find("\"machineId\"").unwrap();
        assert!(injected > marker, "boot script must run after the fallback");
    }

    /// `web/BOOT_DATA_DESIGN.md` §5a(A): an unknown `cli-tools/<toolId>` is
    /// `404`, but the body is still the shell — the sidebar the client renders
    /// stays, exactly as Next's in-layout `notFound()` swap does.
    #[tokio::test]
    async fn unknown_cli_tool_id_is_404_with_the_shell() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        let (status, body, cache) = get(&app, "/dashboard/cli-tools/nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            body.contains("machineId"),
            "shell body must still ship: {body}"
        );
        assert_eq!(
            cache.as_deref(),
            Some("private, no-cache, no-store, max-age=0, must-revalidate"),
            "a 404 is uncacheable in Next and must be here too"
        );
    }

    async fn send(app: &Router, method: &str, uri: &str) -> (StatusCode, Vec<String>, String) {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = res.status();
        // Next sends one `Allow` line per method; keep them as separate values.
        let allow = res
            .headers()
            .get_all(header::ALLOW)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, allow, String::from_utf8_lossy(&bytes).to_string())
    }

    /// Measured against `next start`: a prerendered page answers a non-GET with
    /// `405`, two `Allow` values and a plain-text body. A dynamic route is
    /// rendered for the request and keeps `200`.
    #[tokio::test]
    async fn prerendered_page_rejects_non_get() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in ["/login", "/dashboard", "/dashboard/usage", "/landing"] {
            for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
                let (status, allow, body) = send(&app, method, uri).await;
                assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{method} {uri}");
                assert_eq!(allow, ["GET", "HEAD"], "{method} {uri}");
                assert_eq!(body, "Method Not Allowed", "{method} {uri}");
            }
            // The methods the page was built for still render it.
            for method in ["GET", "HEAD"] {
                let (status, allow, _) = send(&app, method, uri).await;
                assert_eq!(status, StatusCode::OK, "{method} {uri}");
                assert!(allow.is_empty(), "{method} {uri}");
            }
        }
    }

    /// The complement: a dynamic route takes any method, and an unmatched path
    /// is `404` for any method rather than `405` — both measured in Next.
    #[tokio::test]
    async fn dynamic_and_unknown_routes_are_not_405() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in [
            "/dashboard/providers/claude",
            "/dashboard/providers/unknownid",
            "/dashboard/cli-tools/claude",
            "/dashboard/media-providers/combo/x",
            "/dashboard/console-log",
        ] {
            let (status, _, _) = send(&app, "POST", uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
        }
        for uri in ["/dashboard/does-not-exist", "/dashboard/cli-tools/nope"] {
            let (status, allow, _) = send(&app, "POST", uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(allow.is_empty(), "{uri}");
        }
    }

    /// Every valid `toolId` — the generated list from `cliTools.js` — is `200`.
    /// If the generator drifts from the JS constant, this is where it shows.
    #[tokio::test]
    async fn known_cli_tool_ids_are_200() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for id in crate::cli_tool_ids::CLI_TOOL_IDS {
            let uri = format!("/dashboard/cli-tools/{id}");
            let (status, _, _) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} must be a valid tool");
        }
        assert_eq!(crate::cli_tool_ids::CLI_TOOL_IDS.len(), 26);
    }

    /// A dashboard path the App Router has no page for is `404` — still with the
    /// shell body, so the client draws its own 404 inside the layout. This is the
    /// general case `toolId` was one instance of.
    #[tokio::test]
    async fn unknown_dashboard_path_is_404_with_the_shell() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in [
            "/dashboard/does-not-exist",
            "/dashboard/providers/a/b/c",
            "/dashboard/cli-tools/tool/extra",
            "/login/nope",
            "/landing/extra",
        ] {
            let (status, body, _) = get(&app, uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri} must 404");
            assert!(body.contains("machineId"), "{uri} must keep the shell");
        }
    }

    /// Next answers a 404 for a non-HTML subresource with `text/plain "Not Found"`
    /// and the restrictive cache header, not the page (`base-server.js`). A real
    /// page is unaffected, and a request with no `sec-fetch-dest` still gets the
    /// shell.
    #[tokio::test]
    async fn non_html_subresource_404_is_plain_text() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for dest in ["image", "font", "script", "style"] {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/dashboard/does-not-exist")
                        .header("sec-fetch-dest", dest)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{dest}");
            assert_eq!(
                res.headers().get(header::CONTENT_TYPE).unwrap(),
                "text/plain; charset=utf-8",
                "{dest}"
            );
            assert_eq!(
                res.headers().get(header::CACHE_CONTROL).unwrap(),
                "private, no-cache, no-store, max-age=0, must-revalidate",
                "{dest}"
            );
            let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
            assert_eq!(String::from_utf8_lossy(&bytes), "Not Found");
        }

        // `document` and a missing header keep the shell.
        for dest in [None, Some("document")] {
            let mut req = Request::builder().uri("/dashboard/does-not-exist");
            if let Some(d) = dest {
                req = req.header("sec-fetch-dest", d);
            }
            let res = app
                .clone()
                .oneshot(req.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::NOT_FOUND);
            assert_eq!(
                res.headers().get(header::CONTENT_TYPE).unwrap(),
                "text/html; charset=utf-8"
            );
        }

        // A subresource request to a *valid* page is still the page.
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/dashboard/usage")
                    .header("sec-fetch-dest", "image")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/html; charset=utf-8"
        );
    }

    /// Every generated route is `200`, including one segment of each shape:
    /// static, dynamic (`[id]`, `[kind]`), and a dotted dynamic value.
    #[tokio::test]
    async fn every_generated_route_is_200() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for pattern in crate::spa_routes::SPA_ROUTES {
            // `cli-tools/[toolId]` also needs a *valid* id; the route match alone
            // is not enough (the page's own `notFound()` guard runs next).
            let dynamic = if *pattern == "/dashboard/cli-tools/*" {
                crate::cli_tool_ids::CLI_TOOL_IDS[0]
            } else {
                "example"
            };
            let uri = pattern.replace('*', dynamic);
            let (status, _, _) = get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} ({pattern}) must be a page");
        }
        // Dotted dynamic values are ids, not extensions.
        for uri in [
            "/dashboard/providers/proxy.local",
            "/dashboard/media-providers/image/gemini-2.5-flash",
        ] {
            let (status, _, _) = get(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} is a real page");
        }
        // Trailing slash and an encoded segment are normalised, like Next.
        for uri in [
            "/dashboard/",
            "/dashboard/usage/",
            "/dashboard/providers/c%6Caude",
        ] {
            let (status, _, _) = get(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} normalises to a page");
        }
    }

    /// Only the route's single segment is the tool id. A deeper path is not that
    /// route (Next would not match `[toolId]` for it), so it is the general
    /// unknown-path 404 — reached by the route table, not the id guard.
    #[tokio::test]
    async fn cli_tool_id_matching_matches_next_routing() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        // A nested path is not the `[toolId]` route.
        let (status, body, _) = get(&app, "/dashboard/cli-tools/nope/extra").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("machineId"));
        // `claude%2Dcode` decodes to an unknown id; `claude` stays valid encoded.
        let (status, _, _) = get(&app, "/dashboard/cli-tools/claude%2Dcode").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = get(&app, "/dashboard/cli-tools/%63laude").await;
        assert_eq!(status, StatusCode::OK);
        // A sibling dashboard path is untouched.
        let (status, _, _) = get(&app, "/dashboard/cli-tools").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn traversal_is_refused() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "/%2E%2E/Cargo.toml"] {
            let (status, _, _) = get(&app, uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri} leaked");
        }
    }

    #[tokio::test]
    async fn missing_file_with_extension_is_404_not_shell() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        let (status, body, _) = get(&app, "/assets/missing.js").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!body.contains("machineId"));
    }

    /// A client route whose last segment carries a dot — a provider id, a model
    /// id. Next serves these pages; an extension test here used to 404 them.
    #[tokio::test]
    async fn dotted_client_routes_get_the_shell() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in [
            "/dashboard/providers/proxy.local",
            "/dashboard/media-providers/image/gemini-2.5-flash",
        ] {
            let (status, body, _) = get(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri} should render the shell");
            assert!(body.contains("machineId"), "{uri} lacks boot data");
        }
        // A dotted path that matches no page is a 404, not a free pass: there is
        // no `/dashboard/profiles` route in `src/app`.
        let (status, body, _) = get(&app, "/dashboard/profiles/a.b.c").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("machineId"), "the 404 still ships the shell");
    }

    /// Outside the shell prefixes a missing path is still a 404: the prefix list,
    /// not "no extension", is what decides.
    #[tokio::test]
    async fn unknown_non_shell_path_is_404() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        for uri in ["/nowhere", "/v1/looks/plausible", "/favicon-rocket.svg"] {
            let (status, _, _) = get(&app, uri).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{uri} must not get the shell"
            );
        }
    }

    #[tokio::test]
    async fn no_built_spa_answers_404() {
        let state = crate::test_support::state();
        let app = Router::<Arc<AppState>>::new()
            .fallback(serve)
            .with_state(state);
        let (status, _, _) = get(&app, "/dashboard/usage").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn inject_places_script_before_head_close() {
        let html = "<html><head></head><body></body></html>";
        let out = inject_boot(html, Some("<script>X</script>"));
        assert_eq!(
            out,
            "<html><head><script>X</script></head><body></body></html>"
        );
        assert_eq!(inject_boot(html, None), html);
    }

    /// gzip is applied to text only, and the bytes decompress back to the file.
    /// Checked by decompressing rather than trusting the header.
    #[tokio::test]
    async fn text_assets_are_gzipped_and_round_trip() {
        let (dir, spa) = fixture();
        let body = "console.log(1);".repeat(400);
        std::fs::write(dir.path().join("assets/big-abc.js"), &body).unwrap();
        let (app, _) = app(spa);
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/assets/big-abc.js")
                    .header("accept-encoding", "gzip, deflate")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get(header::CONTENT_ENCODING)
                .map(|v| v.to_str().unwrap()),
            Some("gzip")
        );
        assert_eq!(
            res.headers().get(header::VARY).map(|v| v.to_str().unwrap()),
            Some("Accept-Encoding")
        );
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        let mut decoded = Vec::new();
        std::io::copy(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut decoded)
            .expect("gzip decodes");
        assert_eq!(String::from_utf8(decoded).unwrap(), body);
    }

    /// A client that does not accept gzip gets the raw bytes, with no encoding
    /// header (serving a gzip body unlabelled would break it).
    #[tokio::test]
    async fn no_accept_encoding_means_identity() {
        let (_dir, spa) = fixture();
        let (app, _) = app(spa);
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/assets/app-abc.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get(header::CONTENT_ENCODING).is_none());
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes), "console.log(1)");
    }

    /// Already-compressed formats are never re-compressed.
    #[tokio::test]
    async fn binary_assets_are_not_gzipped() {
        let (dir, spa) = fixture();
        std::fs::write(dir.path().join("icon.png"), vec![0x89u8; 4096]).unwrap();
        let (app, _) = app(spa);
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/icon.png")
                    .header("accept-encoding", "gzip")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get(header::CONTENT_ENCODING).is_none());
    }

    #[test]
    fn content_types_cover_the_built_tree() {
        assert_eq!(
            content_type(Path::new("a.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("a.woff2")), "font/woff2");
        assert_eq!(
            content_type(Path::new("a.webmanifest")),
            "application/json; charset=utf-8"
        );
        assert_eq!(
            content_type(Path::new("a.unknown")),
            "application/octet-stream"
        );
    }
}
