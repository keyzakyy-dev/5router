#![allow(clippy::too_many_arguments)]
//! `/v1/web/fetch` — port of `open-sse/handlers/fetch/index.js`. Fetches a
//! caller-supplied URL through one of the fetch providers and returns the
//! normalized `buildData` shape: `{provider,url,title,content{format,text,length},
//! metadata{author,published_at,language},usage{fetch_cost_usd},
//! metrics{response_time_ms,upstream_latency_ms}[,links]}`.
//!
//! # Security notes
//!
//! * The URL is SSRF-validated *before* any request is made (and per redirect hop
//!   via `fetch_public`), matching `assertPublicUrlResolved`.
//! * Provider error text is not echoed back to the client (`handleFetchCore`
//!   classifies it; the account fallback consumes it). We keep the same policy.

use std::time::{Duration, Instant};

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

const DEFAULT_TIMEOUT_MS: u64 = 15_000;
const DEFAULT_FORMAT: &str = "markdown";

/// Normalized `buildData` envelope, `Ok` on success.
#[derive(Debug)]
pub struct FetchData {
    pub value: Value,
}

/// `handleFetchCore` result: `Ok(data)` or `Err((status, message))`.
type FetchOutcome = Result<FetchData, (u16, String)>;

/// `truncate` (`fetch/index.js:49`) — `.length` and `.slice` count UTF-16 units.
fn truncate(text: &str, max: Option<u64>) -> String {
    match max {
        Some(m) if m > 0 && utils_core::utf16::len(text) > m as usize => {
            let cut = utils_core::utf16::unit_to_byte(text, m as usize);
            text[..cut].to_string()
        }
        _ => text.to_string(),
    }
}

/// `max_characters` as JS uses it: a number `<= 0` disables truncation, a
/// fraction is truncated toward zero by `slice`, and a non-number is ignored.
pub(crate) fn js_max_chars(v: Option<&Value>) -> Option<u64> {
    v.and_then(|v| v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()))
        .filter(|n| *n > 0.0)
        .map(|n| n.trunc() as u64)
        .filter(|n| *n > 0)
}

fn parse_jina_title(text: &str) -> Option<String> {
    let first = text.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix("Title:")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    if first.is_some() {
        return first;
    }
    text.lines().find_map(|l| {
        let l = l.trim();
        l.strip_prefix("# ")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

fn build_data(
    provider: &str,
    url: &str,
    title: Option<String>,
    format: &str,
    text: &str,
    links: Option<Vec<String>>,
    cost_usd: Option<f64>,
    response_ms: u64,
    upstream_ms: u64,
) -> Value {
    // `title: title || null` and `(text || "").length` — JS counts UTF-16 units
    // (`fetch/index.js:60`).
    let title = title
        .filter(|t| !t.is_empty())
        .map(Value::String)
        .unwrap_or(Value::Null);
    let mut data = json!({
        "provider": provider,
        "url": url,
        "title": title,
        "content": { "format": format, "text": text, "length": utils_core::utf16::len(text) },
        "metadata": { "author": Value::Null, "published_at": Value::Null, "language": Value::Null },
        "usage": { "fetch_cost_usd": cost_usd },
        "metrics": { "response_time_ms": response_ms, "upstream_latency_ms": upstream_ms },
    });
    if let Some(links) = links {
        data["links"] = Value::Array(links.into_iter().map(Value::String).collect());
    }
    data
}

/// Generic `tryFetch` with timeout, returning `(ok, timeout, status, headers, body)`.
async fn try_fetch(
    http: &reqwest::Client,
    url: &str,
    method: &str,
    headers: Vec<(&str, String)>,
    body: Option<String>,
    timeout_ms: u64,
) -> (
    bool,
    bool,
    reqwest::StatusCode,
    reqwest::header::HeaderMap,
    String,
) {
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let mut req = http
        .request(
            if method == "GET" {
                reqwest::Method::GET
            } else {
                reqwest::Method::POST
            },
            url,
        )
        .timeout(timeout);
    for (k, v) in headers {
        // `sanitizeHeaders` (`fetch/index.js:27`) — an HTTP header is a ByteString,
        // so a provider key echoed into one loses its non-Latin-1 chars and
        // surrounding whitespace before reqwest sees it.
        let v: String = v.chars().filter(|c| (*c as u32) <= 0xFF).collect();
        req = req.header(k, v.trim());
    }
    if let Some(b) = body {
        req = req.body(b);
    }
    match req.send().await {
        Ok(res) => {
            let status = res.status();
            let headers = res.headers().clone();
            let body = res.text().await.unwrap_or_default();
            (true, false, status, headers, body)
        }
        Err(e) => {
            let timeout = e.is_timeout();
            (
                false,
                timeout,
                reqwest::StatusCode::BAD_GATEWAY,
                reqwest::header::HeaderMap::new(),
                e.to_string(),
            )
        }
    }
}

/// `json?.error || \`<label> error: ${status}\`` — a non-string error is coerced
/// to a string by JS, and an empty one is falsy, so both fall through.
/// `String(v)` — what a template literal or `||` would print.
pub(crate) fn js_coerce(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(js_coerce).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

fn error_or_status(json: Option<&Value>, label: &str, status: reqwest::StatusCode) -> String {
    let msg = json
        .and_then(|j| j.get("error"))
        .map(js_coerce)
        .unwrap_or_default();
    if msg.is_empty() {
        format!("{label} error: {status}")
    } else {
        msg
    }
}

/// `body?.slice(0, 500)` — UTF-16 units, then the `|| \`<label> error: ${status}\``.
fn error_or_truncated(body: &str, label: &str, status: reqwest::StatusCode) -> String {
    if utils_core::utf16::len(body) > 500 {
        let cut = utils_core::utf16::unit_to_byte(body, 500);
        body[..cut].to_string()
    } else if body.is_empty() {
        format!("{label} error: {status}")
    } else {
        body.to_string()
    }
}

/// `readJsonOrText` — JSON only when the upstream says so; otherwise text.
fn read_json_or_text(headers: &reqwest::header::HeaderMap, body: &str) -> (Option<Value>, String) {
    let ct = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ct.contains("application/json") {
        if let Ok(v) = serde_json::from_str::<Value>(body) {
            return (Some(v), String::new());
        }
        return (None, String::new());
    }
    (None, body.to_string())
}

/// `runFirecrawl`
async fn run_firecrawl(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    let upstream_start = Instant::now();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let (ok, timeout, status, hdrs, body) = try_fetch(
        http,
        "https://api.firecrawl.dev/v1/scrape",
        "POST",
        headers,
        Some(json!({"url": url, "formats": [fmt]}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let (json, _) = read_json_or_text(&hdrs, &body);
    if !status.is_success() {
        return Err((
            status.as_u16(),
            error_or_status(json.as_ref(), "Firecrawl", status),
        ));
    }
    let d = json
        .as_ref()
        .and_then(|j| j.get("data"))
        .unwrap_or(&Value::Null);
    let text_all = d
        .get("markdown")
        .and_then(Value::as_str)
        .map(|s| s.to_string())
        .or_else(|| d.get("html").and_then(Value::as_str).map(|s| s.to_string()))
        .or_else(|| d.get("text").and_then(Value::as_str).map(|s| s.to_string()))
        .unwrap_or_default();
    let text = truncate(&text_all, max_char);
    let title = d
        .pointer("/metadata/title")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    Ok(FetchData {
        value: build_data(
            "firecrawl",
            url,
            title,
            fmt,
            &text,
            None,
            cost,
            started.elapsed().as_millis() as u64,
            upstream_ms,
        ),
    })
}

/// `runJina`
async fn run_jina(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    let upstream_start = Instant::now();
    let mut headers = vec![
        ("content-type", "application/json".to_string()),
        ("x-respond-with", fmt.to_string()),
    ];
    if let Some(k) = api_key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let (ok, timeout, status, _hdrs, body) = try_fetch(
        http,
        "https://r.jina.ai/",
        "POST",
        headers,
        Some(json!({"url": url}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    if !status.is_success() {
        return Err((status.as_u16(), error_or_truncated(&body, "Jina", status)));
    }
    let text = truncate(&body, max_char);
    let title = parse_jina_title(&body);
    Ok(FetchData {
        value: build_data(
            "jina-reader",
            url,
            title,
            fmt,
            &text,
            None,
            cost,
            started.elapsed().as_millis() as u64,
            upstream_ms,
        ),
    })
}

/// `runTavily`
async fn run_tavily(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    let upstream_start = Instant::now();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let (ok, timeout, status, hdrs, body) = try_fetch(
        http,
        "https://api.tavily.com/extract",
        "POST",
        headers,
        Some(json!({"urls": [url], "extract_depth": "basic", "format": fmt}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let (json, _) = read_json_or_text(&hdrs, &body);
    if !status.is_success() {
        return Err((
            status.as_u16(),
            error_or_status(json.as_ref(), "Tavily", status),
        ));
    }
    let text_all = json
        .as_ref()
        .and_then(|j| j.pointer("/results/0/raw_content"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let text = truncate(&text_all, max_char);
    Ok(FetchData {
        value: build_data(
            "tavily",
            url,
            None,
            fmt,
            &text,
            None,
            cost,
            started.elapsed().as_millis() as u64,
            upstream_ms,
        ),
    })
}

/// `runExa`
async fn run_exa(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    let upstream_start = Instant::now();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("x-api-key", k.to_string()));
    }
    let (ok, timeout, status, hdrs, body) = try_fetch(
        http,
        "https://api.exa.ai/contents",
        "POST",
        headers,
        Some(json!({"ids": [url], "text": true}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let (json, _) = read_json_or_text(&hdrs, &body);
    if !status.is_success() {
        return Err((
            status.as_u16(),
            error_or_status(json.as_ref(), "Exa", status),
        ));
    }
    let first = json
        .as_ref()
        .and_then(|j| j.pointer("/results/0").unwrap_or(&Value::Null).as_object())
        .cloned()
        .unwrap_or_default();
    let text = truncate(
        first.get("text").and_then(Value::as_str).unwrap_or(""),
        max_char,
    );
    let title = first
        .get("title")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    Ok(FetchData {
        value: build_data(
            "exa",
            url,
            title,
            fmt,
            &text,
            None,
            cost,
            started.elapsed().as_millis() as u64,
            upstream_ms,
        ),
    })
}

/// `runOllama`
async fn run_ollama(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    base_url: &str,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    let upstream_start = Instant::now();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("authorization", format!("Bearer {k}")));
    }
    let (ok, timeout, status, hdrs, body) = try_fetch(
        http,
        base_url,
        "POST",
        headers,
        Some(json!({"url": url}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let (json, text_resp) = read_json_or_text(&hdrs, &body);
    if !status.is_success() {
        // `json?.error || json?.message || responseText?.slice(0, 500) || ...`
        let msg = ["error", "message"]
            .iter()
            .find_map(|k| {
                json.as_ref()
                    .and_then(|j| j.get(*k))
                    .map(js_coerce)
                    .filter(|v| !v.is_empty())
            })
            .unwrap_or_else(|| error_or_truncated(&text_resp, "Ollama", status));
        return Err((status.as_u16(), msg));
    }
    let Some(content) = json
        .as_ref()
        .and_then(|j| j.get("content"))
        .and_then(Value::as_str)
    else {
        return Err((
            502,
            "Ollama returned an empty or invalid web fetch response".into(),
        ));
    };
    let text = truncate(content, max_char);
    let title = json
        .as_ref()
        .and_then(|j| j.get("title"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let links = json
        .as_ref()
        .and_then(|j| j.get("links"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect()
        });
    Ok(FetchData {
        value: build_data(
            "ollama",
            url,
            title,
            fmt,
            &text,
            links,
            cost,
            started.elapsed().as_millis() as u64,
            upstream_ms,
        ),
    })
}

/// `runTinyfish`
async fn run_tinyfish(
    http: &reqwest::Client,
    url: &str,
    fmt: &str,
    timeout_ms: u64,
    base_url: &str,
    api_key: Option<&str>,
    max_char: Option<u64>,
    cost: Option<f64>,
    started: Instant,
) -> FetchOutcome {
    if !["markdown", "html"].contains(&fmt) {
        return Err((400, format!("Unsupported TinyFish format: {fmt}")));
    }
    let upstream_start = Instant::now();
    let mut headers = vec![("content-type", "application/json".to_string())];
    if let Some(k) = api_key {
        headers.push(("X-API-Key", k.to_string()));
    }
    let (ok, timeout, status, hdrs, body) = try_fetch(
        http,
        base_url,
        "POST",
        headers,
        Some(json!({"urls": [url], "format": fmt}).to_string()),
        timeout_ms,
    )
    .await;
    if !ok {
        return Err((
            if timeout { 504 } else { 502 },
            if timeout { "timeout".into() } else { body },
        ));
    }
    let upstream_ms = upstream_start.elapsed().as_millis() as u64;
    let (json, _) = read_json_or_text(&hdrs, &body);
    if !status.is_success() {
        let msg = json
            .as_ref()
            .and_then(|j| j.pointer("/error/message"))
            .map(js_coerce)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| format!("TinyFish error: {status}"));
        return Err((status.as_u16(), msg));
    }
    if let Some(failure) = json.as_ref().and_then(|j| j.pointer("/errors/0")) {
        let status = failure.get("status").and_then(Value::as_u64).unwrap_or(502);
        let msg = format!(
            "TinyFish fetch failed: {}",
            failure
                .get("error")
                .map(js_coerce)
                .filter(|v| !v.is_empty())
                .as_deref()
                .unwrap_or("unknown error")
        );
        return Err((status as u16, msg));
    }
    let page = json.as_ref().and_then(|j| j.pointer("/results/0"));
    let Some(page) = page else {
        return Err((502, "TinyFish returned no extractable content".into()));
    };
    let Some(text_all) = page.get("text").and_then(Value::as_str) else {
        return Err((502, "TinyFish returned no extractable content".into()));
    };
    let text = truncate(text_all, max_char);
    let title = page
        .get("title")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let author = page
        .get("author")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let published = page
        .get("published_date")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let language = page
        .get("language")
        .and_then(Value::as_str)
        .map(|s| s.to_string());
    let links = page.get("links").and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(|s| s.to_string())
            .collect()
    });
    let mut data = build_data(
        "tinyfish",
        url,
        title,
        fmt,
        &text,
        links,
        cost,
        started.elapsed().as_millis() as u64,
        upstream_ms,
    );
    data["metadata"] = json!({"author": author, "published_at": published, "language": language});
    Ok(FetchData { value: data })
}

/// `handleFetchCore` — dispatch to the provider runner.
pub async fn handle_fetch_core(
    http: &reqwest::Client,
    url: &str,
    format: Option<&str>,
    max_characters: Option<u64>,
    provider: &str,
    provider_config: &Value,
    credentials: Option<&Value>,
) -> FetchOutcome {
    let fmt = format.unwrap_or(DEFAULT_FORMAT);
    if let Some(formats) = provider_config.get("formats").and_then(Value::as_array) {
        if !formats.is_empty() && !formats.iter().any(|f| f.as_str() == Some(fmt)) {
            let supported: Vec<String> = formats
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect();
            return Err((
                400,
                format!(
                    "Unsupported format for {provider}. Supported: {}",
                    supported.join(", ")
                ),
            ));
        }
    }
    let timeout_ms = provider_config
        .get("timeoutMs")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS);
    // `credentials?.apiKey || credentials?.key || credentials?.token || ""` — an
    // empty-string key falls through to the next one.
    let api_key = credentials
        .and_then(|c| {
            ["apiKey", "key", "token"]
                .into_iter()
                .find_map(|k| c.get(k).filter(|v| db_repos::js_truthy(v)))
        })
        .and_then(Value::as_str);
    let cost = provider_config.get("costPerQuery").and_then(Value::as_f64);
    let base_url = provider_config
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let started = Instant::now();
    match provider {
        "firecrawl" => {
            run_firecrawl(
                http,
                url,
                fmt,
                timeout_ms,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        "jina-reader" => {
            run_jina(
                http,
                url,
                fmt,
                timeout_ms,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        "tavily" => {
            run_tavily(
                http,
                url,
                fmt,
                timeout_ms,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        "exa" => {
            run_exa(
                http,
                url,
                fmt,
                timeout_ms,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        "ollama" => {
            run_ollama(
                http,
                url,
                fmt,
                timeout_ms,
                &base_url,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        "tinyfish" => {
            run_tinyfish(
                http,
                url,
                fmt,
                timeout_ms,
                &base_url,
                api_key,
                max_characters,
                cost,
                started,
            )
            .await
        }
        _ => Err((400, format!("Unsupported provider: {provider}"))),
    }
}

/// `errorResponse` — `buildErrorBody` maps the type/code per status
/// (`open-sse/utils/error.js:11`, `open-sse/config/errorConfig.js`).
pub fn error_response(status: StatusCode, message: &str) -> Response {
    let mut res = (
        status,
        Json(error_core::build_error_body(status.as_u16(), Some(message))),
    )
        .into_response();
    res.headers_mut().insert(
        "Access-Control-Allow-Origin",
        header::HeaderValue::from_static("*"),
    );
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_data_has_all_contract_fields() {
        let data = build_data(
            "tavily",
            "https://example.com",
            Some("Example".into()),
            "markdown",
            "# Hello",
            None,
            Some(0.008),
            120,
            100,
        );
        assert_eq!(data["provider"], "tavily");
        assert_eq!(data["url"], "https://example.com");
        assert_eq!(data["title"], "Example");
        assert_eq!(data["content"]["format"], "markdown");
        assert_eq!(data["content"]["text"], "# Hello");
        assert_eq!(data["content"]["length"], 7);
        assert_eq!(data["usage"]["fetch_cost_usd"], 0.008);
        assert_eq!(data["metrics"]["response_time_ms"], 120);
        assert_eq!(data["metrics"]["upstream_latency_ms"], 100);
        assert!(data["metadata"]["author"].is_null());
    }

    #[test]
    fn truncate_respects_max_characters() {
        assert_eq!(truncate("abcdef", Some(3)), "abc");
        assert_eq!(truncate("abcdef", Some(10)), "abcdef");
        assert_eq!(truncate("abcdef", None), "abcdef");
        assert_eq!(truncate("abcdef", Some(0)), "abcdef");
        // `.length`/`.slice` count UTF-16 units (`fetch/index.js:49`). A cut
        // landing inside a surrogate pair rounds down to the last whole char
        // (JS would emit a lone surrogate); `ponytail:` if that ever matters,
        // switch the field to a `String` of WTF-8 units.
        assert_eq!(truncate("😀ab", Some(2)), "😀");
        assert_eq!(truncate("😀ab", Some(3)), "😀a");
    }

    /// `title: title || null` and `length: (text || "").length`
    /// (`fetch/index.js:60`).
    #[test]
    fn build_data_nulls_an_absent_title_and_counts_utf16() {
        let data = build_data(
            "exa",
            "https://e/x",
            Some(String::new()),
            "markdown",
            "😀",
            None,
            None,
            1,
            1,
        );
        assert!(data["title"].is_null());
        assert_eq!(data["content"]["length"], json!(2));
    }

    #[test]
    fn error_envelope_maps_type_and_code_per_status() {
        // `buildErrorBody` (`open-sse/utils/error.js:11`).
        assert_eq!(
            error_core::build_error_body(502, Some("timeout")),
            json!({"error": {"message": "timeout", "type": "server_error", "code": "bad_gateway"}})
        );
        assert_eq!(
            error_core::build_error_body(401, Some("")),
            json!({"error": {"message": "Invalid API key provided", "type": "authentication_error", "code": "invalid_api_key"}})
        );
    }

    #[test]
    fn error_text_follows_js_truthiness_and_utf16_slice() {
        let st = reqwest::StatusCode::BAD_GATEWAY;
        // `json?.error || \`Firecrawl error: ${status}\``
        assert_eq!(
            error_or_status(Some(&json!({"error": ""})), "Firecrawl", st),
            "Firecrawl error: 502 Bad Gateway"
        );
        assert_eq!(
            error_or_status(Some(&json!({"error": "boom"})), "Firecrawl", st),
            "boom"
        );
        assert_eq!(
            error_or_status(None, "Firecrawl", st),
            "Firecrawl error: 502 Bad Gateway"
        );
        // `body?.slice(0, 500) || ...` — UTF-16 units.
        assert_eq!(error_or_truncated("😀ab", "Jina", st), "😀ab");
        assert_eq!(
            error_or_truncated("", "Jina", st),
            "Jina error: 502 Bad Gateway"
        );
    }

    #[test]
    fn parse_jina_title_extracts_from_header_and_first_heading() {
        assert_eq!(
            parse_jina_title(
                "Title: Some Page
Body"
            ),
            Some("Some Page".into())
        );
        assert_eq!(
            parse_jina_title(
                "# Heading
Body"
            ),
            Some("Heading".into())
        );
        assert_eq!(parse_jina_title("No title here"), None);
        // `Title:` with no value must fall through to the heading branch.
        assert_eq!(
            parse_jina_title(
                "Title:
# Heading"
            ),
            Some("Heading".into())
        );
    }
}
